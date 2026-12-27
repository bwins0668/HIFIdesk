//! Lossless 1-click SACD `.iso` to track-by-track Sony `.dsf` extractor.
//!
//! Redline #0 guarantee:
//! - Zero EQ, zero DSP, zero PCM conversion, zero gain/dithering coloration.
//! - Streams raw 1-bit DSD bytes bit-exactly from `SacdVirtualDsfReader` in 256 KiB
//!   chunks into `<output_dir>/<01 - sanitized title>.dsf.part`, appends a standard
//!   ID3v2.3 (UTF-16LE with BOM) metadata chunk, seeks back to byte `12` to patch
//!   `total_file_size` (`u64` LE at `12..20`) and `metadata_pointer` (`u64` LE at
//!   `20..28`), flushes, and atomically renames `.dsf.part` -> `.dsf`.
//! - Source `.iso` files are strictly opened read-only and never modified.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::audio::sacd_iso::{
    inspect_sacd_iso, SacdIsoInfo, SacdIsoTrackInfo, SacdVirtualDsfReader,
};
use crate::error::{AppError, AppResult};

/// Zero-DC DSD silence byte in LSB-first Sony DSF bit order (`0x69.reverse_bits() == 0x96`).
const DSD_SILENCE_LSB: u8 = 0x96;

/// Streaming copy buffer size (256 KiB) for sequential throughput and fast cancellation.
const STREAM_CHUNK_BYTES: usize = 256 * 1024;

/// Standard Sony DSF `"DSD "` chunk length in bytes.
const DSF_HEADER_SIZE: u64 = 28;

/// Byte offset of `total_file_size` (`u64` LE) inside the Sony DSF `"DSD "` chunk.
const DSF_TOTAL_SIZE_OFFSET: u64 = 12;

/// Maximum tag payload representable by a 28-bit ID3v2 synchsafe size field.
const MAX_ID3_SYNCHSAFE_SIZE: usize = 0x0FFF_FFFF;

/// Minimum interval between intra-track progress callbacks for large DSD tracks.
const INTRA_TRACK_PROGRESS_INTERVAL: Duration = Duration::from_millis(120);

/// Prioritized companion folder cover art filenames copied alongside extracted `.dsf` files.
const COVER_CANDIDATE_NAMES: &[&str] = &[
    "cover.jpg",
    "folder.jpg",
    "cover.jpeg",
    "folder.jpeg",
    "cover.png",
    "folder.png",
];

/// Progress event emitted during SACD `.iso` -> `.dsf` lossless extraction.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdExportProgressEvent {
    pub running: bool,
    pub iso_path: String,
    pub current_track: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

/// Summary returned after SACD `.iso` -> `.dsf` extraction finishes or is cancelled.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdExportResult {
    pub iso_path: String,
    pub output_dir: String,
    pub files_written: Vec<String>,
    pub tracks_exported: u32,
    pub bytes_written: u64,
    pub cancelled: bool,
}

/// Cooperative cancellation handle shared between IPC commands and the SACD export worker.
#[derive(Debug, Clone)]
pub struct SacdExportControl {
    cancelled: Arc<AtomicBool>,
}

impl Default for SacdExportControl {
    fn default() -> Self {
        Self::new()
    }
}

impl SacdExportControl {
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

/// Encode a 28-bit unsigned integer into a 4-byte ID3v2 synchsafe integer
/// (7 payload bits per byte with bit 7 cleared to `0`).
#[inline]
fn encode_synchsafe_u32(value: u32) -> [u8; 4] {
    [
        ((value >> 21) & 0x7F) as u8,
        ((value >> 14) & 0x7F) as u8,
        ((value >> 7) & 0x7F) as u8,
        (value & 0x7F) as u8,
    ]
}

/// Append a single ID3v2.3 text frame encoded in UTF-16LE with BOM (`0x01 0xFF 0xFE`).
///
/// Per ID3v2.3.0 Section 3.3, frame body sizes are standard 32-bit big-endian integers
/// (not synchsafe; synchsafe encoding applies only to the 10-byte top-level ID3v2 header).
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
    out.extend_from_slice(&[0x00, 0x00]); // Frame flags
    out.push(0x01); // Encoding byte: UTF-16 with BOM
    out.push(0xFF); // UTF-16LE BOM byte 0
    out.push(0xFE); // UTF-16LE BOM byte 1
    for unit in utf16_units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

/// Build a standards-compliant ID3v2.3 metadata chunk for appending to a Sony `.dsf` file.
///
/// Format:
/// - Header (10 bytes): `"ID3"`, version `0x03 0x00`, flags `0x00`, 4-byte synchsafe body size.
/// - Frames (UTF-16LE with BOM `0x01 0xFF 0xFE`):
///   - `TIT2` (title)
///   - `TPE1` (artist)
///   - `TALB` (album)
///   - `TRCK` (`"{track_no}/{total_tracks}"` when `total_tracks > 0`, else `"{track_no}"`)
///
/// Compatible with `lofty`, FiiO DAPs, Sony Walkman, and foobar2000 for full Unicode/CJK tags.
pub fn build_id3v23_chunk(
    title: &str,
    artist: &str,
    album: &str,
    track_no: u32,
    total_tracks: u32,
) -> Vec<u8> {
    let mut frames = Vec::with_capacity(256);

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

    if frames.len() > MAX_ID3_SYNCHSAFE_SIZE {
        frames.truncate(MAX_ID3_SYNCHSAFE_SIZE);
    }

    let mut tag = Vec::with_capacity(10 + frames.len());
    tag.extend_from_slice(b"ID3");
    tag.push(0x03); // ID3v2.3 major version
    tag.push(0x00); // Revision 0
    tag.push(0x00); // Flags
    tag.extend_from_slice(&encode_synchsafe_u32(frames.len() as u32));
    tag.extend_from_slice(&frames);
    tag
}

fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name);
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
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
    )
}

/// Sanitize a single directory or filename stem so it is safe on Windows/macOS/Linux
/// while preserving Unicode CJK text.
fn sanitize_fs_component(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;

    for ch in raw.chars() {
        let forbidden = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
        ) || ch.is_control();
        if forbidden || ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }

    let trimmed = out.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }

    let truncated: String = trimmed.chars().take(120).collect();
    let final_stem = truncated.trim().trim_end_matches(['.', ' ']).trim();
    if final_stem.is_empty() {
        return fallback.to_string();
    }

    if is_windows_reserved_name(final_stem) {
        format!("{final_stem}_")
    } else {
        final_stem.to_string()
    }
}

fn resolve_output_dir(iso_path: &Path, info: &SacdIsoInfo, output_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = output_dir {
        if !dir.as_os_str().is_empty() {
            return dir.to_path_buf();
        }
    }

    let iso_parent = iso_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let iso_stem = iso_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("SACD Album");

    let raw_album = if !info.album_title.trim().is_empty() {
        info.album_title.trim()
    } else {
        iso_stem
    };

    let safe_album = sanitize_fs_component(raw_album, "SACD Album");
    iso_parent.join(format!("{safe_album} [SACD DSF]"))
}

fn select_tracks<'a>(
    info: &'a SacdIsoInfo,
    track_numbers: Option<&[u32]>,
) -> AppResult<Vec<&'a SacdIsoTrackInfo>> {
    let selected: Vec<&'a SacdIsoTrackInfo> = match track_numbers {
        Some(requested) if !requested.is_empty() => {
            let wanted: HashSet<u32> = requested.iter().copied().collect();
            info.tracks
                .iter()
                .filter(|track| wanted.contains(&track.track_no))
                .collect()
        }
        _ => info.tracks.iter().collect(),
    };

    if selected.is_empty() {
        return Err(AppError::InvalidInput(
            "未匹配到指定的 SACD 音轨编号".to_string(),
        ));
    }

    Ok(selected)
}

/// Best-effort copy of `cover.jpg` / `folder.jpg` (and `.jpeg` / `.png` variants)
/// from the ISO's folder into `output_dir`.
fn copy_companion_cover(iso_path: &Path, output_dir: &Path) {
    let Some(iso_parent) = iso_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return;
    };

    let Ok(entries) = fs::read_dir(iso_parent) else {
        return;
    };

    let mut candidates: Vec<(usize, PathBuf, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = file_name.to_ascii_lowercase();
        if let Some(priority) = COVER_CANDIDATE_NAMES.iter().position(|&name| name == lower) {
            if let Ok(meta) = entry.metadata() {
                if meta.len() > 0 {
                    let file_name_owned = file_name.to_string();
                    candidates.push((priority, path, file_name_owned));
                }
            }
        }
    }

    candidates.sort_by_key(|(priority, _, _)| *priority);

    if let Some((_, src_cover, file_name)) = candidates.into_iter().next() {
        let dst_cover = output_dir.join(&file_name);
        if dst_cover == src_cover || dst_cover.exists() {
            return;
        }
        if let Err(err) = fs::copy(&src_cover, &dst_cover) {
            warn!(
                src = %src_cover.display(),
                dst = %dst_cover.display(),
                error = %err,
                "Failed to copy companion folder cover into SACD DSF export directory"
            );
        }
    }
}

enum TrackWriteOutcome {
    Written { final_path: PathBuf, total_bytes: u64 },
    Cancelled,
}

/// Stream a standard Sony DSF reader bit-exactly into `part_path`, append `id3_chunk`,
/// patch `[12..20]` (`total_file_size` LE) and `[20..28]` (`metadata_offset` LE), flush,
/// close handle, and atomically rename `part_path` -> `final_path`.
#[allow(clippy::too_many_arguments)]
fn write_dsf_stream_with_id3<R, F>(
    reader: &mut R,
    part_path: &Path,
    final_path: &Path,
    id3_chunk: &[u8],
    track_no: u32,
    control: &SacdExportControl,
    buf: &mut [u8],
    on_chunk_progress: F,
) -> AppResult<TrackWriteOutcome>
where
    R: Read + Seek,
    F: Fn(u64, u64),
{
    let expected_stream_bytes = match reader.seek(SeekFrom::End(0)) {
        Ok(len) => {
            reader.seek(SeekFrom::Start(0))?;
            len
        }
        Err(_) => {
            let _ = reader.seek(SeekFrom::Start(0));
            0
        }
    };

    // Keep `out_file` scoped inside this closure so the OS handle is guaranteed closed
    // before calling `fs::remove_file` or `fs::rename` (required on Windows).
    let write_res: AppResult<Option<u64>> = (|| {
        let mut out_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(part_path)
            .map_err(|err| {
                AppError::Io(format!(
                    "无法创建临时 DSF 输出文件 {}: {err}",
                    part_path.display()
                ))
            })?;

        let mut dsd_bytes_written: u64 = 0;
        let mut magic = [0u8; 4];
        let mut magic_filled: usize = 0;
        let mut last_emit = Instant::now();

        loop {
            if control.is_cancelled() {
                return Ok(None);
            }

            let read_n = match reader.read(buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(AppError::Io(format!(
                        "读取 SACD 音轨 {track_no} 虚拟 DSF 流失败: {err}"
                    )));
                }
            };

            if magic_filled < 4 {
                let take = (4 - magic_filled).min(read_n);
                magic[magic_filled..magic_filled + take].copy_from_slice(&buf[..take]);
                magic_filled += take;
            }

            out_file.write_all(&buf[..read_n]).map_err(|err| {
                AppError::Io(format!(
                    "写入临时 DSF 文件失败 {}: {err}",
                    part_path.display()
                ))
            })?;

            dsd_bytes_written = dsd_bytes_written
                .checked_add(read_n as u64)
                .ok_or_else(|| AppError::Io("DSF 写入字节计数溢出".to_string()))?;

            if expected_stream_bytes > 0 && last_emit.elapsed() >= INTRA_TRACK_PROGRESS_INTERVAL {
                on_chunk_progress(dsd_bytes_written, expected_stream_bytes);
                last_emit = Instant::now();
            }
        }

        if control.is_cancelled() {
            return Ok(None);
        }

        if dsd_bytes_written < DSF_HEADER_SIZE || &magic != b"DSD " {
            return Err(AppError::Parse(format!(
                "SACD 音轨 {track_no} 生成的 DSF 流头无效（仅 {dsd_bytes_written} 字节）"
            )));
        }

        // Record exact byte offset where the ID3v2.3 metadata chunk begins.
        let metadata_offset = dsd_bytes_written;
        out_file.write_all(id3_chunk).map_err(|err| {
            AppError::Io(format!(
                "写入 DSF ID3v2.3 标签块失败 {}: {err}",
                part_path.display()
            ))
        })?;

        let total_file_size = metadata_offset
            .checked_add(id3_chunk.len() as u64)
            .ok_or_else(|| AppError::Io("DSF 文件总大小溢出".to_string()))?;

        // Patch Sony DSF "DSD " chunk offsets:
        // [12..20] = total_file_size (u64 LE)
        // [20..28] = metadata_offset (u64 LE)
        out_file
            .seek(SeekFrom::Start(DSF_TOTAL_SIZE_OFFSET))
            .map_err(|err| {
                AppError::Io(format!(
                    "回溯定位 DSF 文件头失败 {}: {err}",
                    part_path.display()
                ))
            })?;

        let mut header_patch = [0u8; 16];
        header_patch[0..8].copy_from_slice(&total_file_size.to_le_bytes());
        header_patch[8..16].copy_from_slice(&metadata_offset.to_le_bytes());
        out_file.write_all(&header_patch).map_err(|err| {
            AppError::Io(format!(
                "更新 DSF 文件头指针失败 {}: {err}",
                part_path.display()
            ))
        })?;

        out_file.flush().map_err(|err| {
            AppError::Io(format!(
                "刷新 DSF 输出缓冲失败 {}: {err}",
                part_path.display()
            ))
        })?;
        let _ = out_file.sync_data();

        Ok(Some(total_file_size))
    })();

    let total_file_size = match write_res {
        Ok(Some(size)) => size,
        Ok(None) => {
            let _ = fs::remove_file(part_path);
            return Ok(TrackWriteOutcome::Cancelled);
        }
        Err(err) => {
            let _ = fs::remove_file(part_path);
            return Err(err);
        }
    };

    if control.is_cancelled() {
        let _ = fs::remove_file(part_path);
        return Ok(TrackWriteOutcome::Cancelled);
    }

    if let Err(err) = fs::rename(part_path, final_path) {
        let mut renamed_after_perm_fix = false;
        if err.kind() == ErrorKind::PermissionDenied && final_path.exists() {
            if let Ok(meta) = fs::metadata(final_path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    if fs::set_permissions(final_path, perms).is_ok()
                        && fs::rename(part_path, final_path).is_ok()
                    {
                        renamed_after_perm_fix = true;
                    }
                }
            }
        }
        if !renamed_after_perm_fix {
            let _ = fs::remove_file(part_path);
            return Err(AppError::Io(format!(
                "重命名 DSF 文件失败 {} -> {}: {err}",
                part_path.display(),
                final_path.display()
            )));
        }
    }

    Ok(TrackWriteOutcome::Written {
        final_path: final_path.to_path_buf(),
        total_bytes: total_file_size,
    })
}

/// Extract selected (or all) stereo DSD tracks from an uncompressed SACD `.iso` image into
/// standalone bit-exact Sony `.dsf` files with appended ID3v2.3 Unicode metadata chunks.
///
/// Guarantees:
/// - Source `.iso` file is strictly opened read-only and never modified.
/// - Zero EQ/DSP/PCM conversion; DSD payload bytes are preserved 100% bit-exact.
/// - Rejects DST-compressed SACD ISOs cleanly with `AppError::InvalidInput`.
/// - Supports cooperative cancellation via `control` between chunks and tracks, removing
///   any incomplete `.dsf.part` file cleanly.
pub fn extract_sacd_iso_to_dsf<F>(
    iso_path: &Path,
    output_dir: Option<&Path>,
    track_numbers: Option<&[u32]>,
    control: &SacdExportControl,
    on_progress: F,
) -> AppResult<SacdExportResult>
where
    F: Fn(SacdExportProgressEvent),
{
    if !iso_path.is_file() {
        return Err(AppError::NotFound(format!(
            "未找到 SACD ISO 文件: {}",
            iso_path.display()
        )));
    }

    let info = inspect_sacd_iso(iso_path)?;
    if info.is_dst_compressed {
        return Err(AppError::InvalidInput(
            "该 SACD ISO 采用 DST 无损压缩编码，暂不支持直接提取 DSF，请使用未压缩 DSD 源盘"
                .to_string(),
        ));
    }

    if info.tracks.is_empty() {
        return Err(AppError::InvalidInput(
            "SACD ISO 中未发现可提取的立体声 DSD 音轨".to_string(),
        ));
    }

    let selected_tracks = select_tracks(&info, track_numbers)?;
    let target_dir = resolve_output_dir(iso_path, &info, output_dir);
    let iso_path_str = iso_path.to_string_lossy().to_string();
    let output_dir_str = target_dir.to_string_lossy().to_string();
    let tracks_total = selected_tracks.len() as u32;

    if control.is_cancelled() {
        on_progress(SacdExportProgressEvent {
            running: false,
            iso_path: iso_path_str.clone(),
            current_track: String::new(),
            tracks_done: 0,
            tracks_total,
            progress: 0.0,
            cancelled: true,
            message: format!("已取消提取（已完成 0/{tracks_total} 首）"),
        });
        return Ok(SacdExportResult {
            iso_path: iso_path_str,
            output_dir: output_dir_str,
            files_written: Vec::new(),
            tracks_exported: 0,
            bytes_written: 0,
            cancelled: true,
        });
    }

    let created_target_dir = !target_dir.exists();
    fs::create_dir_all(&target_dir).map_err(|err| {
        AppError::Io(format!(
            "无法创建 SACD DSF 输出目录 {}: {err}",
            target_dir.display()
        ))
    })?;

    copy_companion_cover(iso_path, &target_dir);

    let iso_stem = iso_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("SACD Album")
        .to_string();
    let album_title = if !info.album_title.trim().is_empty() {
        info.album_title.trim().to_string()
    } else {
        iso_stem
    };
    let album_artist = info.artist.trim().to_string();

    let disc_total_tracks = info.tracks.len() as u32;

    on_progress(SacdExportProgressEvent {
        running: true,
        iso_path: iso_path_str.clone(),
        current_track: String::new(),
        tracks_done: 0,
        tracks_total,
        progress: 0.0,
        cancelled: false,
        message: format!("开始提取 {tracks_total} 首无损 DSD 音轨..."),
    });

    let mut files_written: Vec<String> = Vec::with_capacity(selected_tracks.len());
    let mut tracks_exported: u32 = 0;
    let mut bytes_written: u64 = 0;
    let mut cancelled = false;
    let mut stream_buf = vec![DSD_SILENCE_LSB; STREAM_CHUNK_BYTES];

    for (idx, track) in selected_tracks.iter().enumerate() {
        let track_idx = idx as u32;
        if control.is_cancelled() {
            cancelled = true;
            break;
        }

        let fallback_title = format!("Track {:02}", track.track_no);
        let track_title = if track.title.trim().is_empty() {
            fallback_title.clone()
        } else {
            track.title.trim().to_string()
        };
        let track_artist = if !track.artist.trim().is_empty() {
            track.artist.trim()
        } else {
            album_artist.as_str()
        };

        let safe_title = sanitize_fs_component(&track_title, &fallback_title);
        let track_label = format!("{:02} - {track_title}", track.track_no);
        let final_path = target_dir.join(format!("{:02} - {safe_title}.dsf", track.track_no));
        let part_path = target_dir.join(format!("{:02} - {safe_title}.dsf.part", track.track_no));

        let base_progress = (track_idx as f64) / (tracks_total as f64);
        on_progress(SacdExportProgressEvent {
            running: true,
            iso_path: iso_path_str.clone(),
            current_track: track_label.clone(),
            tracks_done: track_idx,
            tracks_total,
            progress: base_progress.clamp(0.0, 1.0),
            cancelled: false,
            message: format!(
                "正在提取 ({}/{}) {}",
                track_idx + 1,
                tracks_total,
                track_title
            ),
        });

        if control.is_cancelled() {
            cancelled = true;
            break;
        }

        let mut reader = match SacdVirtualDsfReader::open(iso_path, track.track_no) {
            Ok(reader) => reader,
            Err(err) => {
                on_progress(SacdExportProgressEvent {
                    running: false,
                    iso_path: iso_path_str,
                    current_track: track_label,
                    tracks_done: tracks_exported,
                    tracks_total,
                    progress: ((tracks_exported as f64) / (tracks_total as f64)).clamp(0.0, 1.0),
                    cancelled: false,
                    message: format!("提取失败: {err}"),
                });
                return Err(err);
            }
        };

        let id3_chunk = build_id3v23_chunk(
            &track_title,
            track_artist,
            &album_title,
            track.track_no,
            disc_total_tracks,
        );

        let outcome = match write_dsf_stream_with_id3(
            &mut reader,
            &part_path,
            &final_path,
            &id3_chunk,
            track.track_no,
            control,
            &mut stream_buf,
            |dsd_done, dsd_expected| {
                if dsd_expected > 0 {
                    let frac = ((dsd_done as f64) / (dsd_expected as f64)).clamp(0.0, 0.99);
                    let overall = ((track_idx as f64) + frac) / (tracks_total as f64);
                    on_progress(SacdExportProgressEvent {
                        running: true,
                        iso_path: iso_path_str.clone(),
                        current_track: track_label.clone(),
                        tracks_done: track_idx,
                        tracks_total,
                        progress: overall.clamp(0.0, 1.0),
                        cancelled: false,
                        message: format!(
                            "正在提取 ({}/{}) {}",
                            track_idx + 1,
                            tracks_total,
                            track_title
                        ),
                    });
                }
            },
        ) {
            Ok(outcome) => outcome,
            Err(err) => {
                on_progress(SacdExportProgressEvent {
                    running: false,
                    iso_path: iso_path_str,
                    current_track: track_label,
                    tracks_done: tracks_exported,
                    tracks_total,
                    progress: ((tracks_exported as f64) / (tracks_total as f64)).clamp(0.0, 1.0),
                    cancelled: false,
                    message: format!("提取失败: {err}"),
                });
                return Err(err);
            }
        };

        match outcome {
            TrackWriteOutcome::Written {
                final_path,
                total_bytes,
            } => {
                tracks_exported += 1;
                bytes_written = bytes_written.saturating_add(total_bytes);
                files_written.push(final_path.to_string_lossy().to_string());

                let done_progress = (tracks_exported as f64) / (tracks_total as f64);
                on_progress(SacdExportProgressEvent {
                    running: true,
                    iso_path: iso_path_str.clone(),
                    current_track: track_label,
                    tracks_done: tracks_exported,
                    tracks_total,
                    progress: done_progress.clamp(0.0, 1.0),
                    cancelled: false,
                    message: format!(
                        "已完成 ({tracks_exported}/{tracks_total}) {track_title}"
                    ),
                });
            }
            TrackWriteOutcome::Cancelled => {
                cancelled = true;
                break;
            }
        }
    }

    if cancelled && tracks_exported == 0 && created_target_dir {
        let _ = fs::remove_dir(&target_dir);
    }

    let final_progress = if cancelled {
        ((tracks_exported as f64) / (tracks_total as f64)).clamp(0.0, 1.0)
    } else {
        1.0
    };

    let final_message = if cancelled {
        format!("已取消提取（已完成 {tracks_exported}/{tracks_total} 首）")
    } else {
        format!("已完成提取 {tracks_exported}/{tracks_total} 首无损 DSF 音轨")
    };

    on_progress(SacdExportProgressEvent {
        running: false,
        iso_path: iso_path_str.clone(),
        current_track: String::new(),
        tracks_done: tracks_exported,
        tracks_total,
        progress: final_progress,
        cancelled,
        message: final_message,
    });

    Ok(SacdExportResult {
        iso_path: iso_path_str,
        output_dir: output_dir_str,
        files_written,
        tracks_exported,
        bytes_written,
        cancelled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::TempDir;

    fn decode_synchsafe_u32(bytes: [u8; 4]) -> u32 {
        assert!(bytes.iter().all(|&b| b < 0x80), "non-synchsafe byte found");
        ((bytes[0] as u32) << 21)
            | ((bytes[1] as u32) << 14)
            | ((bytes[2] as u32) << 7)
            | (bytes[3] as u32)
    }

    fn build_synthetic_dsf_stream(dsd_payload: &[u8]) -> Vec<u8> {
        let data_chunk_size = 12u64 + (dsd_payload.len() as u64);
        let total_file_size = 28u64 + 52u64 + data_chunk_size;
        let sample_count = (dsd_payload.len() as u64 / 2) * 8;

        let mut out = Vec::with_capacity(total_file_size as usize);
        // 28B "DSD " chunk
        out.extend_from_slice(b"DSD ");
        out.extend_from_slice(&28u64.to_le_bytes());
        out.extend_from_slice(&total_file_size.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes()); // metadata_pointer initially 0

        // 52B "fmt " chunk
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&52u64.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // format version
        out.extend_from_slice(&0u32.to_le_bytes()); // format id (DSD raw)
        out.extend_from_slice(&2u32.to_le_bytes()); // channel_type (stereo)
        out.extend_from_slice(&2u32.to_le_bytes()); // channel_num
        out.extend_from_slice(&2_822_400u32.to_le_bytes()); // DSD64 sample rate
        out.extend_from_slice(&1u32.to_le_bytes()); // bits_per_sample
        out.extend_from_slice(&sample_count.to_le_bytes());
        out.extend_from_slice(&4096u32.to_le_bytes()); // block_size_per_channel
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved

        // 12B "data" chunk + payload
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_chunk_size.to_le_bytes());
        out.extend_from_slice(dsd_payload);
        out
    }

    #[test]
    fn id3v23_chunk_encodes_synchsafe_header_and_utf16le_bom_cjk_frames() {
        let title = "月光奏鸣曲 · 第一乐章 (Moonlight Sonata)";
        let artist = "贝多芬 / Wilhelm Kempff";
        let album = "SACD 典藏母带 · 24K Gold Reference";
        let chunk = build_id3v23_chunk(title, artist, album, 3, 12);

        assert!(chunk.len() > 138, "tag should exceed 128 bytes to exercise synchsafe");
        assert_eq!(&chunk[0..3], b"ID3");
        assert_eq!(&chunk[3..5], &[0x03, 0x00]);
        assert_eq!(chunk[5], 0x00);

        let body_size = decode_synchsafe_u32([chunk[6], chunk[7], chunk[8], chunk[9]]) as usize;
        assert_eq!(body_size, chunk.len() - 10);

        let mut pos = 10usize;
        let mut parsed: Vec<(String, String)> = Vec::new();
        while pos + 10 <= chunk.len() {
            let id = String::from_utf8(chunk[pos..pos + 4].to_vec()).unwrap();
            let frame_len = u32::from_be_bytes([
                chunk[pos + 4],
                chunk[pos + 5],
                chunk[pos + 6],
                chunk[pos + 7],
            ]) as usize;
            assert_eq!(&chunk[pos + 8..pos + 10], &[0x00, 0x00]);

            let body = &chunk[pos + 10..pos + 10 + frame_len];
            assert_eq!(&body[0..3], &[0x01, 0xFF, 0xFE]);
            let units: Vec<u16> = body[3..]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let text = String::from_utf16(&units).unwrap();
            parsed.push((id, text));
            pos += 10 + frame_len;
        }

        assert_eq!(pos, chunk.len());
        assert_eq!(
            parsed,
            vec![
                ("TIT2".to_string(), title.to_string()),
                ("TPE1".to_string(), artist.to_string()),
                ("TALB".to_string(), album.to_string()),
                ("TRCK".to_string(), "3/12".to_string()),
            ]
        );
    }

    #[test]
    fn dsf_stream_writer_preserves_dsd_bit_exact_and_patches_header_for_lofty() {
        let tmp = TempDir::new().unwrap();
        let part_path = tmp.path().join("01 - 月光.dsf.part");
        let final_path = tmp.path().join("01 - 月光.dsf");

        let mut dsd_payload = vec![0u8; 8192];
        for (i, byte) in dsd_payload.iter_mut().enumerate() {
            *byte = ((i.wrapping_mul(37)) ^ 0xA5) as u8;
        }
        let raw_dsf = build_synthetic_dsf_stream(&dsd_payload);
        let id3 = build_id3v23_chunk("月光", "德彪西", "经典 SACD", 1, 8);
        let control = SacdExportControl::new();
        let mut buf = vec![0u8; 4096];
        let mut cursor = Cursor::new(raw_dsf.clone());

        let outcome = write_dsf_stream_with_id3(
            &mut cursor,
            &part_path,
            &final_path,
            &id3,
            1,
            &control,
            &mut buf,
            |_, _| {},
        )
        .unwrap();

        match outcome {
            TrackWriteOutcome::Written {
                final_path: written_path,
                total_bytes,
            } => {
                assert_eq!(written_path, final_path);
                assert_eq!(total_bytes, (raw_dsf.len() + id3.len()) as u64);
            }
            TrackWriteOutcome::Cancelled => panic!("unexpected cancellation"),
        }

        assert!(!part_path.exists());
        assert!(final_path.exists());

        let written = fs::read(&final_path).unwrap();
        assert_eq!(written.len(), raw_dsf.len() + id3.len());
        // Bytes 0..12 ("DSD " + 28) untouched.
        assert_eq!(&written[0..12], &raw_dsf[0..12]);
        // Bytes 12..20 patched to total file size (u64 LE).
        let patched_total = u64::from_le_bytes(written[12..20].try_into().unwrap());
        assert_eq!(patched_total, written.len() as u64);
        // Bytes 20..28 patched to metadata_offset (u64 LE).
        let patched_meta = u64::from_le_bytes(written[20..28].try_into().unwrap());
        assert_eq!(patched_meta, raw_dsf.len() as u64);
        // Bytes 28..metadata_offset (fmt + data + raw 1-bit DSD) 100% bit-exact.
        assert_eq!(&written[28..raw_dsf.len()], &raw_dsf[28..]);
        // Appended ID3v2.3 trailer matches verbatim.
        assert_eq!(&written[raw_dsf.len()..], &id3[..]);

        // Verify HiResDesk's own DSF header + lofty ID3v2 reader round-trip cleanly.
        let hdr = crate::audio::scanner::parse_dsf_header(&final_path)
            .expect("parse_dsf_header should accept exported DSF");
        assert_eq!(hdr.format, "DSD64");
        assert_eq!(hdr.sample_rate, 2_822_400);
        assert_eq!(hdr.bit_depth, 1);
        assert_eq!(hdr.channels, 2);

        let tags = crate::dap::tags::read_dsf_id3_tags(&final_path, false)
            .expect("lofty should parse appended ID3v2.3 chunk");
        assert_eq!(tags.title.as_deref(), Some("月光"));
        assert_eq!(tags.artist.as_deref(), Some("德彪西"));
        assert_eq!(tags.album.as_deref(), Some("经典 SACD"));
        assert_eq!(tags.track_no, Some(1));
    }

    #[test]
    fn cancelled_export_cleans_up_partial_file_and_control_resets() {
        let tmp = TempDir::new().unwrap();
        let part_path = tmp.path().join("02 - Test.dsf.part");
        let final_path = tmp.path().join("02 - Test.dsf");

        let raw_dsf = build_synthetic_dsf_stream(&vec![0x69u8; 8192]);
        let id3 = build_id3v23_chunk("Test", "Artist", "Album", 2, 4);
        let control = SacdExportControl::default();
        let control_clone = control.clone();
        control_clone.cancel();
        assert!(control.is_cancelled());

        let mut buf = vec![0u8; 1024];
        let mut cursor = Cursor::new(raw_dsf);
        let outcome = write_dsf_stream_with_id3(
            &mut cursor,
            &part_path,
            &final_path,
            &id3,
            2,
            &control,
            &mut buf,
            |_, _| {},
        )
        .unwrap();

        assert!(matches!(outcome, TrackWriteOutcome::Cancelled));
        assert!(!part_path.exists());
        assert!(!final_path.exists());

        control.reset();
        assert!(!control.is_cancelled());
    }

    #[test]
    fn mid_stream_cancel_preserves_existing_destination_and_leaves_no_part_file() {
        struct CancellingReader {
            inner: Cursor<Vec<u8>>,
            control: SacdExportControl,
            calls: usize,
        }

        impl Read for CancellingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.calls += 1;
                let chunk = buf.len().min(256);
                let n = self.inner.read(&mut buf[..chunk])?;
                if self.calls >= 2 {
                    self.control.cancel();
                }
                Ok(n)
            }
        }

        impl Seek for CancellingReader {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.inner.seek(pos)
            }
        }

        let tmp = TempDir::new().unwrap();
        let part_path = tmp.path().join("01 - Existing.dsf.part");
        let final_path = tmp.path().join("01 - Existing.dsf");
        fs::write(&final_path, b"ORIGINAL_INTACT_DSF").unwrap();

        let raw_dsf = build_synthetic_dsf_stream(&vec![DSD_SILENCE_LSB; 8192]);
        let id3 = build_id3v23_chunk("Existing", "Artist", "Album", 1, 1);
        let control = SacdExportControl::new();
        let mut reader = CancellingReader {
            inner: Cursor::new(raw_dsf),
            control: control.clone(),
            calls: 0,
        };
        let mut buf = vec![DSD_SILENCE_LSB; 1024];

        let outcome = write_dsf_stream_with_id3(
            &mut reader,
            &part_path,
            &final_path,
            &id3,
            1,
            &control,
            &mut buf,
            |_, _| {},
        )
        .unwrap();

        assert!(matches!(outcome, TrackWriteOutcome::Cancelled));
        assert!(!part_path.exists(), "temporary .part file must be rolled back");
        assert_eq!(
            fs::read(&final_path).unwrap(),
            b"ORIGINAL_INTACT_DSF",
            "existing destination DSF must remain 100% untouched on mid-stream cancel"
        );
    }

    #[test]
    fn sanitize_and_cover_copy_handle_windows_edge_cases() {
        assert_eq!(
            sanitize_fs_component("Symphony No. 9: Allegro / Presto?...", "Fallback"),
            "Symphony No. 9 Allegro Presto"
        );
        assert_eq!(sanitize_fs_component("CON", "Fallback"), "CON_");
        assert_eq!(sanitize_fs_component("   ...  ", "Track 01"), "Track 01");
        assert_eq!(sanitize_fs_component("交響曲第9番", "Track 01"), "交響曲第9番");

        let tmp = TempDir::new().unwrap();
        let iso_path = tmp.path().join("album.iso");
        fs::write(&iso_path, b"dummy").unwrap();
        fs::write(tmp.path().join("folder.jpg"), b"folder-img").unwrap();
        fs::write(tmp.path().join("cover.jpg"), b"cover-img").unwrap();

        let out_dir = tmp.path().join("out");
        fs::create_dir_all(&out_dir).unwrap();
        copy_companion_cover(&iso_path, &out_dir);

        assert_eq!(fs::read(out_dir.join("cover.jpg")).unwrap(), b"cover-img");
        assert!(!out_dir.join("folder.jpg").exists());
    }
}
