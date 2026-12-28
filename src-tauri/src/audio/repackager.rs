//! Pure-Rust bit-exact lossless container repackager for HiResDesk v10.0.
//!
//! Supported conversions (100% lossless, ZERO EQ, ZERO DSP, ZERO ReplayGain):
//! - `dffToDsf`: Philips DSDIFF (`.dff`, uncompressed DSD) -> Sony `.dsf` with `4096B` per-channel
//!   LSB-first blocks, strict `0x96` (`0x69.reverse_bits()`) zero-DC DSD silence tail padding,
//!   UTF-16LE ID3v2.3 metadata (`TIT2`, `TPE1`, `TALB`, `TRCK`, `TPOS`) + `APIC` front cover,
//!   and mandatory post-write readback SHA-256 verification.
//! - `wavToFlac`: RIFF/RF64 integer PCM WAV (16/24/32-bit, 1..=8 ch) -> Pure-Rust RFC 9639 `.flac`
//!   (`Constant` / `Verbatim` / `Fixed 0..=4` / `LPC 1..=8`, Rice & Rice2 partition order `0..=3`,
//!   stereo Independent / Left-Side / Side-Right / Mid-Side in `i64`, CRC-8 `0x07`, CRC-16 `0x8005`,
//!   `VORBIS_COMMENT`, optional `PICTURE` block, patched `STREAMINFO` MD5), and mandatory post-write
//!   full-stream readback decode MD5 verification.
//! - `flacToWav`: `.flac` -> RIFF `WAVE` (or 80-byte RF64 when `> 4 GiB`) `.wav`, verifying source
//!   `STREAMINFO` MD5 (when present) and mandatory post-write readback MD5 verification before atomic
//!   `.part` -> final rename, plus best-effort `lofty` metadata tags.
//!
//! Safety guarantees:
//! - Always writes to `<target>.part` first, verifies bit-exact readback hash, and ONLY then
//!   atomically renames to the final path.
//! - Default `replace_source = false`. Never deletes the source file unless `replace_source == true`
//!   AND readback verification + atomic rename succeeded 100%.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, Tag};
use md5::{Digest, Md5};
use tracing::warn;

use crate::audio::cue_splitter::{probe_lossless_pcm_spec, stream_lossless_pcm_le_range};
use crate::audio::scanner::{find_folder_cover, LibraryService};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    LocalAlbum, LocalTrack, RepackageExecuteRequest, RepackageExecuteResult, RepackagePreview,
    RepackageProgressEvent, RepackageTrackCandidate, RepackageTrackOutcome,
};
use crate::updater::Sha256;

/// Zero-DC DSD silence byte in LSB-first Sony DSF bit order (`0x69u8.reverse_bits() == 0x96`).
const DSD_SILENCE_LSB: u8 = 0x96;

/// Standard Sony DSF block size per channel in bytes.
const DSF_BLOCK_SIZE_PER_CHANNEL: usize = 4096;

/// Standard Sony DSF header size: 28B `"DSD "` + 52B `"fmt "` + 12B `"data"`.
const DSF_HEADER_BYTES: usize = 92;

/// Fixed block size used by the pure-Rust RFC 9639 FLAC encoder.
const FLAC_BLOCK_SIZE: usize = 4096;

/// Maximum embedded cover art payload size (8 MiB).
const MAX_EMBEDDED_COVER_BYTES: usize = 8 * 1024 * 1024;

/// Maximum 28-bit ID3v2 synchsafe payload size.
const MAX_ID3_SYNCHSAFE_SIZE: usize = 0x0FFF_FFFF;

/// Standard `KSDATAFORMAT_SUBTYPE_PCM` GUID (`00000001-0000-0010-8000-00aa00389b71`).
const WAV_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

const VIRTUAL_SKIP_REASON: &str = "虚拟分轨请使用 CUE 分轨或 SACD 提取";
const DST_DFF_REJECT_MSG: &str = "DST 压缩 DFF 暂不支持直接重封装";
const FLOAT_WAV_REJECT_MSG: &str = "浮点 WAV 暂不支持整数 FLAC 重封装";

const COVER_CANDIDATE_NAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "front.jpg",
    "front.jpeg",
    "front.png",
];

// ============================================================================
// Cancellation Control Handle
// ============================================================================

/// Cooperative cancellation handle shared between IPC commands and background repackage workers.
#[derive(Debug, Clone, Default)]
pub struct RepackageControl {
    cancelled: Arc<AtomicBool>,
}

impl RepackageControl {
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

// ============================================================================
// Path, Cover Art & Atomic Rename Helpers
// ============================================================================

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let unified = stripped.replace('\\', "/");
    if cfg!(target_os = "windows") {
        unified.to_ascii_lowercase()
    } else {
        unified
    }
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    normalize_path_key(a) == normalize_path_key(b)
}

fn make_part_path(final_path: &Path) -> PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

/// Resolve a safe non-clobber output path in the same folder as `source_path`.
/// If `<stem>.<target_ext>` already exists and is not `source_path`, appends ` (repacked)` (or ` (repacked N)`).
fn resolve_non_clobber_target_path(source_path: &Path, target_ext: &str) -> AppResult<PathBuf> {
    let parent = source_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            AppError::InvalidInput(format!(
                "无法解析源文件名: {}",
                source_path.display()
            ))
        })?;

    let primary = parent.join(format!("{stem}.{target_ext}"));
    if paths_refer_to_same_file(source_path, &primary) {
        return Err(AppError::InvalidInput(format!(
            "目标文件路径与源文件相同: {}",
            primary.display()
        )));
    }
    if !primary.exists() {
        return Ok(primary);
    }

    let repacked = parent.join(format!("{stem} (repacked).{target_ext}"));
    if !repacked.exists() && !paths_refer_to_same_file(source_path, &repacked) {
        return Ok(repacked);
    }

    for n in 2u32..=999u32 {
        let candidate = parent.join(format!("{stem} (repacked {n}).{target_ext}"));
        if !candidate.exists() && !paths_refer_to_same_file(source_path, &candidate) {
            return Ok(candidate);
        }
    }

    Err(AppError::Io(format!(
        "无法为 '{}' 分配不冲突的目标文件名",
        source_path.display()
    )))
}

fn atomic_rename_part_to_final(part_path: &Path, final_path: &Path) -> AppResult<()> {
    if let Err(err) = fs::rename(part_path, final_path) {
        let mut recovered = false;
        if err.kind() == ErrorKind::PermissionDenied && final_path.exists() {
            if let Ok(meta) = fs::metadata(final_path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    if fs::set_permissions(final_path, perms).is_ok()
                        && fs::rename(part_path, final_path).is_ok()
                    {
                        recovered = true;
                    }
                }
            }
        }
        if !recovered {
            let _ = fs::remove_file(part_path);
            return Err(AppError::Io(format!(
                "原子重命名重封装文件 '{}' -> '{}' 失败: {err}",
                part_path.display(),
                final_path.display()
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct EmbeddedCoverAsset {
    mime: &'static str,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

fn detect_image_mime_and_dims(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    if bytes.len() >= 24
        && bytes[0..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    {
        let (w, h) = if &bytes[12..16] == b"IHDR" {
            (
                u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
                u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            )
        } else {
            (0, 0)
        };
        return Some(("image/png", w, h));
    }

    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        let (w, h) = parse_jpeg_dimensions(bytes).unwrap_or((0, 0));
        return Some(("image/jpeg", w, h));
    }

    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", 0, 0));
    }

    None
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 4 <= bytes.len() {
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        if matches!(marker, 0xC0 | 0xC1 | 0xC2 | 0xC3) && seg_len >= 7 {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return Some((w, h));
        }
        i += seg_len;
    }
    None
}

fn load_album_cover_asset(album: &LocalAlbum) -> Option<EmbeddedCoverAsset> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref p) = album.cover_path {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            candidates.push(pb);
        }
    }

    let folder = Path::new(&album.folder_path);
    if folder.is_dir() {
        if let Ok(entries) = fs::read_dir(folder) {
            let files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|ent| ent.path()))
                .filter(|p| p.is_file())
                .collect();
            for name in COVER_CANDIDATE_NAMES {
                if let Some(found) = files.iter().find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|s| s.eq_ignore_ascii_case(name))
                }) {
                    candidates.push(found.clone());
                }
            }
        }
        if let Some(deep) = find_folder_cover(folder) {
            candidates.push(deep);
        }
    }

    for path in candidates {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_EMBEDDED_COVER_BYTES as u64 {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.len() > MAX_EMBEDDED_COVER_BYTES {
            continue;
        }
        if let Some((mime, width, height)) = detect_image_mime_and_dims(&bytes) {
            return Some(EmbeddedCoverAsset {
                mime,
                bytes,
                width,
                height,
            });
        }
    }
    None
}

// ============================================================================
// Preview API
// ============================================================================

/// Inspect an album's tracks and report available lossless repackaging modes and per-track eligibility.
pub fn preview_album_repackage(db: &Database, album_id: &str) -> AppResult<RepackagePreview> {
    let trimmed_id = album_id.trim();
    if trimmed_id.is_empty() {
        return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
    }

    let album = db
        .get_local_album(trimmed_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {trimmed_id}")))?;
    let mut tracks = db.get_album_tracks(&album.id)?;
    tracks.sort_by(|a, b| {
        (a.disc_no, a.track_no)
            .cmp(&(b.disc_no, b.track_no))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    let mut has_dff_to_dsf = false;
    let mut has_wav_to_flac = false;
    let mut has_flac_to_wav = false;
    let mut candidates = Vec::with_capacity(tracks.len());

    for track in &tracks {
        let path = Path::new(&track.file_path);
        let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);

        if track.cue_path.is_some() {
            candidates.push(RepackageTrackCandidate {
                track_id: track.id.clone(),
                disc_no: track.disc_no,
                track_no: track.track_no,
                title: track.title.clone(),
                source_path: track.file_path.clone(),
                source_format: track.format.clone(),
                target_format: String::new(),
                mode: String::new(),
                sample_rate: track.sample_rate,
                bit_depth: track.bit_depth,
                size_bytes,
                eligible: false,
                skip_reason: Some(VIRTUAL_SKIP_REASON.to_string()),
            });
            continue;
        }

        if !path.is_file() {
            candidates.push(RepackageTrackCandidate {
                track_id: track.id.clone(),
                disc_no: track.disc_no,
                track_no: track.track_no,
                title: track.title.clone(),
                source_path: track.file_path.clone(),
                source_format: track.format.clone(),
                target_format: String::new(),
                mode: String::new(),
                sample_rate: track.sample_rate,
                bit_depth: track.bit_depth,
                size_bytes: 0,
                eligible: false,
                skip_reason: Some("源文件不存在".to_string()),
            });
            continue;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        match ext.as_str() {
            "dff" => match parse_dff_container(path) {
                Ok(info) => {
                    has_dff_to_dsf = true;
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "DFF".to_string(),
                        target_format: "DSF".to_string(),
                        mode: "dffToDsf".to_string(),
                        sample_rate: info.sample_rate,
                        bit_depth: 1,
                        size_bytes,
                        eligible: true,
                        skip_reason: None,
                    });
                }
                Err(err) => {
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "DFF".to_string(),
                        target_format: "DSF".to_string(),
                        mode: "dffToDsf".to_string(),
                        sample_rate: track.sample_rate,
                        bit_depth: 1,
                        size_bytes,
                        eligible: false,
                        skip_reason: Some(err.to_string()),
                    });
                }
            },
            "wav" => match probe_lossless_pcm_spec(path) {
                Ok(spec) if spec.is_float => {
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "WAV".to_string(),
                        target_format: "FLAC".to_string(),
                        mode: "wavToFlac".to_string(),
                        sample_rate: spec.sample_rate,
                        bit_depth: spec.bits_per_sample,
                        size_bytes,
                        eligible: false,
                        skip_reason: Some(FLOAT_WAV_REJECT_MSG.to_string()),
                    });
                }
                Ok(spec)
                    if matches!(spec.bits_per_sample, 16 | 24 | 32)
                        && (1..=8).contains(&spec.channels)
                        && (1..=655_350).contains(&spec.sample_rate)
                        && spec.total_frames > 0 =>
                {
                    has_wav_to_flac = true;
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "WAV".to_string(),
                        target_format: "FLAC".to_string(),
                        mode: "wavToFlac".to_string(),
                        sample_rate: spec.sample_rate,
                        bit_depth: spec.bits_per_sample,
                        size_bytes,
                        eligible: true,
                        skip_reason: None,
                    });
                }
                Ok(spec) => {
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "WAV".to_string(),
                        target_format: "FLAC".to_string(),
                        mode: "wavToFlac".to_string(),
                        sample_rate: spec.sample_rate,
                        bit_depth: spec.bits_per_sample,
                        size_bytes,
                        eligible: false,
                        skip_reason: Some(format!(
                            "不支持 {}-bit / {} 声道 / {} Hz 封装为 FLAC",
                            spec.bits_per_sample, spec.channels, spec.sample_rate
                        )),
                    });
                }
                Err(_) => {
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "WAV".to_string(),
                        target_format: "FLAC".to_string(),
                        mode: "wavToFlac".to_string(),
                        sample_rate: track.sample_rate,
                        bit_depth: track.bit_depth,
                        size_bytes,
                        eligible: false,
                        skip_reason: Some("无法解析 WAV 容器参数".to_string()),
                    });
                }
            },
            "flac" => match probe_lossless_pcm_spec(path) {
                Ok(spec)
                    if matches!(spec.bits_per_sample, 16 | 24 | 32)
                        && (1..=8).contains(&spec.channels)
                        && spec.sample_rate > 0 =>
                {
                    has_flac_to_wav = true;
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "FLAC".to_string(),
                        target_format: "WAV".to_string(),
                        mode: "flacToWav".to_string(),
                        sample_rate: spec.sample_rate,
                        bit_depth: spec.bits_per_sample,
                        size_bytes,
                        eligible: true,
                        skip_reason: None,
                    });
                }
                Ok(spec) => {
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "FLAC".to_string(),
                        target_format: "WAV".to_string(),
                        mode: "flacToWav".to_string(),
                        sample_rate: spec.sample_rate,
                        bit_depth: spec.bits_per_sample,
                        size_bytes,
                        eligible: false,
                        skip_reason: Some(format!(
                            "暂不支持 {}-bit FLAC 重封装为 WAV",
                            spec.bits_per_sample
                        )),
                    });
                }
                Err(_) => {
                    candidates.push(RepackageTrackCandidate {
                        track_id: track.id.clone(),
                        disc_no: track.disc_no,
                        track_no: track.track_no,
                        title: track.title.clone(),
                        source_path: track.file_path.clone(),
                        source_format: "FLAC".to_string(),
                        target_format: "WAV".to_string(),
                        mode: "flacToWav".to_string(),
                        sample_rate: track.sample_rate,
                        bit_depth: track.bit_depth,
                        size_bytes,
                        eligible: false,
                        skip_reason: Some("无法解析 FLAC 容器参数".to_string()),
                    });
                }
            },
            _ => {
                let src_fmt = if !track.format.trim().is_empty() {
                    track.format.clone()
                } else {
                    ext.to_ascii_uppercase()
                };
                candidates.push(RepackageTrackCandidate {
                    track_id: track.id.clone(),
                    disc_no: track.disc_no,
                    track_no: track.track_no,
                    title: track.title.clone(),
                    source_path: track.file_path.clone(),
                    source_format: src_fmt,
                    target_format: String::new(),
                    mode: String::new(),
                    sample_rate: track.sample_rate,
                    bit_depth: track.bit_depth,
                    size_bytes,
                    eligible: false,
                    skip_reason: Some("当前格式不支持或无需无损重封装".to_string()),
                });
            }
        }
    }

    let mut available_modes = Vec::new();
    if has_dff_to_dsf {
        available_modes.push("dffToDsf".to_string());
    }
    if has_wav_to_flac {
        available_modes.push("wavToFlac".to_string());
    }
    if has_flac_to_wav {
        available_modes.push("flacToWav".to_string());
    }
    let default_mode = available_modes.first().cloned();

    Ok(RepackagePreview {
        album_id: album.id,
        album_title: album.title,
        folder_path: album.folder_path,
        available_modes,
        default_mode,
        tracks: candidates,
    })
}

// ============================================================================
// Engine A: Philips DSDIFF (`.dff`) -> Sony `.dsf` + ID3v2.3 + SHA-256 Readback
// ============================================================================

#[derive(Debug, Clone)]
struct DffContainerInfo {
    sample_rate: u32,
    channels: u16,
    dsd_data_offset: u64,
    valid_bytes_per_channel: u64,
    sample_count: u64,
    diin_title: Option<String>,
    diin_artist: Option<String>,
}

fn read_exact_at(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)?;
    Ok(())
}

fn parse_dff_container(path: &Path) -> AppResult<DffContainerInfo> {
    let mut file = File::open(path).map_err(|e| {
        AppError::Io(format!("无法打开 DFF 文件 '{}': {e}", path.display()))
    })?;
    let file_size = file.metadata()?.len();
    if file_size < 16 {
        return Err(AppError::Parse("DFF 文件头不足 16 字节".to_string()));
    }

    let mut top = [0u8; 16];
    read_exact_at(&mut file, 0, &mut top)?;
    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return Err(AppError::Parse("不是有效的 Philips DSDIFF (FRM8/DSD) 文件".to_string()));
    }

    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 0;
    let mut is_dst = false;
    let mut unsupported_cmpr: Option<String> = None;
    let mut dsd_chunk: Option<(u64, u64)> = None;
    let mut diin_title: Option<String> = None;
    let mut diin_artist: Option<String> = None;

    let mut pos: u64 = 16;
    for _ in 0..256 {
        if pos.saturating_add(12) > file_size {
            break;
        }
        let mut ck = [0u8; 12];
        if read_exact_at(&mut file, pos, &mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let size = u64::from_be_bytes([
            ck[4], ck[5], ck[6], ck[7], ck[8], ck[9], ck[10], ck[11],
        ]);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(file_size);

        match id {
            b"PROP" if size >= 4 => {
                let mut ptype = [0u8; 4];
                if read_exact_at(&mut file, data_start, &mut ptype).is_ok() && &ptype == b"SND " {
                    let mut sub_pos = data_start + 4;
                    for _ in 0..64 {
                        if sub_pos.saturating_add(12) > data_end {
                            break;
                        }
                        let mut sub_ck = [0u8; 12];
                        if read_exact_at(&mut file, sub_pos, &mut sub_ck).is_err() {
                            break;
                        }
                        let sub_id = &sub_ck[0..4];
                        let sub_sz = u64::from_be_bytes([
                            sub_ck[4], sub_ck[5], sub_ck[6], sub_ck[7], sub_ck[8], sub_ck[9],
                            sub_ck[10], sub_ck[11],
                        ]);
                        let sub_data = sub_pos + 12;
                        match sub_id {
                            b"FS  " if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_exact_at(&mut file, sub_data, &mut b).is_ok() {
                                    sample_rate = u32::from_be_bytes(b);
                                }
                            }
                            b"CHNL" if sub_sz >= 2 => {
                                let mut b = [0u8; 2];
                                if read_exact_at(&mut file, sub_data, &mut b).is_ok() {
                                    channels = u16::from_be_bytes(b);
                                }
                            }
                            b"CMPR" if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_exact_at(&mut file, sub_data, &mut b).is_ok() {
                                    if &b == b"DST " {
                                        is_dst = true;
                                    } else if &b != b"DSD " {
                                        unsupported_cmpr =
                                            Some(String::from_utf8_lossy(&b).trim().to_string());
                                    }
                                }
                            }
                            _ => {}
                        }
                        let next = sub_data.saturating_add(sub_sz.saturating_add(sub_sz & 1));
                        if next <= sub_pos {
                            break;
                        }
                        sub_pos = next;
                    }
                }
            }
            b"DSD " => {
                dsd_chunk = Some((data_start, size));
            }
            b"DST " => {
                is_dst = true;
            }
            b"DIIN" => {
                let mut sub_pos = data_start;
                for _ in 0..64 {
                    if sub_pos.saturating_add(12) > data_end {
                        break;
                    }
                    let mut sub_ck = [0u8; 12];
                    if read_exact_at(&mut file, sub_pos, &mut sub_ck).is_err() {
                        break;
                    }
                    let sub_id = &sub_ck[0..4];
                    let sub_sz = u64::from_be_bytes([
                        sub_ck[4], sub_ck[5], sub_ck[6], sub_ck[7], sub_ck[8], sub_ck[9],
                        sub_ck[10], sub_ck[11],
                    ]);
                    let sub_data = sub_pos + 12;
                    if (sub_id == b"DIAR" || sub_id == b"DITI") && sub_sz >= 4 && sub_sz <= 2048 {
                        let mut len_buf = [0u8; 4];
                        if read_exact_at(&mut file, sub_data, &mut len_buf).is_ok() {
                            let str_len = (u32::from_be_bytes(len_buf) as u64).min(sub_sz - 4);
                            let mut text_buf = vec![0u8; str_len as usize];
                            if read_exact_at(&mut file, sub_data + 4, &mut text_buf).is_ok() {
                                let text = String::from_utf8_lossy(&text_buf).trim().to_string();
                                if !text.is_empty() {
                                    if sub_id == b"DIAR" {
                                        diin_artist = Some(text);
                                    } else {
                                        diin_title = Some(text);
                                    }
                                }
                            }
                        }
                    }
                    let next = sub_data.saturating_add(sub_sz.saturating_add(sub_sz & 1));
                    if next <= sub_pos {
                        break;
                    }
                    sub_pos = next;
                }
            }
            _ => {}
        }

        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));
        if next_pos <= pos || next_pos >= file_size {
            break;
        }
        pos = next_pos;
    }

    if is_dst {
        return Err(AppError::InvalidInput(DST_DFF_REJECT_MSG.to_string()));
    }
    if let Some(cmpr) = unsupported_cmpr {
        return Err(AppError::InvalidInput(format!(
            "不支持的 DFF 压缩编码 '{cmpr}'"
        )));
    }
    if sample_rate == 0 || !(1..=6).contains(&channels) {
        return Err(AppError::Parse(format!(
            "DFF 采样率或声道数无效（sample_rate={sample_rate}, channels={channels}）"
        )));
    }

    let Some((dsd_data_offset, dsd_data_size)) = dsd_chunk else {
        return Err(AppError::Parse("DFF 缺少未压缩的 DSD 音频数据区块".to_string()));
    };
    if dsd_data_size == 0 || dsd_data_offset.saturating_add(dsd_data_size) > file_size {
        return Err(AppError::Parse("DFF DSD 音频数据区块为空或已截断".to_string()));
    }
    if dsd_data_size % (channels as u64) != 0 {
        return Err(AppError::Parse(format!(
            "DFF DSD 音频数据长度（{dsd_data_size} 字节）未按 {channels} 声道整数对齐"
        )));
    }

    let valid_bytes_per_channel = dsd_data_size / (channels as u64);
    if valid_bytes_per_channel == 0 {
        return Err(AppError::Parse("DFF 不包含有效 1-bit DSD 数据".to_string()));
    }
    let sample_count = valid_bytes_per_channel
        .checked_mul(8)
        .ok_or_else(|| AppError::Parse("DFF 采样点数溢出".to_string()))?;

    Ok(DffContainerInfo {
        sample_rate,
        channels,
        dsd_data_offset,
        valid_bytes_per_channel,
        sample_count,
        diin_title,
        diin_artist,
    })
}

fn dsf_channel_type_for_count(channels: u16) -> AppResult<u32> {
    match channels {
        1 => Ok(1), // Mono
        2 => Ok(2), // Stereo
        3 => Ok(3), // 3 channels
        4 => Ok(4), // Quad
        5 => Ok(6), // 5 channels
        6 => Ok(7), // 5.1 channels
        other => Err(AppError::InvalidInput(format!(
            "Sony DSF 容器不支持 {other} 声道布局"
        ))),
    }
}

#[inline]
fn encode_synchsafe_u32(value: u32) -> [u8; 4] {
    [
        ((value >> 21) & 0x7F) as u8,
        ((value >> 14) & 0x7F) as u8,
        ((value >> 7) & 0x7F) as u8,
        (value & 0x7F) as u8,
    ]
}

fn push_id3v23_utf16le_frame(out: &mut Vec<u8>, frame_id: &[u8; 4], raw_text: &str) {
    let cleaned: String = raw_text.chars().filter(|&c| c != '\0').collect();
    let text = cleaned.trim();
    if text.is_empty() {
        return;
    }
    let utf16_units: Vec<u16> = text.encode_utf16().collect();
    let body_len = 3usize.saturating_add(utf16_units.len().saturating_mul(2));
    let Ok(body_len_u32) = u32::try_from(body_len) else {
        return;
    };

    out.reserve(10 + body_len);
    out.extend_from_slice(frame_id);
    out.extend_from_slice(&body_len_u32.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]);
    out.push(0x01); // UTF-16 with BOM
    out.push(0xFF);
    out.push(0xFE);
    for unit in utf16_units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

fn push_id3v23_apic_frame(out: &mut Vec<u8>, cover: &EmbeddedCoverAsset) {
    if cover.bytes.is_empty() || cover.bytes.len() > MAX_EMBEDDED_COVER_BYTES {
        return;
    }
    let mime_bytes = cover.mime.as_bytes();
    // Encoding(1) + MIME + NUL(1) + PicType(1=FrontCover 0x03) + EmptyDesc NUL(1) + image data
    let body_len = 1usize
        .saturating_add(mime_bytes.len())
        .saturating_add(1)
        .saturating_add(1)
        .saturating_add(1)
        .saturating_add(cover.bytes.len());
    let Ok(body_len_u32) = u32::try_from(body_len) else {
        return;
    };

    out.reserve(10 + body_len);
    out.extend_from_slice(b"APIC");
    out.extend_from_slice(&body_len_u32.to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]);
    out.push(0x00); // ISO-8859-1 encoding for MIME & description
    out.extend_from_slice(mime_bytes);
    out.push(0x00);
    out.push(0x03); // Cover (front)
    out.push(0x00); // Empty description NUL terminator
    out.extend_from_slice(&cover.bytes);
}

fn build_dsf_id3v23_chunk(
    title: &str,
    artist: &str,
    album: &str,
    track_no: u32,
    total_tracks: u32,
    disc_no: u32,
    cover: Option<&EmbeddedCoverAsset>,
) -> Vec<u8> {
    let mut frames = Vec::with_capacity(256 + cover.map_or(0, |c| c.bytes.len() + 32));
    push_id3v23_utf16le_frame(&mut frames, b"TIT2", title);
    push_id3v23_utf16le_frame(&mut frames, b"TPE1", artist);
    push_id3v23_utf16le_frame(&mut frames, b"TALB", album);
    if track_no > 0 {
        let trck = if total_tracks > 0 {
            format!("{track_no}/{total_tracks}")
        } else {
            track_no.to_string()
        };
        push_id3v23_utf16le_frame(&mut frames, b"TRCK", &trck);
    }
    if disc_no > 0 {
        push_id3v23_utf16le_frame(&mut frames, b"TPOS", &disc_no.to_string());
    }
    if let Some(cov) = cover {
        if frames.len().saturating_add(cov.bytes.len() + 64) <= MAX_ID3_SYNCHSAFE_SIZE {
            push_id3v23_apic_frame(&mut frames, cov);
        }
    }

    if frames.is_empty() {
        return Vec::new();
    }
    if frames.len() > MAX_ID3_SYNCHSAFE_SIZE {
        frames.truncate(MAX_ID3_SYNCHSAFE_SIZE);
    }

    let mut tag = Vec::with_capacity(10 + frames.len());
    tag.extend_from_slice(b"ID3");
    tag.push(0x03); // ID3v2.3
    tag.push(0x00);
    tag.push(0x00);
    tag.extend_from_slice(&encode_synchsafe_u32(frames.len() as u32));
    tag.extend_from_slice(&frames);
    tag
}

/// Read back a written `.dsf.part` file from disk, parse its `fmt ` and `data` chunks, verify
/// `0x96` tail padding in the final block of every channel, re-reverse LSB -> MSB & re-interleave
/// exact `sample_count / 8` active bytes per channel, and compute SHA-256 hex digest.
fn verify_dsf_readback_sha256(
    part_path: &Path,
    expected_channels: u16,
    expected_sample_rate: u32,
    expected_sample_count: u64,
    control: &RepackageControl,
) -> AppResult<Option<String>> {
    let mut file = File::open(part_path).map_err(|e| {
        AppError::Io(format!(
            "回读校验无法打开临时 DSF 文件 '{}': {e}",
            part_path.display()
        ))
    })?;
    let file_size = file.metadata()?.len();
    if file_size < DSF_HEADER_BYTES as u64 {
        return Err(AppError::Internal("回读 DSF 临时文件头长度异常".to_string()));
    }

    let mut dsd_hdr = [0u8; 28];
    read_exact_at(&mut file, 0, &mut dsd_hdr)?;
    if &dsd_hdr[0..4] != b"DSD " {
        return Err(AppError::Internal("回读 DSF 缺少 DSD 头部标识".to_string()));
    }
    let dsd_chunk_size = u64::from_le_bytes([
        dsd_hdr[4], dsd_hdr[5], dsd_hdr[6], dsd_hdr[7], dsd_hdr[8], dsd_hdr[9], dsd_hdr[10],
        dsd_hdr[11],
    ]);
    let declared_total_size = u64::from_le_bytes([
        dsd_hdr[12], dsd_hdr[13], dsd_hdr[14], dsd_hdr[15], dsd_hdr[16], dsd_hdr[17], dsd_hdr[18],
        dsd_hdr[19],
    ]);
    if declared_total_size != file_size {
        return Err(AppError::Internal(format!(
            "回读 DSF 总大小不匹配（头声明 {declared_total_size} != 实盘 {file_size}）"
        )));
    }

    let mut fmt = [0u8; 52];
    read_exact_at(&mut file, dsd_chunk_size, &mut fmt)?;
    if &fmt[0..4] != b"fmt " {
        return Err(AppError::Internal("回读 DSF 缺少 fmt 区块".to_string()));
    }
    let fmt_chunk_size = u64::from_le_bytes([
        fmt[4], fmt[5], fmt[6], fmt[7], fmt[8], fmt[9], fmt[10], fmt[11],
    ]);
    let channels = u32::from_le_bytes([fmt[24], fmt[25], fmt[26], fmt[27]]) as u16;
    let sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    let bits_per_sample = u32::from_le_bytes([fmt[32], fmt[33], fmt[34], fmt[35]]);
    let sample_count = u64::from_le_bytes([
        fmt[36], fmt[37], fmt[38], fmt[39], fmt[40], fmt[41], fmt[42], fmt[43],
    ]);
    let block_size = u32::from_le_bytes([fmt[44], fmt[45], fmt[46], fmt[47]]) as usize;

    if channels != expected_channels
        || sample_rate != expected_sample_rate
        || bits_per_sample != 1
        || sample_count != expected_sample_count
        || block_size != DSF_BLOCK_SIZE_PER_CHANNEL
    {
        return Err(AppError::Internal(
            "回读 DSF fmt 参数与源 DFF 不一致".to_string(),
        ));
    }

    let data_offset = dsd_chunk_size.saturating_add(fmt_chunk_size);
    let mut data_hdr = [0u8; 12];
    read_exact_at(&mut file, data_offset, &mut data_hdr)?;
    if &data_hdr[0..4] != b"data" {
        return Err(AppError::Internal("回读 DSF 缺少 data 区块".to_string()));
    }
    let data_chunk_size = u64::from_le_bytes([
        data_hdr[4], data_hdr[5], data_hdr[6], data_hdr[7], data_hdr[8], data_hdr[9],
        data_hdr[10], data_hdr[11],
    ]);

    let valid_bytes_per_ch = sample_count / 8;
    let num_blocks = valid_bytes_per_ch.div_ceil(block_size as u64);
    let ch = channels as usize;
    let superblock_bytes = block_size * ch;
    let expected_payload_bytes = num_blocks.saturating_mul(superblock_bytes as u64);
    if data_chunk_size < 12u64.saturating_add(expected_payload_bytes) {
        return Err(AppError::Internal("回读 DSF data 区块长度不足".to_string()));
    }

    file.seek(SeekFrom::Start(data_offset + 12))?;
    let mut sb_buf = vec![0u8; superblock_bytes];
    let mut interleaved = vec![0u8; superblock_bytes];
    let mut hasher = Sha256::new();
    let mut remaining_per_ch = valid_bytes_per_ch;

    for _ in 0..num_blocks {
        if control.is_cancelled() {
            return Ok(None);
        }
        file.read_exact(&mut sb_buf)?;
        let active_per_ch = remaining_per_ch.min(block_size as u64) as usize;

        for c in 0..ch {
            let ch_slice = &sb_buf[c * block_size..(c + 1) * block_size];
            for i in 0..active_per_ch {
                interleaved[i * ch + c] = ch_slice[i].reverse_bits();
            }
            // Enforce strict 0x96 zero-DC DSD silence on all unused tail padding bytes.
            if active_per_ch < block_size
                && ch_slice[active_per_ch..block_size]
                    .iter()
                    .any(|&b| b != DSD_SILENCE_LSB)
            {
                return Err(AppError::Internal(
                    "回读 DSF 末块尾部填充字节不是标准的 0x96 零直流静音".to_string(),
                ));
            }
        }

        hasher.update(&interleaved[..active_per_ch * ch]);
        remaining_per_ch = remaining_per_ch.saturating_sub(active_per_ch as u64);
    }

    Ok(Some(hasher.finalize_hex()))
}

enum SingleTrackRepackageStatus {
    Converted(RepackageTrackOutcome),
    Cancelled,
}

#[allow(clippy::too_many_arguments)]
fn repackage_dff_to_dsf<F>(
    source_path: &Path,
    track: &LocalTrack,
    album: &LocalAlbum,
    total_album_tracks: u32,
    cover: Option<&EmbeddedCoverAsset>,
    replace_source: bool,
    control: &RepackageControl,
    on_stage: &mut F,
) -> AppResult<SingleTrackRepackageStatus>
where
    F: FnMut(&str, f64),
{
    let info = parse_dff_container(source_path)?;
    let bytes_before = fs::metadata(source_path)?.len();
    let channel_type = dsf_channel_type_for_count(info.channels)?;
    let final_path = resolve_non_clobber_target_path(source_path, "dsf")?;
    let part_path = make_part_path(&final_path);

    let ch = info.channels as usize;
    let num_blocks = info
        .valid_bytes_per_channel
        .div_ceil(DSF_BLOCK_SIZE_PER_CHANNEL as u64);
    let data_payload_bytes = num_blocks
        .checked_mul((DSF_BLOCK_SIZE_PER_CHANNEL * ch) as u64)
        .ok_or_else(|| AppError::Parse("DSF 数据块长度溢出".to_string()))?;
    let data_chunk_size = 12u64
        .checked_add(data_payload_bytes)
        .ok_or_else(|| AppError::Parse("DSF data 块大小溢出".to_string()))?;

    let title = if !track.title.trim().is_empty() {
        track.title.trim().to_string()
    } else if let Some(ref t) = info.diin_title {
        t.clone()
    } else {
        source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track")
            .to_string()
    };
    let artist = if !track.artist.trim().is_empty() {
        track.artist.trim().to_string()
    } else if !album.artist.trim().is_empty() {
        album.artist.trim().to_string()
    } else {
        info.diin_artist.clone().unwrap_or_default()
    };

    let id3_chunk = build_dsf_id3v23_chunk(
        &title,
        &artist,
        &album.title,
        track.track_no,
        total_album_tracks,
        track.disc_no,
        cover,
    );

    let write_res: AppResult<Option<String>> = (|| {
        let mut src = File::open(source_path)?;
        src.seek(SeekFrom::Start(info.dsd_data_offset))?;

        let out_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| {
                AppError::Io(format!(
                    "无法创建临时 DSF 文件 '{}': {e}",
                    part_path.display()
                ))
            })?;
        let mut writer = BufWriter::with_capacity(256 * 1024, out_file);

        // Write 92-byte DSF header (with placeholder total_file_size & metadata_pointer).
        let mut hdr = [0u8; DSF_HEADER_BYTES];
        hdr[0..4].copy_from_slice(b"DSD ");
        hdr[4..12].copy_from_slice(&28u64.to_le_bytes());
        hdr[12..20].copy_from_slice(&0u64.to_le_bytes());
        hdr[20..28].copy_from_slice(&0u64.to_le_bytes());
        hdr[28..32].copy_from_slice(b"fmt ");
        hdr[32..40].copy_from_slice(&52u64.to_le_bytes());
        hdr[40..44].copy_from_slice(&1u32.to_le_bytes());
        hdr[44..48].copy_from_slice(&0u32.to_le_bytes());
        hdr[48..52].copy_from_slice(&channel_type.to_le_bytes());
        hdr[52..56].copy_from_slice(&(info.channels as u32).to_le_bytes());
        hdr[56..60].copy_from_slice(&info.sample_rate.to_le_bytes());
        hdr[60..64].copy_from_slice(&1u32.to_le_bytes()); // LSB-first 1-bit DSD
        hdr[64..72].copy_from_slice(&info.sample_count.to_le_bytes());
        hdr[72..76].copy_from_slice(&(DSF_BLOCK_SIZE_PER_CHANNEL as u32).to_le_bytes());
        hdr[76..80].copy_from_slice(&0u32.to_le_bytes());
        hdr[80..84].copy_from_slice(b"data");
        hdr[84..92].copy_from_slice(&data_chunk_size.to_le_bytes());
        writer.write_all(&hdr)?;

        let mut src_hasher = Sha256::new();
        let mut in_buf = vec![0u8; DSF_BLOCK_SIZE_PER_CHANNEL * ch];
        let mut ch_blocks: Vec<Vec<u8>> = (0..ch)
            .map(|_| vec![DSD_SILENCE_LSB; DSF_BLOCK_SIZE_PER_CHANNEL])
            .collect();

        let mut remaining_per_ch = info.valid_bytes_per_channel;
        let mut blocks_done: u64 = 0;

        while remaining_per_ch > 0 {
            if control.is_cancelled() {
                return Ok(None);
            }
            let take_per_ch = remaining_per_ch.min(DSF_BLOCK_SIZE_PER_CHANNEL as u64) as usize;
            let take_bytes = take_per_ch * ch;
            src.read_exact(&mut in_buf[..take_bytes])?;

            // Hash exact MSB-first active DSD bytes prior to bit reversal.
            src_hasher.update(&in_buf[..take_bytes]);

            for i in 0..take_per_ch {
                for (c, dst_ch) in ch_blocks.iter_mut().enumerate() {
                    dst_ch[i] = in_buf[i * ch + c].reverse_bits();
                }
            }
            if take_per_ch < DSF_BLOCK_SIZE_PER_CHANNEL {
                for dst_ch in &mut ch_blocks {
                    dst_ch[take_per_ch..DSF_BLOCK_SIZE_PER_CHANNEL].fill(DSD_SILENCE_LSB);
                }
            }
            for dst_ch in &ch_blocks {
                writer.write_all(dst_ch)?;
            }

            remaining_per_ch = remaining_per_ch.saturating_sub(take_per_ch as u64);
            blocks_done += 1;
            if blocks_done % 128 == 0 && num_blocks > 0 {
                on_stage("converting", (blocks_done as f64 / num_blocks as f64) * 0.7);
            }
        }

        let metadata_offset = if id3_chunk.is_empty() {
            0u64
        } else {
            (DSF_HEADER_BYTES as u64).saturating_add(data_payload_bytes)
        };
        if !id3_chunk.is_empty() {
            writer.write_all(&id3_chunk)?;
        }
        let total_file_size = (DSF_HEADER_BYTES as u64)
            .saturating_add(data_payload_bytes)
            .saturating_add(id3_chunk.len() as u64);

        writer.flush()?;
        let mut raw_file = writer
            .into_inner()
            .map_err(|e| AppError::Io(format!("刷新 DSF 缓冲失败: {}", e.error())))?;
        raw_file.seek(SeekFrom::Start(12))?;
        let mut patch = [0u8; 16];
        patch[0..8].copy_from_slice(&total_file_size.to_le_bytes());
        patch[8..16].copy_from_slice(&metadata_offset.to_le_bytes());
        raw_file.write_all(&patch)?;
        raw_file.flush()?;
        let _ = raw_file.sync_data();

        Ok(Some(src_hasher.finalize_hex()))
    })();

    let source_hash = match write_res {
        Ok(Some(h)) => h,
        Ok(None) => {
            let _ = fs::remove_file(&part_path);
            return Ok(SingleTrackRepackageStatus::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    // Mandatory post-write readback SHA-256 bit-exact verification.
    on_stage("verifying", 0.8);
    let verified_output_hash = match verify_dsf_readback_sha256(
        &part_path,
        info.channels,
        info.sample_rate,
        info.sample_count,
        control,
    ) {
        Ok(Some(h)) => h,
        Ok(None) => {
            let _ = fs::remove_file(&part_path);
            return Ok(SingleTrackRepackageStatus::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    if verified_output_hash != source_hash {
        let _ = fs::remove_file(&part_path);
        return Err(AppError::Internal(format!(
            "DSF 回读逐位校验失败（SHA-256 不一致: {} != {}），已自动清理临时文件",
            source_hash, verified_output_hash
        )));
    }

    atomic_rename_part_to_final(&part_path, &final_path)?;
    let bytes_after = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);

    let mut source_replaced = false;
    if replace_source && final_path.is_file() && !paths_refer_to_same_file(source_path, &final_path)
    {
        if let Err(err) = fs::remove_file(source_path) {
            warn!(
                "Failed to remove source DFF '{}' after verified DSF repackage: {}",
                source_path.display(),
                err
            );
        } else {
            source_replaced = true;
        }
    }

    on_stage("done", 1.0);
    Ok(SingleTrackRepackageStatus::Converted(
        RepackageTrackOutcome {
            track_id: track.id.clone(),
            title,
            source_path: source_path.to_string_lossy().into_owned(),
            output_path: final_path.to_string_lossy().into_owned(),
            hash_algorithm: "SHA-256".to_string(),
            source_hash,
            verified_output_hash,
            bytes_before,
            bytes_after,
            source_replaced,
        },
    ))
}

// ============================================================================
// Engine B: Pure-Rust RFC 9639 Lossless FLAC Encoder (`WAV -> FLAC`)
// ============================================================================

const fn build_flac_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn build_flac_crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static FLAC_CRC8_TABLE: [u8; 256] = build_flac_crc8_table();
static FLAC_CRC16_TABLE: [u16; 256] = build_flac_crc16_table();

fn compute_flac_crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &b in data {
        crc = FLAC_CRC8_TABLE[(crc ^ b) as usize];
    }
    crc
}

fn compute_flac_crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc = (crc << 8) ^ FLAC_CRC16_TABLE[((crc >> 8) as u8 ^ b) as usize];
    }
    crc
}

struct FlacBitWriter {
    buf: Vec<u8>,
    acc: u64,
    acc_bits: u32,
}

impl FlacBitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            acc: 0,
            acc_bits: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, val: u64, n: u32) {
        if n == 0 {
            return;
        }
        let masked = if n >= 64 { val } else { val & ((1u64 << n) - 1) };
        let mut rem = n;
        while rem > 0 {
            let take = rem.min(32);
            let shift = rem - take;
            let part = (masked >> shift) & ((1u64 << take) - 1);
            self.acc = (self.acc << take) | part;
            self.acc_bits += take;
            while self.acc_bits >= 8 {
                self.acc_bits -= 8;
                self.buf.push((self.acc >> self.acc_bits) as u8);
            }
            if self.acc_bits == 0 {
                self.acc = 0;
            } else {
                self.acc &= (1u64 << self.acc_bits) - 1;
            }
            rem -= take;
        }
    }

    #[inline]
    fn write_signed_bits(&mut self, val: i64, n: u32) {
        let mask = if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
        self.write_bits((val as u64) & mask, n);
    }

    #[inline]
    fn write_unary(&mut self, mut zeros: u64) {
        while zeros >= 32 {
            self.write_bits(0, 32);
            zeros -= 32;
        }
        if zeros > 0 {
            self.write_bits(0, zeros as u32);
        }
        self.write_bits(1, 1);
    }

    fn write_bytes_aligned(&mut self, bytes: &[u8]) {
        debug_assert_eq!(self.acc_bits, 0);
        self.buf.extend_from_slice(bytes);
    }

    fn align_zero(&mut self) {
        if self.acc_bits > 0 {
            let pad = 8 - self.acc_bits;
            self.buf.push((self.acc << pad) as u8);
            self.acc = 0;
            self.acc_bits = 0;
        }
    }

    fn finish_frame_with_crc16(mut self) -> Vec<u8> {
        self.align_zero();
        let crc16 = compute_flac_crc16(&self.buf);
        self.buf.extend_from_slice(&crc16.to_be_bytes());
        self.buf
    }
}

fn encode_flac_utf8_number(v: u64, out: &mut Vec<u8>) {
    if v <= 0x7F {
        out.push(v as u8);
    } else if v <= 0x7FF {
        out.push(0xC0 | ((v >> 6) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v <= 0xFFFF {
        out.push(0xE0 | ((v >> 12) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v <= 0x1F_FFFF {
        out.push(0xF0 | ((v >> 18) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v <= 0x3FF_FFFF {
        out.push(0xF8 | ((v >> 24) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else {
        out.push(0xFC | (((v >> 30) & 0x01) as u8));
        out.push(0x80 | (((v >> 24) & 0x3F) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    }
}

const FLAC_RESIDUAL_MIN: i64 = -(i32::MAX as i64); // -2_147_483_647 (RFC 9639 §9.2.5 forbids -2^31)
const FLAC_RESIDUAL_MAX: i64 = i32::MAX as i64; // 2_147_483_647
const FLAC_MAX_FOLDED_RESIDUAL: u64 = 0xFFFF_FFFE;

/// RFC 9639 §9.2.5 requires every coded FLAC residual to lie in `-2_147_483_647..=2_147_483_647`
/// (must not equal `-2^31`, i.e. zigzag-folded value `<= 0xFFFF_FFFE`) so external decoders
/// (`libFLAC`, FFmpeg, `libmpv`) never reject 32-bit PCM or 33-bit side-channel frames.
#[inline]
fn residual_fits_rfc9639(r: i64) -> bool {
    (FLAC_RESIDUAL_MIN..=FLAC_RESIDUAL_MAX).contains(&r)
}

#[inline]
fn zigzag_encode(r: i64) -> Option<u64> {
    if r >= 0 {
        (r as u64).checked_mul(2)
    } else {
        r.unsigned_abs().checked_mul(2)?.checked_sub(1)
    }
}

#[derive(Debug, Clone, Copy)]
enum RicePartitionSpec {
    Rice { k: u32 },
    Escaped { esc_bps: u32 },
}

#[derive(Debug, Clone)]
struct ResidualPlan {
    coding_method: u8, // 0 = RICE (4-bit param), 1 = RICE2 (5-bit param)
    partition_order: u32,
    partitions: Vec<RicePartitionSpec>,
    total_bits: usize,
}

fn signed_bits_needed_for_range(min_r: i64, max_r: i64) -> Option<u32> {
    if min_r == 0 && max_r == 0 {
        return Some(0);
    }
    for b in 1u32..=31u32 {
        let lo = -(1i64 << (b - 1));
        let hi = (1i64 << (b - 1)) - 1;
        if min_r >= lo && max_r <= hi {
            return Some(b);
        }
    }
    None
}

fn plan_single_rice_partition(
    slice: &[i64],
    param_bits: u32,
    max_k: u32,
) -> Option<(RicePartitionSpec, usize)> {
    if slice.is_empty() {
        return Some((RicePartitionSpec::Rice { k: 0 }, param_bits as usize));
    }

    let mut min_r = i64::MAX;
    let mut max_r = i64::MIN;
    let mut max_folded = 0u64;
    let mut sum_folded = 0u128;

    for &r in slice {
        if !residual_fits_rfc9639(r) {
            return None;
        }
        if r < min_r {
            min_r = r;
        }
        if r > max_r {
            max_r = r;
        }
        let f = zigzag_encode(r)?;
        if f > FLAC_MAX_FOLDED_RESIDUAL {
            return None;
        }
        if f > max_folded {
            max_folded = f;
        }
        sum_folded += f as u128;
    }

    let mut best: Option<(RicePartitionSpec, usize)> = None;

    // Evaluate escaped partition option (handles all-zero partitions in 9/10 bits and outliers cleanly).
    if let Some(esc_bps) = signed_bits_needed_for_range(min_r, max_r) {
        let cost = (param_bits as usize) + 5 + slice.len() * (esc_bps as usize);
        best = Some((RicePartitionSpec::Escaped { esc_bps }, cost));
    }

    // Find smallest safe Rice parameter keeping unary quotient <= 4096.
    let mut k_min = 0u32;
    while k_min <= max_k && (max_folded >> k_min) > 4096 {
        k_min += 1;
    }
    if k_min <= max_k {
        let mean = (sum_folded / (slice.len() as u128)) as u64;
        let k_est = if mean == 0 {
            0
        } else {
            (63 - mean.leading_zeros()).min(max_k)
        };
        let lo_k = k_min.max(k_est.saturating_sub(2));
        let hi_k = k_est.saturating_add(2).min(max_k);

        let mut eval_k = |k: u32| {
            let mut bits = param_bits as u64;
            let k_u64 = k as u64;
            for &r in slice {
                if !residual_fits_rfc9639(r) {
                    return;
                }
                let Some(f) = zigzag_encode(r) else {
                    return;
                };
                if f > FLAC_MAX_FOLDED_RESIDUAL {
                    return;
                }
                bits = bits.saturating_add((f >> k).saturating_add(1).saturating_add(k_u64));
                if let Some((_, cur_best)) = best {
                    if bits >= cur_best as u64 {
                        return;
                    }
                }
            }
            if let Ok(cost) = usize::try_from(bits) {
                if best.map_or(true, |(_, b)| cost < b) {
                    best = Some((RicePartitionSpec::Rice { k }, cost));
                }
            }
        };

        if lo_k <= hi_k {
            for k in lo_k..=hi_k {
                eval_k(k);
            }
        } else {
            eval_k(k_min);
        }
    }

    best
}

fn plan_optimal_residuals(
    residuals: &[i64],
    block_size: usize,
    predictor_order: usize,
    max_budget_bits: usize,
) -> Option<ResidualPlan> {
    if block_size > residuals.len()
        || predictor_order > block_size
        || residuals[predictor_order..block_size]
            .iter()
            .any(|&r| !residual_fits_rfc9639(r))
    {
        return None;
    }

    let mut best_plan: Option<ResidualPlan> = None;

    for p_order in 0u32..=3u32 {
        let num_parts = 1usize << p_order;
        if block_size % num_parts != 0 {
            continue;
        }
        let part_samples = block_size / num_parts;
        if predictor_order > part_samples {
            continue;
        }

        for &(coding_method, param_bits, max_k) in &[(0u8, 4u32, 14u32), (1u8, 5u32, 30u32)] {
            let mut total_bits = 2usize + 4usize; // coding_method (2b) + partition_order (4b)
            let mut parts = Vec::with_capacity(num_parts);
            let mut valid = true;
            let mut cursor = predictor_order;

            for p in 0..num_parts {
                let count = if p == 0 {
                    part_samples - predictor_order
                } else {
                    part_samples
                };
                let slice = &residuals[cursor..cursor + count];
                cursor += count;

                let Some((spec, cost)) = plan_single_rice_partition(slice, param_bits, max_k) else {
                    valid = false;
                    break;
                };
                total_bits = total_bits.saturating_add(cost);
                let ceiling = best_plan
                    .as_ref()
                    .map_or(max_budget_bits, |bp| bp.total_bits);
                if total_bits >= ceiling {
                    valid = false;
                    break;
                }
                parts.push(spec);
            }

            if valid {
                best_plan = Some(ResidualPlan {
                    coding_method,
                    partition_order: p_order,
                    partitions: parts,
                    total_bits,
                });
            }
        }
    }

    best_plan
}

fn write_residual_plan(
    writer: &mut FlacBitWriter,
    residuals: &[i64],
    block_size: usize,
    predictor_order: usize,
    plan: &ResidualPlan,
) {
    let (param_bits, escape_code): (u32, u64) = if plan.coding_method == 0 {
        (4, 15)
    } else {
        (5, 31)
    };
    writer.write_bits(plan.coding_method as u64, 2);
    writer.write_bits(plan.partition_order as u64, 4);

    let num_parts = 1usize << plan.partition_order;
    let part_samples = block_size / num_parts;
    let mut cursor = predictor_order;

    for (p, spec) in plan.partitions.iter().enumerate() {
        let count = if p == 0 {
            part_samples - predictor_order
        } else {
            part_samples
        };
        let slice = &residuals[cursor..cursor + count];
        cursor += count;

        match *spec {
            RicePartitionSpec::Escaped { esc_bps } => {
                writer.write_bits(escape_code, param_bits);
                writer.write_bits(esc_bps as u64, 5);
                if esc_bps > 0 {
                    for &r in slice {
                        writer.write_signed_bits(r, esc_bps);
                    }
                }
            }
            RicePartitionSpec::Rice { k } => {
                writer.write_bits(k as u64, param_bits);
                let mask = if k == 0 { 0 } else { (1u64 << k) - 1 };
                for &r in slice {
                    let folded = zigzag_encode(r).unwrap_or(0);
                    writer.write_unary(folded >> k);
                    if k > 0 {
                        writer.write_bits(folded & mask, k);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum ChosenSubframeKind {
    Constant(i64),
    Verbatim,
    Fixed {
        order: usize,
        residuals: Vec<i64>,
        plan: ResidualPlan,
    },
    Lpc {
        order: usize,
        qlp_precision: u32,
        qlp_shift: u32,
        coeffs: [i64; 8],
        residuals: Vec<i64>,
        plan: ResidualPlan,
    },
}

#[derive(Debug, Clone)]
struct PlannedSubframe {
    wasted_bits: u32,
    eff_bps: u16,
    eff_samples: Vec<i64>,
    kind: ChosenSubframeKind,
    total_bits: usize,
}

fn plan_subframe(samples: &[i64], subframe_bps: u16) -> PlannedSubframe {
    let n = samples.len();
    debug_assert!(n > 0);

    // 1. Constant subframe check (unbeatable when all samples match).
    let first = samples[0];
    if samples.iter().all(|&s| s == first) {
        return PlannedSubframe {
            wasted_bits: 0,
            eff_bps: subframe_bps,
            eff_samples: vec![first],
            kind: ChosenSubframeKind::Constant(first),
            total_bits: 8 + (subframe_bps as usize),
        };
    }

    // 2. Detect trailing wasted zero bits across the block (e.g. 16-bit padded in 24-bit WAV).
    let or_all = samples.iter().fold(0u64, |acc, &s| acc | (s as u64));
    let wasted_bits = if or_all == 0 {
        0u32
    } else {
        or_all
            .trailing_zeros()
            .min((subframe_bps as u32).saturating_sub(1))
    };
    let eff_bps = subframe_bps - (wasted_bits as u16);
    let eff_samples: Vec<i64> = if wasted_bits > 0 {
        samples.iter().map(|&s| s >> wasted_bits).collect()
    } else {
        samples.to_vec()
    };
    let header_bits = 8usize + (wasted_bits as usize);

    // 3. Verbatim baseline (always valid lossless fallback).
    let verbatim_bits = header_bits + n * (eff_bps as usize);
    let mut best_bits = verbatim_bits;
    let mut best_kind = ChosenSubframeKind::Verbatim;

    // 4. Evaluate FIXED predictors (orders 0..=4).
    let mut res_buf = vec![0i64; n];
    for order in 0..=4usize {
        if order > n {
            break;
        }
        let warm_bits = header_bits + order * (eff_bps as usize);
        if warm_bits >= best_bits {
            continue;
        }

        let mut overflow = false;
        match order {
            0 => {
                for i in 0..n {
                    let v = eff_samples[i];
                    if !residual_fits_rfc9639(v) {
                        overflow = true;
                        break;
                    }
                    res_buf[i] = v;
                }
            }
            1 => {
                for i in 1..n {
                    match eff_samples[i].checked_sub(eff_samples[i - 1]) {
                        Some(v) if residual_fits_rfc9639(v) => res_buf[i] = v,
                        _ => {
                            overflow = true;
                            break;
                        }
                    }
                }
            }
            2 => {
                for i in 2..n {
                    let pred = eff_samples[i - 1]
                        .checked_mul(2)
                        .and_then(|v| v.checked_sub(eff_samples[i - 2]));
                    match pred.and_then(|p| eff_samples[i].checked_sub(p)) {
                        Some(v) if residual_fits_rfc9639(v) => res_buf[i] = v,
                        _ => {
                            overflow = true;
                            break;
                        }
                    }
                }
            }
            3 => {
                for i in 3..n {
                    let pred = eff_samples[i - 1]
                        .checked_mul(3)
                        .and_then(|v| {
                            eff_samples[i - 2]
                                .checked_mul(3)
                                .and_then(|t| v.checked_sub(t))
                        })
                        .and_then(|v| v.checked_add(eff_samples[i - 3]));
                    match pred.and_then(|p| eff_samples[i].checked_sub(p)) {
                        Some(v) if residual_fits_rfc9639(v) => res_buf[i] = v,
                        _ => {
                            overflow = true;
                            break;
                        }
                    }
                }
            }
            4 => {
                for i in 4..n {
                    let pred = eff_samples[i - 1]
                        .checked_mul(4)
                        .and_then(|v| {
                            eff_samples[i - 2]
                                .checked_mul(6)
                                .and_then(|t| v.checked_sub(t))
                        })
                        .and_then(|v| {
                            eff_samples[i - 3]
                                .checked_mul(4)
                                .and_then(|t| v.checked_add(t))
                        })
                        .and_then(|v| v.checked_sub(eff_samples[i - 4]));
                    match pred.and_then(|p| eff_samples[i].checked_sub(p)) {
                        Some(v) if residual_fits_rfc9639(v) => res_buf[i] = v,
                        _ => {
                            overflow = true;
                            break;
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
        if overflow {
            continue;
        }

        let budget = best_bits - warm_bits;
        if let Some(plan) = plan_optimal_residuals(&res_buf, n, order, budget) {
            let total = warm_bits + plan.total_bits;
            if total < best_bits {
                best_bits = total;
                best_kind = ChosenSubframeKind::Fixed {
                    order,
                    residuals: res_buf.clone(),
                    plan,
                };
            }
        }
    }

    // 5. Evaluate LPC predictors (orders 1..=8) via Hann-windowed autocorrelation + Levinson-Durbin.
    let max_lpc_order = 8usize.min(n.saturating_sub(1));
    if n >= 16 && max_lpc_order >= 1 {
        let inv_n_minus_1 = std::f64::consts::TAU / ((n - 1) as f64);
        let windowed: Vec<f64> = eff_samples
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let w = 0.5 * (1.0 - ((i as f64) * inv_n_minus_1).cos());
                (s as f64) * w
            })
            .collect();

        let mut autocorr = [0.0_f64; 9];
        for lag in 0..=max_lpc_order {
            let mut sum = 0.0_f64;
            for i in lag..n {
                sum += windowed[i] * windowed[i - lag];
            }
            autocorr[lag] = sum;
        }

        if autocorr[0].is_finite() && autocorr[0] > 1e-12 {
            let mut a = [[0.0_f64; 9]; 9];
            let mut err = autocorr[0];
            let qlp_precision: u32 = 12;
            let qmax = (1i64 << (qlp_precision - 1)) - 1;
            let qmin = -(1i64 << (qlp_precision - 1));

            for m in 1..=max_lpc_order {
                let mut acc = autocorr[m];
                for j in 1..m {
                    acc -= a[m - 1][j] * autocorr[m - j];
                }
                if !err.is_finite() || err <= 1e-12 {
                    break;
                }
                let k = acc / err;
                if !k.is_finite() || k.abs() >= 0.9999 {
                    break;
                }
                a[m][m] = k;
                for j in 1..m {
                    a[m][j] = a[m - 1][j] - k * a[m - 1][m - j];
                }
                err *= 1.0 - k * k;

                // Quantize order-m LPC coefficients into 12-bit signed integers + non-negative shift.
                let mut max_abs = 0.0_f64;
                for j in 1..=m {
                    let v = a[m][j].abs();
                    if v > max_abs {
                        max_abs = v;
                    }
                }
                if !max_abs.is_finite() || max_abs <= 1e-12 {
                    continue;
                }

                let raw_shift =
                    ((qlp_precision as i32) - 1) - (max_abs.log2().floor() as i32) - 1;
                let qlp_shift = raw_shift.clamp(0, 15) as u32;
                let scale = (1u64 << qlp_shift) as f64;
                let mut coeffs = [0i64; 8];
                for j in 0..m {
                    let q = (a[m][j + 1] * scale)
                        .round()
                        .clamp(qmin as f64, qmax as f64) as i64;
                    coeffs[j] = q;
                }

                let lpc_overhead_bits = header_bits
                    + m * (eff_bps as usize)
                    + 4
                    + 5
                    + m * (qlp_precision as usize);
                if lpc_overhead_bits >= best_bits {
                    continue;
                }

                // Compute exact quantized LPC residuals, verify lossless reconstruction round-trip,
                // and enforce RFC 9639 §9.2.5 signed 32-bit residual bounds.
                let mut exact_ok = true;
                for i in m..n {
                    let mut sum: i64 = 0;
                    for (j, &c) in coeffs[..m].iter().enumerate() {
                        let Some(prod) = c.checked_mul(eff_samples[i - 1 - j]) else {
                            exact_ok = false;
                            break;
                        };
                        let Some(next_sum) = sum.checked_add(prod) else {
                            exact_ok = false;
                            break;
                        };
                        sum = next_sum;
                    }
                    if !exact_ok {
                        break;
                    }
                    let pred = sum >> qlp_shift;
                    let Some(residual) = eff_samples[i].checked_sub(pred) else {
                        exact_ok = false;
                        break;
                    };
                    if !residual_fits_rfc9639(residual)
                        || residual.checked_add(pred) != Some(eff_samples[i])
                        || zigzag_encode(residual).map_or(true, |f| f > FLAC_MAX_FOLDED_RESIDUAL)
                    {
                        exact_ok = false;
                        break;
                    }
                    res_buf[i] = residual;
                }
                if !exact_ok {
                    continue;
                }

                let budget = best_bits - lpc_overhead_bits;
                if let Some(plan) = plan_optimal_residuals(&res_buf, n, m, budget) {
                    let total = lpc_overhead_bits + plan.total_bits;
                    if total < best_bits {
                        best_bits = total;
                        best_kind = ChosenSubframeKind::Lpc {
                            order: m,
                            qlp_precision,
                            qlp_shift,
                            coeffs,
                            residuals: res_buf.clone(),
                            plan,
                        };
                    }
                }
            }
        }
    }

    PlannedSubframe {
        wasted_bits,
        eff_bps,
        eff_samples,
        kind: best_kind,
        total_bits: best_bits,
    }
}

fn write_planned_subframe(writer: &mut FlacBitWriter, sf: &PlannedSubframe, block_size: usize) {
    let sf_type: u64 = match &sf.kind {
        ChosenSubframeKind::Constant(_) => 0,
        ChosenSubframeKind::Verbatim => 1,
        ChosenSubframeKind::Fixed { order, .. } => 8 + (*order as u64),
        ChosenSubframeKind::Lpc { order, .. } => 31 + (*order as u64),
    };
    let has_wasted = u64::from(sf.wasted_bits > 0);

    // Subframe header: pad(0, 1b) | type(6b) | wasted_flag(1b)
    writer.write_bits(0, 1);
    writer.write_bits(sf_type, 6);
    writer.write_bits(has_wasted, 1);
    if sf.wasted_bits > 0 {
        writer.write_unary((sf.wasted_bits - 1) as u64);
    }

    let bps = sf.eff_bps as u32;
    match &sf.kind {
        ChosenSubframeKind::Constant(val) => {
            writer.write_signed_bits(*val, bps);
        }
        ChosenSubframeKind::Verbatim => {
            for &s in &sf.eff_samples[..block_size] {
                writer.write_signed_bits(s, bps);
            }
        }
        ChosenSubframeKind::Fixed {
            order,
            residuals,
            plan,
        } => {
            for &s in &sf.eff_samples[..*order] {
                writer.write_signed_bits(s, bps);
            }
            write_residual_plan(writer, residuals, block_size, *order, plan);
        }
        ChosenSubframeKind::Lpc {
            order,
            qlp_precision,
            qlp_shift,
            coeffs,
            residuals,
            plan,
        } => {
            for &s in &sf.eff_samples[..*order] {
                writer.write_signed_bits(s, bps);
            }
            writer.write_bits((*qlp_precision - 1) as u64, 4);
            writer.write_signed_bits(*qlp_shift as i64, 5);
            for &c in &coeffs[..*order] {
                writer.write_signed_bits(c, *qlp_precision);
            }
            write_residual_plan(writer, residuals, block_size, *order, plan);
        }
    }
}

fn encode_flac_frame(
    channel_samples: &[Vec<i64>],
    block_size: usize,
    frame_number: u64,
    sample_rate: u32,
    bits_per_sample: u16,
) -> Vec<u8> {
    let channels = channel_samples.len();

    let (ch_assign, planned_subframes): (u8, Vec<PlannedSubframe>) = if channels == 2 {
        let left = &channel_samples[0][..block_size];
        let right = &channel_samples[1][..block_size];

        let mut mid = Vec::with_capacity(block_size);
        let mut side = Vec::with_capacity(block_size);
        for i in 0..block_size {
            let l = left[i];
            let r = right[i];
            side.push(l - r);
            mid.push((l + r) >> 1);
        }

        let sf_left = plan_subframe(left, bits_per_sample);
        let sf_right = plan_subframe(right, bits_per_sample);
        let sf_mid = plan_subframe(&mid, bits_per_sample);
        let sf_side = plan_subframe(&side, bits_per_sample + 1);

        let cost_indep = sf_left.total_bits + sf_right.total_bits;
        let cost_ls = sf_left.total_bits + sf_side.total_bits;
        let cost_sr = sf_side.total_bits + sf_right.total_bits;
        let cost_ms = sf_mid.total_bits + sf_side.total_bits;

        let min_cost = cost_indep.min(cost_ls).min(cost_sr).min(cost_ms);
        if min_cost == cost_ms {
            (10, vec![sf_mid, sf_side])
        } else if min_cost == cost_ls {
            (8, vec![sf_left, sf_side])
        } else if min_cost == cost_sr {
            (9, vec![sf_side, sf_right])
        } else {
            (1, vec![sf_left, sf_right])
        }
    } else {
        let plans = channel_samples
            .iter()
            .map(|ch| plan_subframe(&ch[..block_size], bits_per_sample))
            .collect();
        ((channels - 1) as u8, plans)
    };

    // Build RFC 9639 frame header.
    let (bs_code, extra_bs): (u8, Option<(usize, u16)>) = match block_size {
        192 => (1, None),
        576 => (2, None),
        1152 => (3, None),
        2304 => (4, None),
        4608 => (5, None),
        256 => (8, None),
        512 => (9, None),
        1024 => (10, None),
        2048 => (11, None),
        4096 => (12, None),
        8192 => (13, None),
        16384 => (14, None),
        32768 => (15, None),
        1..=256 => (6, Some((1, (block_size - 1) as u16))),
        _ => (7, Some((2, (block_size - 1) as u16))),
    };

    let (sr_code, extra_sr): (u8, Option<(usize, u16)>) = match sample_rate {
        88_200 => (1, None),
        176_400 => (2, None),
        192_000 => (3, None),
        8_000 => (4, None),
        16_000 => (5, None),
        22_050 => (6, None),
        24_000 => (7, None),
        32_000 => (8, None),
        44_100 => (9, None),
        48_000 => (10, None),
        96_000 => (11, None),
        sr if sr % 1000 == 0 && (sr / 1000) <= 255 => (12, Some((1, (sr / 1000) as u16))),
        sr if sr <= 65_535 => (13, Some((2, sr as u16))),
        sr if sr % 10 == 0 && (sr / 10) <= 65_535 => (14, Some((2, (sr / 10) as u16))),
        _ => (0, None),
    };

    let ss_code: u8 = match bits_per_sample {
        8 => 1,
        12 => 2,
        16 => 4,
        20 => 5,
        24 => 6,
        32 => 7,
        _ => 0,
    };

    let mut hdr = Vec::with_capacity(16);
    hdr.push(0xFF);
    hdr.push(0xF8); // fixed blocksize sync code
    hdr.push((bs_code << 4) | sr_code);
    hdr.push((ch_assign << 4) | (ss_code << 1));
    encode_flac_utf8_number(frame_number, &mut hdr);
    if let Some((len, val)) = extra_bs {
        if len == 1 {
            hdr.push(val as u8);
        } else {
            hdr.extend_from_slice(&val.to_be_bytes());
        }
    }
    if let Some((len, val)) = extra_sr {
        if len == 1 {
            hdr.push(val as u8);
        } else {
            hdr.extend_from_slice(&val.to_be_bytes());
        }
    }
    let crc8 = compute_flac_crc8(&hdr);
    hdr.push(crc8);

    let est_bytes = hdr.len()
        + planned_subframes
            .iter()
            .map(|sf| sf.total_bits / 8 + 4)
            .sum::<usize>()
        + 4;
    let mut bw = FlacBitWriter::with_capacity(est_bytes);
    bw.write_bytes_aligned(&hdr);
    for sf in &planned_subframes {
        write_planned_subframe(&mut bw, sf, block_size);
    }
    bw.finish_frame_with_crc16()
}

fn build_flac_streaminfo_body(
    min_block_size: u16,
    max_block_size: u16,
    min_frame_size: u32,
    max_frame_size: u32,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    total_samples: u64,
    md5: [u8; 16],
) -> [u8; 34] {
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&min_block_size.to_be_bytes());
    si[2..4].copy_from_slice(&max_block_size.to_be_bytes());
    let min_fs = min_frame_size.min(0xFF_FFFF);
    let max_fs = max_frame_size.min(0xFF_FFFF);
    si[4] = ((min_fs >> 16) & 0xFF) as u8;
    si[5] = ((min_fs >> 8) & 0xFF) as u8;
    si[6] = (min_fs & 0xFF) as u8;
    si[7] = ((max_fs >> 16) & 0xFF) as u8;
    si[8] = ((max_fs >> 8) & 0xFF) as u8;
    si[9] = (max_fs & 0xFF) as u8;

    let packed: u64 = (((sample_rate as u64) & 0xF_FFFF) << 44)
        | ((((channels.saturating_sub(1)) as u64) & 0x7) << 41)
        | ((((bits_per_sample.saturating_sub(1)) as u64) & 0x1F) << 36)
        | (total_samples & 0xF_FFFF_FFFF);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    si[18..34].copy_from_slice(&md5);
    si
}

fn build_flac_vorbis_comment_body(
    title: &str,
    artist: &str,
    album: &str,
    album_artist: &str,
    track_no: u32,
    disc_no: u32,
) -> Vec<u8> {
    let vendor = b"HiResDesk Lossless";
    let mut comments: Vec<String> = Vec::with_capacity(6);
    if !title.trim().is_empty() {
        comments.push(format!("TITLE={}", title.trim()));
    }
    if !artist.trim().is_empty() {
        comments.push(format!("ARTIST={}", artist.trim()));
    }
    if !album.trim().is_empty() {
        comments.push(format!("ALBUM={}", album.trim()));
    }
    if !album_artist.trim().is_empty() {
        comments.push(format!("ALBUMARTIST={}", album_artist.trim()));
    }
    if track_no > 0 {
        comments.push(format!("TRACKNUMBER={track_no}"));
    }
    if disc_no > 0 {
        comments.push(format!("DISCNUMBER={disc_no}"));
    }

    let mut body = Vec::with_capacity(64 + comments.len() * 32);
    body.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    body.extend_from_slice(vendor);
    body.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        let bytes = c.as_bytes();
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(bytes);
    }
    body
}

fn build_flac_picture_body(cover: &EmbeddedCoverAsset) -> Option<Vec<u8>> {
    if cover.bytes.is_empty() || cover.bytes.len() > MAX_EMBEDDED_COVER_BYTES {
        return None;
    }
    let mime = cover.mime.as_bytes();
    let total_len = 32usize
        .saturating_add(mime.len())
        .saturating_add(cover.bytes.len());
    if total_len > 0xFF_FFFF {
        return None;
    }

    let mut body = Vec::with_capacity(total_len);
    body.extend_from_slice(&3u32.to_be_bytes()); // Picture type: Cover (front)
    body.extend_from_slice(&(mime.len() as u32).to_be_bytes());
    body.extend_from_slice(mime);
    body.extend_from_slice(&0u32.to_be_bytes()); // Empty description
    body.extend_from_slice(&cover.width.to_be_bytes());
    body.extend_from_slice(&cover.height.to_be_bytes());
    body.extend_from_slice(&24u32.to_be_bytes()); // Color depth
    body.extend_from_slice(&0u32.to_be_bytes()); // Non-indexed
    body.extend_from_slice(&(cover.bytes.len() as u32).to_be_bytes());
    body.extend_from_slice(&cover.bytes);
    Some(body)
}

fn write_flac_metadata_block<W: Write>(
    writer: &mut W,
    block_type: u8,
    is_last: bool,
    body: &[u8],
) -> AppResult<()> {
    if body.len() > 0xFF_FFFF {
        return Err(AppError::InvalidInput(
            "FLAC 元数据块超过 24-bit 长度上限".to_string(),
        ));
    }
    let len = body.len() as u32;
    let first = (if is_last { 0x80 } else { 0x00 }) | (block_type & 0x7F);
    let hdr = [
        first,
        ((len >> 16) & 0xFF) as u8,
        ((len >> 8) & 0xFF) as u8,
        (len & 0xFF) as u8,
    ];
    writer.write_all(&hdr)?;
    writer.write_all(body)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn repackage_wav_to_flac<F>(
    source_path: &Path,
    track: &LocalTrack,
    album: &LocalAlbum,
    cover: Option<&EmbeddedCoverAsset>,
    replace_source: bool,
    control: &RepackageControl,
    on_stage: &mut F,
) -> AppResult<SingleTrackRepackageStatus>
where
    F: FnMut(&str, f64),
{
    let spec = probe_lossless_pcm_spec(source_path)?;
    if spec.is_float {
        return Err(AppError::InvalidInput(FLOAT_WAV_REJECT_MSG.to_string()));
    }
    if !matches!(spec.bits_per_sample, 16 | 24 | 32) {
        return Err(AppError::InvalidInput(format!(
            "WAV 转 FLAC 仅支持 16/24/32-bit 整数 PCM（当前为 {}-bit）",
            spec.bits_per_sample
        )));
    }
    if !(1..=8).contains(&spec.channels) || !(1..=655_350).contains(&spec.sample_rate) {
        return Err(AppError::InvalidInput(format!(
            "WAV 参数超出 FLAC 规范范围（{} ch / {} Hz）",
            spec.channels, spec.sample_rate
        )));
    }
    if spec.total_frames == 0 {
        return Err(AppError::InvalidInput(
            "源 WAV 文件不包含任何音频帧".to_string(),
        ));
    }

    let bytes_before = fs::metadata(source_path)?.len();
    let final_path = resolve_non_clobber_target_path(source_path, "flac")?;
    let part_path = make_part_path(&final_path);

    let title = if !track.title.trim().is_empty() {
        track.title.trim().to_string()
    } else {
        source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track")
            .to_string()
    };
    let artist = if !track.artist.trim().is_empty() {
        track.artist.trim().to_string()
    } else {
        album.artist.trim().to_string()
    };

    let vc_body = build_flac_vorbis_comment_body(
        &title,
        &artist,
        &album.title,
        &album.artist,
        track.track_no,
        track.disc_no,
    );
    let pic_body = cover.and_then(build_flac_picture_body);

    let encode_res: AppResult<Option<([u8; 16], u64)>> = (|| {
        let out_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| {
                AppError::Io(format!(
                    "无法创建临时 FLAC 文件 '{}': {e}",
                    part_path.display()
                ))
            })?;
        let mut writer = BufWriter::with_capacity(256 * 1024, out_file);

        // 1. Magic + placeholder STREAMINFO + VORBIS_COMMENT + optional PICTURE (`is_last` strictly on final block).
        writer.write_all(b"fLaC")?;
        let placeholder_si = [0u8; 34];
        write_flac_metadata_block(&mut writer, 0, false, &placeholder_si)?;
        write_flac_metadata_block(&mut writer, 4, pic_body.is_none(), &vc_body)?;
        if let Some(ref pb) = pic_body {
            write_flac_metadata_block(&mut writer, 6, true, pb)?;
        }

        // 2. Stream PCM frames via `cue_splitter::stream_lossless_pcm_le_range` and encode 4096-sample blocks.
        let ch = spec.channels as usize;
        let bps_bytes = (spec.bits_per_sample / 8) as usize;
        let frame_bytes = ch * bps_bytes;
        let mut channel_bufs: Vec<Vec<i64>> = (0..ch)
            .map(|_| Vec::with_capacity(FLAC_BLOCK_SIZE))
            .collect();
        let mut source_md5 = Md5::new();
        let mut total_frames_encoded: u64 = 0;
        let mut frame_number: u64 = 0;
        let mut min_frame_size: u32 = u32::MAX;
        let mut max_frame_size: u32 = 0;
        let mut cancelled = false;

        stream_lossless_pcm_le_range(source_path, 0, None, |chunk| {
            if control.is_cancelled() {
                cancelled = true;
                return Ok(false);
            }
            source_md5.update(chunk);

            for frame_slice in chunk.chunks_exact(frame_bytes) {
                for (c, ch_buf) in channel_bufs.iter_mut().enumerate() {
                    let s_off = c * bps_bytes;
                    let sample = match bps_bytes {
                        2 => i16::from_le_bytes([frame_slice[s_off], frame_slice[s_off + 1]]) as i64,
                        3 => {
                            let raw = (frame_slice[s_off] as u32)
                                | ((frame_slice[s_off + 1] as u32) << 8)
                                | ((frame_slice[s_off + 2] as u32) << 16);
                            (((raw << 8) as i32) >> 8) as i64
                        }
                        4 => i32::from_le_bytes([
                            frame_slice[s_off],
                            frame_slice[s_off + 1],
                            frame_slice[s_off + 2],
                            frame_slice[s_off + 3],
                        ]) as i64,
                        _ => 0,
                    };
                    ch_buf.push(sample);
                }

                if channel_bufs[0].len() == FLAC_BLOCK_SIZE {
                    let encoded = encode_flac_frame(
                        &channel_bufs,
                        FLAC_BLOCK_SIZE,
                        frame_number,
                        spec.sample_rate,
                        spec.bits_per_sample,
                    );
                    let flen = encoded.len() as u32;
                    min_frame_size = min_frame_size.min(flen);
                    max_frame_size = max_frame_size.max(flen);
                    writer.write_all(&encoded)?;
                    frame_number += 1;
                    total_frames_encoded += FLAC_BLOCK_SIZE as u64;
                    for ch_buf in &mut channel_bufs {
                        ch_buf.clear();
                    }

                    if frame_number % 32 == 0 && spec.total_frames > 0 {
                        let frac =
                            (total_frames_encoded as f64 / spec.total_frames as f64).clamp(0.0, 1.0);
                        on_stage("converting", frac * 0.7);
                    }
                    if control.is_cancelled() {
                        cancelled = true;
                        return Ok(false);
                    }
                }
            }

            Ok(true)
        })?;

        if cancelled || control.is_cancelled() {
            return Ok(None);
        }

        // Flush final partial block if any samples remain.
        let rem = channel_bufs[0].len();
        if rem > 0 {
            let encoded = encode_flac_frame(
                &channel_bufs,
                rem,
                frame_number,
                spec.sample_rate,
                spec.bits_per_sample,
            );
            let flen = encoded.len() as u32;
            min_frame_size = min_frame_size.min(flen);
            max_frame_size = max_frame_size.max(flen);
            writer.write_all(&encoded)?;
            frame_number += 1;
            total_frames_encoded += rem as u64;
        }

        if total_frames_encoded == 0 {
            return Err(AppError::Parse("未能从源 WAV 解码出有效音频帧".to_string()));
        }

        let source_md5_bytes: [u8; 16] = source_md5.finalize().into();
        let (min_bs, max_bs) = if frame_number == 1 {
            let single = (total_frames_encoded.min(FLAC_BLOCK_SIZE as u64) as u16).max(16);
            (single, single)
        } else {
            (FLAC_BLOCK_SIZE as u16, FLAC_BLOCK_SIZE as u16)
        };
        if min_frame_size == u32::MAX {
            min_frame_size = 0;
        }

        let final_si = build_flac_streaminfo_body(
            min_bs,
            max_bs,
            min_frame_size,
            max_frame_size,
            spec.sample_rate,
            spec.channels,
            spec.bits_per_sample,
            total_frames_encoded,
            source_md5_bytes,
        );

        writer.flush()?;
        let mut raw_file = writer
            .into_inner()
            .map_err(|e| AppError::Io(format!("刷新 FLAC 缓冲失败: {}", e.error())))?;
        // Patch STREAMINFO body at bytes 8..42 (`"fLaC"` = 4B, STREAMINFO header = 4B).
        raw_file.seek(SeekFrom::Start(8))?;
        raw_file.write_all(&final_si)?;
        raw_file.flush()?;
        let _ = raw_file.sync_data();

        Ok(Some((source_md5_bytes, total_frames_encoded)))
    })();

    let (source_md5_bytes, total_frames) = match encode_res {
        Ok(Some(v)) => v,
        Ok(None) => {
            let _ = fs::remove_file(&part_path);
            return Ok(SingleTrackRepackageStatus::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    // Mandatory post-write full-stream decode readback MD5 verification.
    on_stage("verifying", 0.8);
    let mut verify_md5 = Md5::new();
    let mut verify_cancelled = false;
    let readback = stream_lossless_pcm_le_range(&part_path, 0, None, |chunk| {
        if control.is_cancelled() {
            verify_cancelled = true;
            return Ok(false);
        }
        verify_md5.update(chunk);
        Ok(true)
    });

    let (rb_spec, decoded_frames) = match readback {
        Ok(v) if !verify_cancelled => v,
        Ok(_) => {
            let _ = fs::remove_file(&part_path);
            return Ok(SingleTrackRepackageStatus::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(AppError::Internal(format!(
                "FLAC 回读解码校验失败，已清理临时文件: {err}"
            )));
        }
    };

    let verified_md5_bytes: [u8; 16] = verify_md5.finalize().into();
    let source_hash = hex::encode(source_md5_bytes);
    let verified_output_hash = hex::encode(verified_md5_bytes);

    if verified_md5_bytes != source_md5_bytes
        || decoded_frames != total_frames
        || rb_spec.streaminfo_md5 != Some(source_md5_bytes)
    {
        let _ = fs::remove_file(&part_path);
        return Err(AppError::Internal(format!(
            "FLAC 回读逐位校验失败（MD5 {verified_output_hash} != {source_hash}，帧数 {decoded_frames} != {total_frames}），已自动清理临时文件"
        )));
    }

    atomic_rename_part_to_final(&part_path, &final_path)?;
    let bytes_after = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);

    let mut source_replaced = false;
    if replace_source && final_path.is_file() && !paths_refer_to_same_file(source_path, &final_path)
    {
        if let Err(err) = fs::remove_file(source_path) {
            warn!(
                "Failed to remove source WAV '{}' after verified FLAC repackage: {}",
                source_path.display(),
                err
            );
        } else {
            source_replaced = true;
        }
    }

    on_stage("done", 1.0);
    Ok(SingleTrackRepackageStatus::Converted(
        RepackageTrackOutcome {
            track_id: track.id.clone(),
            title,
            source_path: source_path.to_string_lossy().into_owned(),
            output_path: final_path.to_string_lossy().into_owned(),
            hash_algorithm: "PCM-MD5".to_string(),
            source_hash,
            verified_output_hash,
            bytes_before,
            bytes_after,
            source_replaced,
        },
    ))
}

// ============================================================================
// Engine C: `FLAC -> WAV` (RIFF / 80-byte RF64 + MD5 Readback + Best-Effort Tags)
// ============================================================================

fn build_pcm_wav_header(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    data_bytes: u64,
    sample_frames: u64,
    use_rf64: bool,
) -> Vec<u8> {
    let bytes_per_sample = (bits_per_sample / 8).max(1);
    let block_align = channels.saturating_mul(bytes_per_sample);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);
    let use_extensible = channels > 2;
    let fmt_body_len: u32 = if use_extensible { 40 } else { 16 };
    let fmt_chunk_total = 8u64 + fmt_body_len as u64;
    let pad_byte = data_bytes & 1;

    let write_fmt = |out: &mut Vec<u8>| {
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&fmt_body_len.to_le_bytes());
        let format_tag: u16 = if use_extensible { 0xFFFE } else { 1 };
        out.extend_from_slice(&format_tag.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        if use_extensible {
            let channel_mask: u32 = match channels {
                1 => 0x0004,
                2 => 0x0003,
                3 => 0x0007,
                4 => 0x0033,
                5 => 0x0037,
                6 => 0x003F,
                7 => 0x013F,
                8 => 0x063F,
                _ => 0,
            };
            out.extend_from_slice(&22u16.to_le_bytes());
            out.extend_from_slice(&bits_per_sample.to_le_bytes());
            out.extend_from_slice(&channel_mask.to_le_bytes());
            out.extend_from_slice(&WAV_SUBTYPE_PCM);
        }
    };

    if use_rf64 {
        let ds64_chunk_total = 8u64 + 28u64;
        let riff_size_64 = 4u64
            .saturating_add(ds64_chunk_total)
            .saturating_add(fmt_chunk_total)
            .saturating_add(8)
            .saturating_add(data_bytes)
            .saturating_add(pad_byte);

        let mut hdr = Vec::with_capacity(12 + 36 + fmt_chunk_total as usize + 8);
        hdr.extend_from_slice(b"RF64");
        hdr.extend_from_slice(&u32::MAX.to_le_bytes());
        hdr.extend_from_slice(b"WAVE");
        hdr.extend_from_slice(b"ds64");
        hdr.extend_from_slice(&28u32.to_le_bytes());
        hdr.extend_from_slice(&riff_size_64.to_le_bytes());
        hdr.extend_from_slice(&data_bytes.to_le_bytes());
        hdr.extend_from_slice(&sample_frames.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        write_fmt(&mut hdr);
        hdr.extend_from_slice(b"data");
        hdr.extend_from_slice(&u32::MAX.to_le_bytes());
        hdr
    } else {
        let riff_size_32 = (4u64
            .saturating_add(fmt_chunk_total)
            .saturating_add(8)
            .saturating_add(data_bytes)
            .saturating_add(pad_byte))
        .min(u32::MAX as u64) as u32;
        let data_size_32 = data_bytes.min(u32::MAX as u64) as u32;

        let mut hdr = Vec::with_capacity(12 + fmt_chunk_total as usize + 8);
        hdr.extend_from_slice(b"RIFF");
        hdr.extend_from_slice(&riff_size_32.to_le_bytes());
        hdr.extend_from_slice(b"WAVE");
        write_fmt(&mut hdr);
        hdr.extend_from_slice(b"data");
        hdr.extend_from_slice(&data_size_32.to_le_bytes());
        hdr
    }
}

fn best_effort_write_wav_tags(
    path: &Path,
    title: &str,
    artist: &str,
    album: &str,
    track_no: u32,
    disc_no: u32,
) {
    let res: AppResult<()> = (|| {
        let mut tagged = Probe::open(path)
            .map_err(|e| AppError::Io(e.to_string()))?
            .guess_file_type()
            .map_err(|e| AppError::Parse(e.to_string()))?
            .read()
            .map_err(|e| AppError::Parse(e.to_string()))?;

        if tagged.primary_tag().is_none() {
            let primary_type = tagged.primary_tag_type();
            tagged.insert_tag(Tag::new(primary_type));
        }

        if let Some(tag) = tagged.primary_tag_mut() {
            if !title.trim().is_empty() {
                tag.set_title(title.trim().to_string());
            }
            if !artist.trim().is_empty() {
                tag.set_artist(artist.trim().to_string());
            }
            if !album.trim().is_empty() {
                tag.set_album(album.trim().to_string());
            }
            if track_no > 0 {
                tag.set_track(track_no);
            }
            if disc_no > 0 {
                tag.set_disk(disc_no);
            }
        }

        tagged
            .save_to_path(path, WriteOptions::default())
            .map_err(|e| AppError::Io(e.to_string()))?;
        Ok(())
    })();

    if let Err(err) = res {
        warn!(
            "Best-effort lofty WAV tag write skipped for '{}': {}",
            path.display(),
            err
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn repackage_flac_to_wav<F>(
    source_path: &Path,
    track: &LocalTrack,
    album: &LocalAlbum,
    replace_source: bool,
    control: &RepackageControl,
    on_stage: &mut F,
) -> AppResult<SingleTrackRepackageStatus>
where
    F: FnMut(&str, f64),
{
    let spec = probe_lossless_pcm_spec(source_path)?;
    if !matches!(spec.bits_per_sample, 16 | 24 | 32) {
        return Err(AppError::InvalidInput(format!(
            "FLAC 转 WAV 仅支持 16/24/32-bit 整数 PCM（当前为 {}-bit）",
            spec.bits_per_sample
        )));
    }
    if !(1..=8).contains(&spec.channels) || spec.sample_rate == 0 {
        return Err(AppError::InvalidInput(format!(
            "FLAC 声道数或采样率无效（{} ch / {} Hz）",
            spec.channels, spec.sample_rate
        )));
    }

    let bytes_before = fs::metadata(source_path)?.len();
    let final_path = resolve_non_clobber_target_path(source_path, "wav")?;
    let part_path = make_part_path(&final_path);

    let bps_bytes = (spec.bits_per_sample / 8) as u64;
    let frame_bytes = (spec.channels as u64).saturating_mul(bps_bytes);
    let est_data_bytes = spec.total_frames.saturating_mul(frame_bytes);
    let use_rf64 = est_data_bytes > (u32::MAX as u64 - 128);

    let title = if !track.title.trim().is_empty() {
        track.title.trim().to_string()
    } else {
        source_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track")
            .to_string()
    };
    let artist = if !track.artist.trim().is_empty() {
        track.artist.trim().to_string()
    } else {
        album.artist.trim().to_string()
    };

    let decode_res: AppResult<Option<([u8; 16], u64)>> = (|| {
        let out_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| {
                AppError::Io(format!(
                    "无法创建临时 WAV 文件 '{}': {e}",
                    part_path.display()
                ))
            })?;
        let mut writer = BufWriter::with_capacity(256 * 1024, out_file);
        let placeholder = build_pcm_wav_header(
            spec.sample_rate,
            spec.channels,
            spec.bits_per_sample,
            0,
            0,
            use_rf64,
        );
        writer.write_all(&placeholder)?;

        let mut source_md5 = Md5::new();
        let mut data_bytes_written: u64 = 0;
        let mut chunks_seen: u64 = 0;
        let mut cancelled = false;

        let (_, decoded_frames) = stream_lossless_pcm_le_range(source_path, 0, None, |chunk| {
            if control.is_cancelled() {
                cancelled = true;
                return Ok(false);
            }
            source_md5.update(chunk);
            writer.write_all(chunk)?;
            data_bytes_written = data_bytes_written.saturating_add(chunk.len() as u64);
            chunks_seen += 1;
            if chunks_seen % 64 == 0 && est_data_bytes > 0 {
                let frac = (data_bytes_written as f64 / est_data_bytes as f64).clamp(0.0, 1.0);
                on_stage("converting", frac * 0.7);
            }
            Ok(true)
        })?;

        if cancelled || control.is_cancelled() {
            return Ok(None);
        }

        if !use_rf64 && data_bytes_written > (u32::MAX as u64 - 128) {
            return Err(AppError::Io(
                "解码后 WAV 数据超过 4 GiB RIFF 上限且源 FLAC 未声明总帧数".to_string(),
            ));
        }

        let source_md5_bytes: [u8; 16] = source_md5.finalize().into();
        if let Some(expected_md5) = spec.streaminfo_md5 {
            if source_md5_bytes != expected_md5 {
                return Err(AppError::Parse(format!(
                    "源 FLAC 解码 PCM MD5 与 STREAMINFO 声明不一致（{} != {}）",
                    hex::encode(source_md5_bytes),
                    hex::encode(expected_md5)
                )));
            }
        }

        if (data_bytes_written & 1) != 0 {
            writer.write_all(&[0u8])?;
        }
        writer.flush()?;

        let mut raw_file = writer
            .into_inner()
            .map_err(|e| AppError::Io(format!("刷新 WAV 缓冲失败: {}", e.error())))?;
        let final_hdr = build_pcm_wav_header(
            spec.sample_rate,
            spec.channels,
            spec.bits_per_sample,
            data_bytes_written,
            decoded_frames,
            use_rf64,
        );
        raw_file.seek(SeekFrom::Start(0))?;
        raw_file.write_all(&final_hdr)?;
        raw_file.flush()?;
        let _ = raw_file.sync_data();

        Ok(Some((source_md5_bytes, decoded_frames)))
    })();

    let (source_md5_bytes, decoded_frames) = match decode_res {
        Ok(Some(v)) => v,
        Ok(None) => {
            let _ = fs::remove_file(&part_path);
            return Ok(SingleTrackRepackageStatus::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(err);
        }
    };

    // Mandatory post-write readback MD5 verification BEFORE atomic rename.
    on_stage("verifying", 0.8);
    let mut verify_md5 = Md5::new();
    let mut verify_cancelled = false;
    let readback = stream_lossless_pcm_le_range(&part_path, 0, None, |chunk| {
        if control.is_cancelled() {
            verify_cancelled = true;
            return Ok(false);
        }
        verify_md5.update(chunk);
        Ok(true)
    });

    let (_, readback_frames) = match readback {
        Ok(v) if !verify_cancelled => v,
        Ok(_) => {
            let _ = fs::remove_file(&part_path);
            return Ok(SingleTrackRepackageStatus::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(AppError::Internal(format!(
                "WAV 回读校验失败，已清理临时文件: {err}"
            )));
        }
    };

    let verified_md5_bytes: [u8; 16] = verify_md5.finalize().into();
    let source_hash = hex::encode(source_md5_bytes);
    let verified_output_hash = hex::encode(verified_md5_bytes);

    if verified_md5_bytes != source_md5_bytes || readback_frames != decoded_frames {
        let _ = fs::remove_file(&part_path);
        return Err(AppError::Internal(format!(
            "WAV 回读逐位校验失败（MD5 {verified_output_hash} != {source_hash}，帧数 {readback_frames} != {decoded_frames}），已自动清理临时文件"
        )));
    }

    atomic_rename_part_to_final(&part_path, &final_path)?;

    if !use_rf64 {
        best_effort_write_wav_tags(
            &final_path,
            &title,
            &artist,
            &album.title,
            track.track_no,
            track.disc_no,
        );
    }

    let bytes_after = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    let mut source_replaced = false;
    if replace_source && final_path.is_file() && !paths_refer_to_same_file(source_path, &final_path)
    {
        if let Err(err) = fs::remove_file(source_path) {
            warn!(
                "Failed to remove source FLAC '{}' after verified WAV repackage: {}",
                source_path.display(),
                err
            );
        } else {
            source_replaced = true;
        }
    }

    on_stage("done", 1.0);
    Ok(SingleTrackRepackageStatus::Converted(
        RepackageTrackOutcome {
            track_id: track.id.clone(),
            title,
            source_path: source_path.to_string_lossy().into_owned(),
            output_path: final_path.to_string_lossy().into_owned(),
            hash_algorithm: "PCM-MD5".to_string(),
            source_hash,
            verified_output_hash,
            bytes_before,
            bytes_after,
            source_replaced,
        },
    ))
}

// ============================================================================
// Public Album Repackage Executor
// ============================================================================

fn rescan_album_folder_after_repackage(db: &Database, folder_path: &str, converted_count: u32) {
    if converted_count == 0 || folder_path.trim().is_empty() {
        return;
    }
    let folder = Path::new(folder_path);
    if folder.is_dir() {
        let scanner = LibraryService::new(db.clone());
        if let Err(err) = scanner.scan_album_folder(folder) {
            warn!(
                "Post-repackage incremental scan skipped for '{}': {}",
                folder.display(),
                err
            );
        }
    }
}

/// Execute bit-exact lossless container repackaging (`dffToDsf`, `wavToFlac`, `flacToWav`)
/// for an album's eligible standalone tracks, performing mandatory post-write readback hash
/// verification before every atomic `.part` -> final rename and refreshing the SQLite library.
pub fn execute_album_repackage<F>(
    db: &Database,
    request: RepackageExecuteRequest,
    control: &RepackageControl,
    mut on_progress: F,
) -> AppResult<RepackageExecuteResult>
where
    F: FnMut(RepackageProgressEvent),
{
    let mode = request.mode.trim();
    let expected_ext = match mode {
        "dffToDsf" => "dff",
        "wavToFlac" => "wav",
        "flacToWav" => "flac",
        other => {
            return Err(AppError::InvalidInput(format!(
                "不支持的重封装模式 '{other}'（可选: dffToDsf / wavToFlac / flacToWav）"
            )));
        }
    };

    let album_id = request.album_id.trim();
    if album_id.is_empty() {
        return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
    }

    let album = db
        .get_local_album(album_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {album_id}")))?;
    let mut all_tracks = db.get_album_tracks(&album.id)?;
    all_tracks.sort_by(|a, b| {
        (a.disc_no, a.track_no)
            .cmp(&(b.disc_no, b.track_no))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    let total_album_tracks = all_tracks.len() as u32;

    let filter_ids: Option<HashSet<String>> = request
        .track_ids
        .as_ref()
        .filter(|list| !list.is_empty())
        .map(|list| list.iter().cloned().collect());

    let mut targets: Vec<LocalTrack> = Vec::new();
    let mut skipped_count: u32 = 0;

    for track in all_tracks {
        if let Some(ref wanted) = filter_ids {
            if !wanted.contains(&track.id) {
                continue;
            }
        }
        if track.cue_path.is_some() {
            skipped_count = skipped_count.saturating_add(1);
            continue;
        }
        let path = Path::new(&track.file_path);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !path.is_file() || ext != expected_ext {
            skipped_count = skipped_count.saturating_add(1);
            continue;
        }
        targets.push(track);
    }

    if targets.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "专辑 '{}' 中没有符合 {mode} 模式的可转换独立文件",
            album.title
        )));
    }

    let tracks_total = targets.len() as u32;
    if control.is_cancelled() {
        on_progress(RepackageProgressEvent {
            running: false,
            album_id: album.id.clone(),
            mode: mode.to_string(),
            current_track: String::new(),
            stage: "cancelled".to_string(),
            tracks_done: 0,
            tracks_total,
            progress: 0.0,
            cancelled: true,
            message: "重封装已取消".to_string(),
        });
        return Ok(RepackageExecuteResult {
            album_id: album.id,
            mode: mode.to_string(),
            converted_count: 0,
            skipped_count,
            cancelled: true,
            bytes_before: 0,
            bytes_after: 0,
            outcomes: Vec::new(),
        });
    }

    let cover = if mode == "dffToDsf" || mode == "wavToFlac" {
        load_album_cover_asset(&album)
    } else {
        None
    };

    on_progress(RepackageProgressEvent {
        running: true,
        album_id: album.id.clone(),
        mode: mode.to_string(),
        current_track: String::new(),
        stage: "preparing".to_string(),
        tracks_done: 0,
        tracks_total,
        progress: 0.0,
        cancelled: false,
        message: format!("准备无损重封装（共 {tracks_total} 轨）"),
    });

    let mut outcomes: Vec<RepackageTrackOutcome> = Vec::with_capacity(targets.len());
    let mut converted_count: u32 = 0;
    let mut total_bytes_before: u64 = 0;
    let mut total_bytes_after: u64 = 0;
    let mut cancelled = false;

    for (idx, track) in targets.iter().enumerate() {
        if control.is_cancelled() {
            cancelled = true;
            break;
        }

        let track_idx = idx as u32;
        let source_path = Path::new(&track.file_path);
        let track_label = format!("{:02} - {}", track.track_no, track.title);

        let mut emit_stage = |stage: &str, intra_frac: f64| {
            let overall =
                (((track_idx as f64) + intra_frac.clamp(0.0, 1.0)) / (tracks_total as f64))
                    .clamp(0.0, 1.0);
            let msg = match stage {
                "verifying" => format!(
                    "正在回读逐位校验 ({}/{})：{}",
                    track_idx + 1,
                    tracks_total,
                    track.title
                ),
                "done" => format!(
                    "校验通过并已落盘 ({}/{})：{}",
                    track_idx + 1,
                    tracks_total,
                    track.title
                ),
                _ => format!(
                    "正在无损重封装 ({}/{})：{}",
                    track_idx + 1,
                    tracks_total,
                    track.title
                ),
            };
            on_progress(RepackageProgressEvent {
                running: true,
                album_id: album.id.clone(),
                mode: mode.to_string(),
                current_track: track_label.clone(),
                stage: stage.to_string(),
                tracks_done: converted_count,
                tracks_total,
                progress: overall,
                cancelled: false,
                message: msg,
            });
        };

        emit_stage("converting", 0.0);

        let step_res = match mode {
            "dffToDsf" => repackage_dff_to_dsf(
                source_path,
                track,
                &album,
                total_album_tracks,
                cover.as_ref(),
                request.replace_source,
                control,
                &mut emit_stage,
            ),
            "wavToFlac" => repackage_wav_to_flac(
                source_path,
                track,
                &album,
                cover.as_ref(),
                request.replace_source,
                control,
                &mut emit_stage,
            ),
            "flacToWav" => repackage_flac_to_wav(
                source_path,
                track,
                &album,
                request.replace_source,
                control,
                &mut emit_stage,
            ),
            _ => unreachable!(),
        };

        match step_res {
            Ok(SingleTrackRepackageStatus::Converted(outcome)) => {
                total_bytes_before = total_bytes_before.saturating_add(outcome.bytes_before);
                total_bytes_after = total_bytes_after.saturating_add(outcome.bytes_after);
                converted_count = converted_count.saturating_add(1);
                outcomes.push(outcome);
            }
            Ok(SingleTrackRepackageStatus::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(err) => {
                // Ensure SQLite reflects any tracks already converted/replaced before surfacing error.
                rescan_album_folder_after_repackage(db, &album.folder_path, converted_count);
                on_progress(RepackageProgressEvent {
                    running: false,
                    album_id: album.id.clone(),
                    mode: mode.to_string(),
                    current_track: track_label,
                    stage: "failed".to_string(),
                    tracks_done: converted_count,
                    tracks_total,
                    progress: ((converted_count as f64) / (tracks_total as f64)).clamp(0.0, 1.0),
                    cancelled: false,
                    message: format!("重封装失败: {err}"),
                });
                return Err(err);
            }
        }
    }

    // Incrementally re-scan the album folder so SQLite immediately reflects new/replaced files.
    rescan_album_folder_after_repackage(db, &album.folder_path, converted_count);

    on_progress(RepackageProgressEvent {
        running: false,
        album_id: album.id.clone(),
        mode: mode.to_string(),
        current_track: String::new(),
        stage: if cancelled {
            "cancelled".to_string()
        } else {
            "completed".to_string()
        },
        tracks_done: converted_count,
        tracks_total,
        progress: if cancelled {
            ((converted_count as f64) / (tracks_total as f64)).clamp(0.0, 1.0)
        } else {
            1.0
        },
        cancelled,
        message: if cancelled {
            format!("已取消无损重封装（已完成 {converted_count}/{tracks_total} 轨）")
        } else {
            format!("无损重封装完成：共验证转换 {converted_count} 轨")
        },
    });

    Ok(RepackageExecuteResult {
        album_id: album.id,
        mode: mode.to_string(),
        converted_count,
        skipped_count,
        cancelled,
        bytes_before: total_bytes_before,
        bytes_after: total_bytes_after,
        outcomes,
    })
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::purity::inspect_track_purity;
    use tempfile::tempdir;

    fn write_test_wav(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        is_float: bool,
        raw_pcm: &[u8],
    ) {
        let bps_bytes = (bits_per_sample / 8) as u32;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (channels as u32) * bps_bytes;
        let data_size = raw_pcm.len() as u32;
        let riff_size = 36 + data_size;
        let fmt_tag: u16 = if is_float { 3 } else { 1 };

        let mut f = File::create(path).expect("create test wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&fmt_tag.to_le_bytes()).unwrap();
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&block_align.to_le_bytes()).unwrap();
        f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        f.write_all(raw_pcm).unwrap();
    }

    fn write_test_dff(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        compression: &[u8; 4],
        dsd_interleaved_msb: &[u8],
    ) {
        let mut prop_body = Vec::new();
        prop_body.extend_from_slice(b"SND ");
        prop_body.extend_from_slice(b"FS  ");
        prop_body.extend_from_slice(&4u64.to_be_bytes());
        prop_body.extend_from_slice(&sample_rate.to_be_bytes());
        prop_body.extend_from_slice(b"CHNL");
        prop_body.extend_from_slice(&2u64.to_be_bytes());
        prop_body.extend_from_slice(&channels.to_be_bytes());
        prop_body.extend_from_slice(b"CMPR");
        prop_body.extend_from_slice(&4u64.to_be_bytes());
        prop_body.extend_from_slice(compression);

        let dsd_pad = dsd_interleaved_msb.len() & 1;
        let frm8_size: u64 = 4
            + (12 + prop_body.len() as u64)
            + (12 + dsd_interleaved_msb.len() as u64 + dsd_pad as u64);

        let mut f = File::create(path).expect("create test dff");
        f.write_all(b"FRM8").unwrap();
        f.write_all(&frm8_size.to_be_bytes()).unwrap();
        f.write_all(b"DSD ").unwrap();
        f.write_all(b"PROP").unwrap();
        f.write_all(&(prop_body.len() as u64).to_be_bytes()).unwrap();
        f.write_all(&prop_body).unwrap();
        f.write_all(b"DSD ").unwrap();
        f.write_all(&(dsd_interleaved_msb.len() as u64).to_be_bytes())
            .unwrap();
        f.write_all(dsd_interleaved_msb).unwrap();
        if dsd_pad == 1 {
            f.write_all(&[0u8]).unwrap();
        }
    }

    fn minimal_png_bytes() -> Vec<u8> {
        let mut png = Vec::new();
        png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        // Minimal 16x16 IHDR chunk
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&16u32.to_be_bytes()); // width
        png.extend_from_slice(&16u32.to_be_bytes()); // height
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        png.extend_from_slice(&[0u8; 4]); // placeholder CRC
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        png
    }

    fn seed_album_and_tracks(
        db: &Database,
        album_id: &str,
        title: &str,
        artist: &str,
        folder: &Path,
        cover_path: Option<String>,
        tracks: Vec<LocalTrack>,
    ) {
        let album = LocalAlbum {
            id: album_id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: "LOSSLESS".to_string(),
            sample_rate: tracks.first().map_or(44_100, |t| t.sample_rate),
            bit_depth: tracks.first().map_or(16, |t| t.bit_depth),
            cover_path,
            cover_updated_at: 0,
            folder_path: folder.to_string_lossy().into_owned(),
            track_count: tracks.len() as u32,
            total_duration_secs: tracks.iter().map(|t| t.duration_secs).sum(),
            is_favorite: false,
            added_at: 1_700_000_000,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        db.replace_album_tracks(&album.id, &tracks).unwrap();
    }

    #[test]
    fn dff_to_dsf_repackage_preserves_exact_1bit_sha256_pads_0x96_and_embeds_id3_cover() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        let cover_bytes = minimal_png_bytes();
        let cover_path = dir.path().join("cover.png");
        fs::write(&cover_path, &cover_bytes).unwrap();

        // 5000 bytes/channel = 1 full 4096B block + 904 active bytes + 3192 tail pad bytes!
        let bytes_per_ch = 5000usize;
        let mut dff_payload = Vec::with_capacity(bytes_per_ch * 2);
        for i in 0..bytes_per_ch {
            let l = ((i * 37 + 13) & 0xFF) as u8;
            let r = ((i * 73 + 191) & 0xFF) as u8;
            dff_payload.push(l);
            dff_payload.push(r);
        }
        let mut expected_sha = Sha256::new();
        expected_sha.update(&dff_payload);
        let expected_sha_hex = expected_sha.finalize_hex();

        let dff_path = dir.path().join("01 - Nocturne.dff");
        write_test_dff(&dff_path, 2_822_400, 2, b"DSD ", &dff_payload);

        // Also test DST-compressed DFF rejection explicitly.
        let dst_dff = dir.path().join("dst_compressed.dff");
        write_test_dff(&dst_dff, 2_822_400, 2, b"DST ", &[0xAA; 256]);
        let dst_err = parse_dff_container(&dst_dff).unwrap_err();
        assert!(dst_err.to_string().contains(DST_DFF_REJECT_MSG));

        let track = LocalTrack {
            id: "trk-dff-1".to_string(),
            album_id: "alb-dff".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Nocturne in E-flat".to_string(),
            artist: "Clara Schumann".to_string(),
            file_path: dff_path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 0.014,
            format: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            channels: 2,
            bitrate_kbps: 5645,
            is_favorite: false,
            cover_path: Some(cover_path.to_string_lossy().into_owned()),
            ..Default::default()
        };
        seed_album_and_tracks(
            &db,
            "alb-dff",
            "DSD Masterworks",
            "Clara Schumann",
            dir.path(),
            Some(cover_path.to_string_lossy().into_owned()),
            vec![track],
        );

        let preview = preview_album_repackage(&db, "alb-dff").unwrap();
        assert_eq!(preview.available_modes, vec!["dffToDsf".to_string()]);
        assert_eq!(preview.default_mode.as_deref(), Some("dffToDsf"));
        assert_eq!(preview.tracks.len(), 1);
        assert!(preview.tracks[0].eligible);

        let control = RepackageControl::new();
        let mut progress_events = Vec::new();
        let res = execute_album_repackage(
            &db,
            RepackageExecuteRequest {
                album_id: "alb-dff".to_string(),
                mode: "dffToDsf".to_string(),
                track_ids: None,
                replace_source: false,
            },
            &control,
            |ev| progress_events.push(ev),
        )
        .unwrap();

        assert!(!res.cancelled);
        assert_eq!(res.converted_count, 1);
        assert_eq!(res.outcomes.len(), 1);
        let outcome = &res.outcomes[0];
        assert_eq!(outcome.hash_algorithm, "SHA-256");
        assert_eq!(outcome.source_hash, expected_sha_hex);
        assert_eq!(outcome.verified_output_hash, expected_sha_hex);
        assert!(!outcome.source_replaced);
        assert!(dff_path.is_file(), "source DFF must remain preserved by default");

        let out_path = Path::new(&outcome.output_path);
        assert!(out_path.is_file());
        let dsf_bytes = fs::read(out_path).unwrap();
        assert_eq!(&dsf_bytes[0..4], b"DSD ");
        let total_size = u64::from_le_bytes(dsf_bytes[12..20].try_into().unwrap());
        let meta_ptr = u64::from_le_bytes(dsf_bytes[20..28].try_into().unwrap());
        assert_eq!(total_size as usize, dsf_bytes.len());
        assert_eq!(meta_ptr, (DSF_HEADER_BYTES + 2 * 2 * DSF_BLOCK_SIZE_PER_CHANNEL) as u64);

        // Verify strict 0x96 tail padding in the final 4096B block for BOTH Left and Right channels.
        let sb2_start = DSF_HEADER_BYTES + 2 * DSF_BLOCK_SIZE_PER_CHANNEL;
        let sb2_left = &dsf_bytes[sb2_start..sb2_start + DSF_BLOCK_SIZE_PER_CHANNEL];
        let sb2_right =
            &dsf_bytes[sb2_start + DSF_BLOCK_SIZE_PER_CHANNEL..sb2_start + 2 * DSF_BLOCK_SIZE_PER_CHANNEL];
        assert!(sb2_left[904..4096].iter().all(|&b| b == 0x96));
        assert!(sb2_right[904..4096].iter().all(|&b| b == 0x96));

        // Verify appended ID3v2.3 metadata + embedded APIC cover bytes.
        let id3_slice = &dsf_bytes[meta_ptr as usize..];
        assert_eq!(&id3_slice[0..5], b"ID3\x03\x00");
        assert!(id3_slice.windows(4).any(|w| w == b"TIT2"));
        assert!(id3_slice.windows(4).any(|w| w == b"TPE1"));
        assert!(id3_slice.windows(4).any(|w| w == b"TALB"));
        assert!(id3_slice.windows(4).any(|w| w == b"TRCK"));
        assert!(id3_slice.windows(4).any(|w| w == b"TPOS"));
        assert!(id3_slice.windows(4).any(|w| w == b"APIC"));
        assert!(
            id3_slice.windows(cover_bytes.len()).any(|w| w == cover_bytes.as_slice()),
            "ID3 APIC frame must embed exact cover bytes"
        );

        let purity = inspect_track_purity(out_path).unwrap();
        assert!(purity.integrity_ok);
        assert_eq!(purity.purity_verdict, "dsd1Bit");
        assert_eq!(purity.sample_rate, 2_822_400);
        assert!(!progress_events.is_empty());
    }

    #[test]
    fn wav_to_flac_16bit_44k_and_24bit_96k_compress_and_pass_bit_exact_md5_readback() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        let cover_bytes = minimal_png_bytes();
        let cover_path = dir.path().join("cover.png");
        fs::write(&cover_path, &cover_bytes).unwrap();

        // Track 1: 16-bit / 44.1 kHz stereo musical waveform (10,000 frames -> 2 full 4096 + 1808 tail).
        let frames_16 = 10_000usize;
        let mut pcm16 = Vec::with_capacity(frames_16 * 4);
        for i in 0..frames_16 {
            let t = (i as f64) / 44_100.0;
            let l = ((0.55 * (std::f64::consts::TAU * 440.0 * t).sin()
                + 0.20 * (std::f64::consts::TAU * 880.0 * t).sin())
                * 32_767.0)
                .round() as i16;
            let r = ((0.50 * (std::f64::consts::TAU * 440.0 * t).sin()
                + 0.25 * (std::f64::consts::TAU * 660.0 * t).sin())
                * 32_767.0)
                .round() as i16;
            pcm16.extend_from_slice(&l.to_le_bytes());
            pcm16.extend_from_slice(&r.to_le_bytes());
        }
        let wav16_path = dir.path().join("01 - CD16.wav");
        write_test_wav(&wav16_path, 44_100, 2, 16, false, &pcm16);

        // Track 2: 24-bit / 96 kHz stereo Hi-Res waveform (9,000 frames -> tests Rice2 + LPC + Mid-Side).
        let frames_24 = 9_000usize;
        let mut pcm24 = Vec::with_capacity(frames_24 * 6);
        for i in 0..frames_24 {
            let t = (i as f64) / 96_000.0;
            let l = ((0.60 * (std::f64::consts::TAU * 330.0 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 990.0 * t).cos())
                * 8_388_607.0)
                .round() as i32;
            let r = ((0.58 * (std::f64::consts::TAU * 330.0 * t).sin()
                + 0.12 * (std::f64::consts::TAU * 1320.0 * t).sin())
                * 8_388_607.0)
                .round() as i32;
            pcm24.extend_from_slice(&l.to_le_bytes()[0..3]);
            pcm24.extend_from_slice(&r.to_le_bytes()[0..3]);
        }
        let wav24_path = dir.path().join("02 - Master24.wav");
        write_test_wav(&wav24_path, 96_000, 2, 24, false, &pcm24);

        // Also check IEEE float WAV rejection.
        let float_wav_path = dir.path().join("float32.wav");
        let float_pcm: Vec<u8> = [0.25f32, -0.25f32]
            .iter()
            .cycle()
            .take(128)
            .flat_map(|v| v.to_le_bytes())
            .collect();
        write_test_wav(&float_wav_path, 48_000, 2, 32, true, &float_pcm);

        let tracks = vec![
            LocalTrack {
                id: "trk-wav-16".to_string(),
                album_id: "alb-wav".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "CD Track".to_string(),
                artist: "Studio Artist".to_string(),
                file_path: wav16_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: (frames_16 as f64) / 44_100.0,
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 1411,
                is_favorite: false,
                cover_path: Some(cover_path.to_string_lossy().into_owned()),
                ..Default::default()
            },
            LocalTrack {
                id: "trk-wav-24".to_string(),
                album_id: "alb-wav".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "HiRes Track".to_string(),
                artist: "Studio Artist".to_string(),
                file_path: wav24_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: (frames_24 as f64) / 96_000.0,
                format: "WAV".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4608,
                is_favorite: false,
                cover_path: Some(cover_path.to_string_lossy().into_owned()),
                ..Default::default()
            },
            LocalTrack {
                id: "trk-wav-float".to_string(),
                album_id: "alb-wav".to_string(),
                disc_no: 1,
                track_no: 3,
                title: "Float Track".to_string(),
                artist: "Studio Artist".to_string(),
                file_path: float_wav_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 0.01,
                format: "WAV".to_string(),
                sample_rate: 48_000,
                bit_depth: 32,
                channels: 2,
                bitrate_kbps: 3072,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
        ];
        seed_album_and_tracks(
            &db,
            "alb-wav",
            "Lossless WAV Album",
            "Studio Artist",
            dir.path(),
            Some(cover_path.to_string_lossy().into_owned()),
            tracks,
        );

        let preview = preview_album_repackage(&db, "alb-wav").unwrap();
        assert_eq!(preview.available_modes, vec!["wavToFlac".to_string()]);
        assert!(preview.tracks[0].eligible);
        assert!(preview.tracks[1].eligible);
        assert!(!preview.tracks[2].eligible);
        assert_eq!(
            preview.tracks[2].skip_reason.as_deref(),
            Some(FLOAT_WAV_REJECT_MSG)
        );

        let control = RepackageControl::new();
        let res = execute_album_repackage(
            &db,
            RepackageExecuteRequest {
                album_id: "alb-wav".to_string(),
                mode: "wavToFlac".to_string(),
                track_ids: Some(vec!["trk-wav-16".to_string(), "trk-wav-24".to_string()]),
                replace_source: false,
            },
            &control,
            |_| {},
        )
        .unwrap();

        assert!(!res.cancelled);
        assert_eq!(res.converted_count, 2);
        assert_eq!(res.outcomes.len(), 2);

        for (outcome, expected_pcm) in res.outcomes.iter().zip([&pcm16, &pcm24]) {
            assert_eq!(outcome.hash_algorithm, "PCM-MD5");
            assert_eq!(outcome.source_hash, outcome.verified_output_hash);
            assert!(!outcome.source_replaced);
            assert!(
                outcome.bytes_after < outcome.bytes_before,
                "expected lossless FLAC compression ({} < {}) for {}",
                outcome.bytes_after,
                outcome.bytes_before,
                outcome.title
            );

            let out_path = Path::new(&outcome.output_path);
            let mut decoded = Vec::new();
            let (rb_spec, _) = stream_lossless_pcm_le_range(out_path, 0, None, |chunk| {
                decoded.extend_from_slice(chunk);
                Ok(true)
            })
            .unwrap();
            assert_eq!(decoded, *expected_pcm);
            assert!(rb_spec.streaminfo_md5.is_some());

            let raw_flac = fs::read(out_path).unwrap();
            assert!(!raw_flac.windows(10).any(|w| w.eq_ignore_ascii_case(b"REPLAYGAIN")));

            let purity = inspect_track_purity(out_path).unwrap();
            assert!(purity.integrity_ok);
            assert_eq!(purity.format, "FLAC");
        }

        // Source WAV files preserved by default.
        assert!(wav16_path.is_file());
        assert!(wav24_path.is_file());
    }

    #[test]
    fn flac_to_wav_passes_bit_exact_md5_readback_and_preserves_source_by_default() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Generate a genuine 24-bit / 96 kHz stereo FLAC via our encoder from known PCM.
        let frames = 6_000usize;
        let mut original_pcm = Vec::with_capacity(frames * 6);
        let mut ch0 = Vec::with_capacity(frames);
        let mut ch1 = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = (i as f64) / 96_000.0;
            let l = ((0.55 * (std::f64::consts::TAU * 523.25 * t).sin()) * 8_388_607.0).round()
                as i32;
            let r = ((0.45 * (std::f64::consts::TAU * 659.25 * t).cos()) * 8_388_607.0).round()
                as i32;
            ch0.push(l as i64);
            ch1.push(r as i64);
            original_pcm.extend_from_slice(&l.to_le_bytes()[0..3]);
            original_pcm.extend_from_slice(&r.to_le_bytes()[0..3]);
        }

        let mut expected_md5 = Md5::new();
        expected_md5.update(&original_pcm);
        let expected_md5_bytes: [u8; 16] = expected_md5.finalize().into();
        let expected_md5_hex = hex::encode(expected_md5_bytes);

        let flac_path = dir.path().join("01 - Roundtrip24.flac");
        {
            let f1 = encode_flac_frame(
                &[ch0[..4096].to_vec(), ch1[..4096].to_vec()],
                4096,
                0,
                96_000,
                24,
            );
            let f2 = encode_flac_frame(
                &[ch0[4096..].to_vec(), ch1[4096..].to_vec()],
                frames - 4096,
                1,
                96_000,
                24,
            );
            let min_fs = (f1.len().min(f2.len())) as u32;
            let max_fs = (f1.len().max(f2.len())) as u32;
            let si = build_flac_streaminfo_body(
                4096,
                4096,
                min_fs,
                max_fs,
                96_000,
                2,
                24,
                frames as u64,
                expected_md5_bytes,
            );
            let mut out = File::create(&flac_path).unwrap();
            out.write_all(b"fLaC").unwrap();
            write_flac_metadata_block(&mut out, 0, true, &si).unwrap();
            out.write_all(&f1).unwrap();
            out.write_all(&f2).unwrap();
        }

        let track = LocalTrack {
            id: "trk-flac-1".to_string(),
            album_id: "alb-flac".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Roundtrip Master".to_string(),
            artist: "HiRes Ensemble".to_string(),
            file_path: flac_path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: (frames as f64) / 96_000.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 2800,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        seed_album_and_tracks(
            &db,
            "alb-flac",
            "FLAC Master Album",
            "HiRes Ensemble",
            dir.path(),
            None,
            vec![track],
        );

        let control = RepackageControl::new();
        let res = execute_album_repackage(
            &db,
            RepackageExecuteRequest {
                album_id: "alb-flac".to_string(),
                mode: "flacToWav".to_string(),
                track_ids: None,
                replace_source: false,
            },
            &control,
            |_| {},
        )
        .unwrap();

        assert!(!res.cancelled);
        assert_eq!(res.converted_count, 1);
        let outcome = &res.outcomes[0];
        assert_eq!(outcome.hash_algorithm, "PCM-MD5");
        assert_eq!(outcome.source_hash, expected_md5_hex);
        assert_eq!(outcome.verified_output_hash, expected_md5_hex);
        assert!(!outcome.source_replaced);
        assert!(flac_path.is_file(), "source FLAC must be preserved by default");

        let wav_path = Path::new(&outcome.output_path);
        assert!(wav_path.is_file());
        let mut decoded_wav_pcm = Vec::new();
        stream_lossless_pcm_le_range(wav_path, 0, None, |chunk| {
            decoded_wav_pcm.extend_from_slice(chunk);
            Ok(true)
        })
        .unwrap();
        assert_eq!(decoded_wav_pcm, original_pcm);

        let purity = inspect_track_purity(wav_path).unwrap();
        assert!(purity.integrity_ok);
        assert_eq!(purity.format, "WAV");
        assert_eq!(purity.container_bit_depth, 24);
        assert_eq!(purity.effective_bit_depth, 24);
    }

    struct TestFlacBitInspector<'a> {
        data: &'a [u8],
        bit_pos: usize,
    }

    impl<'a> TestFlacBitInspector<'a> {
        fn new(data: &'a [u8], byte_offset: usize) -> Self {
            Self {
                data,
                bit_pos: byte_offset * 8,
            }
        }

        fn remaining_bits(&self) -> usize {
            (self.data.len() * 8).saturating_sub(self.bit_pos)
        }

        fn read_bits(&mut self, n: u32) -> u64 {
            let mut val = 0u64;
            for _ in 0..n {
                let byte = self.data[self.bit_pos / 8];
                let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
                val = (val << 1) | (bit as u64);
                self.bit_pos += 1;
            }
            val
        }

        fn read_signed_bits(&mut self, n: u32) -> i64 {
            if n == 0 {
                return 0;
            }
            let raw = self.read_bits(n);
            if n >= 64 {
                return raw as i64;
            }
            let shift = 64 - n;
            ((raw << shift) as i64) >> shift
        }

        fn read_unary_zeros(&mut self) -> u64 {
            let mut zeros = 0u64;
            while self.read_bits(1) == 0 {
                zeros += 1;
            }
            zeros
        }

        fn align_byte(&mut self) {
            let rem = self.bit_pos % 8;
            if rem != 0 {
                let pad = self.read_bits((8 - rem) as u32);
                assert_eq!(pad, 0, "FLAC frame tail alignment bits must be zero");
            }
        }
    }

    fn assert_flac_file_has_zero_out_of_i32_residuals(flac_bytes: &[u8]) -> usize {
        assert_eq!(&flac_bytes[0..4], b"fLaC");
        let mut pos = 4usize;
        let mut stream_bps: u32 = 0;
        loop {
            let hdr = flac_bytes[pos];
            let is_last = (hdr & 0x80) != 0;
            let block_type = hdr & 0x7F;
            let len = ((flac_bytes[pos + 1] as usize) << 16)
                | ((flac_bytes[pos + 2] as usize) << 8)
                | (flac_bytes[pos + 3] as usize);
            pos += 4;
            if block_type == 0 && len == 34 {
                let packed = u64::from_be_bytes(
                    flac_bytes[pos + 10..pos + 18].try_into().unwrap(),
                );
                stream_bps = (((packed >> 36) & 0x1F) as u32) + 1;
            }
            pos += len;
            if is_last {
                break;
            }
        }
        assert!(stream_bps > 0, "STREAMINFO must declare valid bit depth");

        let mut br = TestFlacBitInspector::new(flac_bytes, pos);
        let mut frame_count = 0usize;

        while br.remaining_bits() > 0 {
            let b0 = br.read_bits(8) as u8;
            let b1 = br.read_bits(8) as u8;
            assert_eq!(b0, 0xFF, "FLAC sync byte 0");
            assert_eq!(b1 & 0xFE, 0xF8, "FLAC sync byte 1");

            let b2 = br.read_bits(8) as u8;
            let bs_code = b2 >> 4;
            let sr_code = b2 & 0x0F;

            let b3 = br.read_bits(8) as u8;
            let ch_assign = b3 >> 4;
            let ss_code = (b3 >> 1) & 0x07;

            let first = br.read_bits(8) as u8;
            let extra_utf8 = if first < 0x80 {
                0
            } else if (first & 0xE0) == 0xC0 {
                1
            } else if (first & 0xF0) == 0xE0 {
                2
            } else if (first & 0xF8) == 0xF0 {
                3
            } else if (first & 0xFC) == 0xF8 {
                4
            } else if (first & 0xFE) == 0xFC {
                5
            } else {
                6
            };
            for _ in 0..extra_utf8 {
                let _ = br.read_bits(8);
            }

            let block_size: usize = match bs_code {
                1 => 192,
                2..=5 => 576usize << (bs_code - 2),
                6 => (br.read_bits(8) as usize) + 1,
                7 => (br.read_bits(16) as usize) + 1,
                8..=15 => 256usize << (bs_code - 8),
                _ => panic!("unexpected FLAC bs_code {bs_code}"),
            };
            match sr_code {
                12 => {
                    let _ = br.read_bits(8);
                }
                13 | 14 => {
                    let _ = br.read_bits(16);
                }
                _ => {}
            }
            let _crc8 = br.read_bits(8);

            let channels: usize = if ch_assign <= 7 {
                (ch_assign as usize) + 1
            } else {
                2
            };
            let frame_bps: u32 = match ss_code {
                0 => stream_bps,
                1 => 8,
                2 => 12,
                4 => 16,
                5 => 20,
                6 => 24,
                7 => 32,
                _ => panic!("unexpected FLAC ss_code {ss_code}"),
            };

            for ch in 0..channels {
                let subframe_bps = match (ch_assign, ch) {
                    (8, 1) | (9, 0) | (10, 1) => frame_bps + 1,
                    _ => frame_bps,
                };
                assert_eq!(br.read_bits(1), 0, "subframe pad bit must be 0");
                let sf_type = br.read_bits(6) as u8;
                let has_wasted = br.read_bits(1) != 0;
                let wasted = if has_wasted {
                    (br.read_unary_zeros() as u32) + 1
                } else {
                    0
                };
                let eff_bps = subframe_bps - wasted;

                match sf_type {
                    0 => {
                        let _ = br.read_signed_bits(eff_bps);
                    }
                    1 => {
                        for _ in 0..block_size {
                            let _ = br.read_signed_bits(eff_bps);
                        }
                    }
                    8..=12 | 32..=63 => {
                        let order = if sf_type <= 12 {
                            (sf_type - 8) as usize
                        } else {
                            (sf_type - 31) as usize
                        };
                        for _ in 0..order {
                            let _ = br.read_signed_bits(eff_bps);
                        }
                        if sf_type >= 32 {
                            let qlp_prec = (br.read_bits(4) as u32) + 1;
                            let _qlp_shift = br.read_signed_bits(5);
                            for _ in 0..order {
                                let _ = br.read_signed_bits(qlp_prec);
                            }
                        }

                        let coding_method = br.read_bits(2) as u8;
                        let (param_bits, escape_code): (u32, u64) = match coding_method {
                            0 => (4, 15),
                            1 => (5, 31),
                            other => panic!("unexpected coding_method {other}"),
                        };
                        let partition_order = br.read_bits(4) as u32;
                        let num_parts = 1usize << partition_order;
                        let part_samples = block_size / num_parts;
                        for p in 0..num_parts {
                            let count = if p == 0 {
                                part_samples - order
                            } else {
                                part_samples
                            };
                            let param = br.read_bits(param_bits);
                            if param == escape_code {
                                let esc_bps = br.read_bits(5) as u32;
                                if esc_bps > 0 {
                                    for _ in 0..count {
                                        let r = br.read_signed_bits(esc_bps);
                                        assert!(
                                            residual_fits_rfc9639(r),
                                            "escaped residual {r} exceeds RFC 9639 §9.2.5 range"
                                        );
                                    }
                                }
                            } else {
                                let k = param as u32;
                                for _ in 0..count {
                                    let q = br.read_unary_zeros();
                                    let rem = if k == 0 { 0 } else { br.read_bits(k) };
                                    let folded = q
                                        .checked_shl(k)
                                        .expect("rice folded shift overflow")
                                        | rem;
                                    assert!(
                                        folded <= FLAC_MAX_FOLDED_RESIDUAL,
                                        "folded Rice residual 0x{folded:X} exceeds RFC 9639 §9.2.5 bound 0xFFFFFFFE"
                                    );
                                    let r = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                                    assert!(
                                        residual_fits_rfc9639(r),
                                        "Rice residual {r} exceeds RFC 9639 §9.2.5 range"
                                    );
                                }
                            }
                        }
                    }
                    other => panic!("unexpected FLAC subframe type {other}"),
                }
            }

            br.align_byte();
            let _crc16 = br.read_bits(16);
            frame_count += 1;
        }

        assert_eq!(br.bit_pos, flac_bytes.len() * 8);
        frame_count
    }

    #[test]
    fn wav_to_flac_32bit_full_scale_alternating_stereo_guards_i32_residuals_and_roundtrips() {
        // 1. Direct unit checks on RFC 9639 §9.2.5 exact residual bounds (-2^31 + 1 ..= 2^31 - 1).
        assert!(residual_fits_rfc9639(-(i32::MAX as i64)));
        assert!(residual_fits_rfc9639(i32::MAX as i64));
        assert!(
            !residual_fits_rfc9639(i32::MIN as i64),
            "RFC 9639 §9.2.5 forbids -2^31 (-2_147_483_648) as a coded residual"
        );
        assert!(!residual_fits_rfc9639((i32::MAX as i64) + 1));

        let out_of_range = [0i64, (i32::MAX as i64) + 1, 0, 0];
        assert!(plan_optimal_residuals(&out_of_range, 4, 0, usize::MAX).is_none());
        let forbidden_i32_min = [i32::MIN as i64, 0, 0, 0, 0, 0, 0, 0];
        assert!(plan_single_rice_partition(&forbidden_i32_min, 5, 30).is_none());
        let valid_min_residual = [-(i32::MAX as i64), 0, 0, 0, 0, 0, 0, 0];
        assert!(plan_single_rice_partition(&valid_min_residual, 5, 30).is_some());

        // An unpredictable 33-bit full-scale side channel must reject overflowing Fixed/LPC
        // predictors and fall back cleanly to Verbatim (never emitting >32-bit residuals).
        let mut lfsr: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut side_33_unpredictable = Vec::with_capacity(256);
        for _ in 0..256 {
            lfsr ^= lfsr << 13;
            lfsr ^= lfsr >> 7;
            lfsr ^= lfsr << 17;
            let sample = if (lfsr & 1) == 0 {
                (i32::MAX as i64) - (i32::MIN as i64)
            } else {
                (i32::MIN as i64) - (i32::MAX as i64)
            };
            side_33_unpredictable.push(sample);
        }
        let planned_side = plan_subframe(&side_33_unpredictable, 33);
        match &planned_side.kind {
            ChosenSubframeKind::Verbatim | ChosenSubframeKind::Constant(_) => {}
            ChosenSubframeKind::Fixed { order, residuals, .. }
            | ChosenSubframeKind::Lpc { order, residuals, .. } => {
                for &r in &residuals[*order..] {
                    assert!(residual_fits_rfc9639(r));
                }
            }
        }
        assert!(
            matches!(planned_side.kind, ChosenSubframeKind::Verbatim),
            "unpredictable full-scale 33-bit side channel must fall back cleanly to Verbatim"
        );

        // 2. End-to-end 32-bit full-scale alternating stereo WAV -> FLAC roundtrip (5000 frames:
        //    first 4096 frames pure alternating [i32::MAX, i32::MIN] L/R; remaining 904 frames
        //    pseudorandom full-scale extremes so BOTH Fixed/LPC guards and Verbatim fallback run).
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();
        let total_frames = 5_000usize;
        let mut pcm32 = Vec::with_capacity(total_frames * 8);
        let mut prng: u64 = 0xD1B5_4A32_D192_ED03;
        for i in 0..total_frames {
            let (l, r): (i32, i32) = if i < 4096 {
                if i % 2 == 0 {
                    (i32::MAX, i32::MIN)
                } else {
                    (i32::MIN, i32::MAX)
                }
            } else {
                prng = prng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let l_val = if (prng >> 63) == 0 { i32::MAX } else { i32::MIN };
                prng = prng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let r_val = if (prng >> 63) == 0 { i32::MIN } else { i32::MAX };
                (l_val, r_val)
            };
            pcm32.extend_from_slice(&l.to_le_bytes());
            pcm32.extend_from_slice(&r.to_le_bytes());
        }

        let wav32_path = dir.path().join("01 - FullScale32.wav");
        write_test_wav(&wav32_path, 48_000, 2, 32, false, &pcm32);

        let track = LocalTrack {
            id: "trk-wav-32".to_string(),
            album_id: "alb-wav-32".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Full Scale 32-bit".to_string(),
            artist: "RFC Tester".to_string(),
            file_path: wav32_path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: (total_frames as f64) / 48_000.0,
            format: "WAV".to_string(),
            sample_rate: 48_000,
            bit_depth: 32,
            channels: 2,
            bitrate_kbps: 3072,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        seed_album_and_tracks(
            &db,
            "alb-wav-32",
            "32-bit PCM Test",
            "RFC Tester",
            dir.path(),
            None,
            vec![track],
        );

        let control = RepackageControl::new();
        let res = execute_album_repackage(
            &db,
            RepackageExecuteRequest {
                album_id: "alb-wav-32".to_string(),
                mode: "wavToFlac".to_string(),
                track_ids: None,
                replace_source: false,
            },
            &control,
            |_| {},
        )
        .unwrap();

        assert_eq!(res.converted_count, 1);
        let outcome = &res.outcomes[0];
        assert_eq!(outcome.source_hash, outcome.verified_output_hash);

        let flac_path = Path::new(&outcome.output_path);
        let flac_bytes = fs::read(flac_path).unwrap();
        let inspected_frames = assert_flac_file_has_zero_out_of_i32_residuals(&flac_bytes);
        assert_eq!(inspected_frames, 2);

        let mut decoded = Vec::new();
        let (spec, decoded_frames) = stream_lossless_pcm_le_range(flac_path, 0, None, |chunk| {
            decoded.extend_from_slice(chunk);
            Ok(true)
        })
        .unwrap();
        assert_eq!(spec.bits_per_sample, 32);
        assert_eq!(decoded_frames, total_frames as u64);
        assert_eq!(decoded, pcm32);
    }

    #[test]
    fn parse_dff_container_rejects_unaligned_channel_data_size() {
        let dir = tempdir().unwrap();

        // 2-channel stereo DFF with 101 DSD bytes (101 % 2 != 0) must be rejected with AppError::Parse.
        let unaligned_stereo = dir.path().join("unaligned_stereo.dff");
        write_test_dff(&unaligned_stereo, 2_822_400, 2, b"DSD ", &[0x55u8; 101]);
        let stereo_err = parse_dff_container(&unaligned_stereo).unwrap_err();
        assert!(
            matches!(stereo_err, AppError::Parse(_)),
            "expected AppError::Parse for unaligned stereo DFF, got: {stereo_err:?}"
        );

        // 6-channel 5.1 DFF with 100 DSD bytes (100 % 6 != 0) must also be rejected.
        let unaligned_multi = dir.path().join("unaligned_6ch.dff");
        write_test_dff(&unaligned_multi, 2_822_400, 6, b"DSD ", &[0xAAu8; 100]);
        let multi_err = parse_dff_container(&unaligned_multi).unwrap_err();
        assert!(
            matches!(multi_err, AppError::Parse(_)),
            "expected AppError::Parse for unaligned 6-ch DFF, got: {multi_err:?}"
        );
    }

    #[test]
    fn execute_album_repackage_rescans_db_when_batch_fails_after_partial_replacement() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Track 1: valid 16-bit PCM WAV that converts & replaces source on disk.
        let frames = 2_048usize;
        let mut pcm16 = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let s = ((i as i32 * 31) % 20_000 - 10_000) as i16;
            pcm16.extend_from_slice(&s.to_le_bytes());
            pcm16.extend_from_slice(&(-s).to_le_bytes());
        }
        let wav1_path = dir.path().join("01 - ValidTrack.wav");
        write_test_wav(&wav1_path, 44_100, 2, 16, false, &pcm16);

        // Track 2: 32-bit IEEE float WAV that causes repackage_wav_to_flac to return Err.
        let float_pcm: Vec<u8> = [0.25f32, -0.25f32]
            .iter()
            .cycle()
            .take(256)
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let wav2_path = dir.path().join("02 - FloatFail.wav");
        write_test_wav(&wav2_path, 44_100, 2, 32, true, &float_pcm);

        let tracks = vec![
            LocalTrack {
                id: "trk-part-1".to_string(),
                album_id: "alb-partial-rescan".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "ValidTrack".to_string(),
                artist: "Rescan Artist".to_string(),
                file_path: wav1_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: (frames as f64) / 44_100.0,
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 1411,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-part-2".to_string(),
                album_id: "alb-partial-rescan".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "FloatFail".to_string(),
                artist: "Rescan Artist".to_string(),
                file_path: wav2_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 0.01,
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 32,
                channels: 2,
                bitrate_kbps: 2822,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
        ];
        seed_album_and_tracks(
            &db,
            "alb-partial-rescan",
            "Partial Failure Album",
            "Rescan Artist",
            dir.path(),
            None,
            tracks,
        );

        let control = RepackageControl::new();
        let err = execute_album_repackage(
            &db,
            RepackageExecuteRequest {
                album_id: "alb-partial-rescan".to_string(),
                mode: "wavToFlac".to_string(),
                track_ids: None,
                replace_source: true,
            },
            &control,
            |_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains(FLOAT_WAV_REJECT_MSG));

        let flac1_path = dir.path().join("01 - ValidTrack.flac");
        assert!(flac1_path.is_file(), "track 1 FLAC output must exist");
        assert!(
            !wav1_path.exists(),
            "track 1 source WAV must have been replaced"
        );

        // SQLite must have been rescanned immediately so it points to the new FLAC, not deleted WAV.
        let db_tracks = db.get_album_tracks("alb-partial-rescan").unwrap();
        assert!(
            db_tracks.iter().any(|t| {
                Path::new(&t.file_path).file_name()
                    == Some(std::ffi::OsStr::new("01 - ValidTrack.flac"))
            }),
            "SQLite must reflect replaced track 1 FLAC after mid-batch failure"
        );
        assert!(
            !db_tracks.iter().any(|t| {
                Path::new(&t.file_path).file_name()
                    == Some(std::ffi::OsStr::new("01 - ValidTrack.wav"))
            }),
            "SQLite must not retain stale path to deleted track 1 WAV"
        );
    }
}
