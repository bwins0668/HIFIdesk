//! Bit-exact lossless physical CD-DA optical ripper and Hi-Res Data-Disc importer.
//!
//! Redline #0 guarantee:
//! - 100% bit-exact 16-bit / 44.1 kHz Red Book PCM extraction for Audio CDs and verbatim
//!   256 KiB chunked stream copy for Hi-Res Data Optical Discs (`FLAC / WAV / AIFF / DSF / DFF`).
//! - ZERO EQ, ZERO DSP, ZERO normalization, ZERO dithering, ZERO ReplayGain modification.
//! - Optional Secure Double-Read mode verifies every 26-sector CD-DA burst with table-driven
//!   IEEE 802.3 CRC-32 (`crc32_fast`) and falls back to sector-by-sector 3-pass majority/CRC
//!   recovery whenever transient optical jitter is detected.
//! - Writes atomically via `.part` temporary files and cleans up incomplete `.part` files on
//!   cancellation or I/O error.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::{AppError, AppResult};
use crate::optical::cdda_stream::build_cdda_wav_header;
use crate::optical::win_ioctl::{
    read_cdda_sectors_raw, OpticalDriveReadSession, CDDA_FRAMES_PER_SEC, CDDA_SECTOR_BYTES,
};

/// Tauri event channel name emitted during physical optical disc ripping / import.
pub const OPTICAL_RIP_PROGRESS_EVENT: &str = "optical:rip-progress";

/// Maximum sectors per `IOCTL_CDROM_RAW_READ` burst (`26 * 2352 = 61,152` bytes < 64 KiB SPTI cap).
const CDDA_BURST_SECTORS: u32 = 26;

/// Sequential copy chunk size (`256 KiB`) for Hi-Res Data-Disc track importing.
const DATA_DISC_COPY_CHUNK_BYTES: usize = 256 * 1024;

/// Write buffer capacity (`256 KiB`) for `.wav.part` output streams.
const WAV_WRITER_BUF_BYTES: usize = 256 * 1024;

/// Red Book 1x reference data rate in bytes/sec (`75 sectors/s * 2352 B = 176,400.0 B/s`).
const RED_BOOK_1X_BYTES_PER_SEC: f64 =
    (CDDA_SECTOR_BYTES as f64) * (CDDA_FRAMES_PER_SEC as f64);

/// Minimum interval between intra-track progress event emissions to prevent IPC flooding.
const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(80);

/// Maximum sanitized filename component character length to stay safely within Windows path limits.
const MAX_FILENAME_COMPONENT_CHARS: usize = 110;

fn default_true() -> bool {
    true
}

// ============================================================================
// Public Contract DTOs & Cooperative Cancellation Token
// ============================================================================

/// Frontend IPC request payload to rip selected (or all) tracks from an optical disc.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalRipRequest {
    pub drive_letter: Option<String>,
    pub track_numbers: Option<Vec<u32>>,
    pub target_root_dir: Option<String>,
    #[serde(default = "default_true")]
    pub secure_double_read: bool,
    #[serde(default)]
    pub sync_to_dap: bool,
}

impl Default for OpticalRipRequest {
    fn default() -> Self {
        Self {
            drive_letter: None,
            track_numbers: None,
            target_root_dir: None,
            secure_double_read: true,
            sync_to_dap: false,
        }
    }
}

/// Real-time telemetry payload emitted on [`OPTICAL_RIP_PROGRESS_EVENT`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalRipProgressEvent {
    pub running: bool,
    pub disc_id: String,
    pub current_track_no: u32,
    pub current_track_title: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub speed_multiplier: f64,
    pub verified_sectors: u64,
    pub retried_sectors: u32,
    pub cancelled: bool,
    pub message: String,
}

/// Final summary returned when an optical rip / data-disc import finishes or is cancelled.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalRipResult {
    pub disc_id: String,
    pub output_dir: String,
    pub tracks_ripped: u32,
    pub bytes_written: u64,
    pub retried_sectors: u32,
    pub imported_album_id: Option<String>,
    pub cancelled: bool,
    pub message: String,
}

/// Thread-safe cooperative cancellation token shared between `OpticalService` and the rip worker.
#[derive(Debug, Clone, Default)]
pub struct OpticalRipCancelToken(Arc<AtomicBool>);

impl OpticalRipCancelToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Per-track execution descriptor inside an [`OpticalRipJob`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalRipJobTrack {
    pub track_no: u32,
    pub disc_no: u32,
    pub title: String,
    pub artist: String,
    pub isrc: Option<String>,
    pub is_cdda: bool,
    pub start_lba: u32,
    pub sector_count: u32,
    pub channels: u16,
    pub source_file_path: Option<String>,
    pub format: String,
}

/// Complete disc ripping / data-disc import job prepared by `OpticalService`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalRipJob {
    pub disc_id: String,
    pub drive_letter: String,
    pub album_title: String,
    pub artist: String,
    pub year: Option<String>,
    pub cover_path: Option<String>,
    pub target_root_dir: PathBuf,
    pub secure_double_read: bool,
    pub tracks: Vec<OpticalRipJobTrack>,
}

// ============================================================================
// Pure-Rust IEEE 802.3 CRC-32 & Windows Filename Sanitization
// ============================================================================

const CRC32_IEEE_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Table-driven IEEE 802.3 CRC-32 checksum used for bit-exact double-read sector verification.
#[inline]
pub fn crc32_fast(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_IEEE_TABLE[idx];
    }
    !crc
}

fn is_windows_reserved_device_name(candidate: &str) -> bool {
    let stem = candidate
        .split('.')
        .next()
        .unwrap_or(candidate)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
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

/// Sanitize a raw metadata string into a valid Windows filename or directory component.
///
/// Strips `<>:"/\|?*` and control characters (`0x00..=0x1F`, `0x7F`), collapses consecutive
/// whitespace, removes trailing dots and spaces, guards reserved Win32 DOS device names,
/// caps length safely, and falls back to `"Unknown"` if empty.
pub fn sanitize_windows_filename(raw: &str) -> String {
    let mut buf = String::with_capacity(raw.len());
    let mut prev_space = false;

    for ch in raw.chars() {
        if matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\x7f'
        ) {
            continue;
        }
        if (ch as u32) < 0x20 {
            if matches!(ch, '\t' | '\n' | '\r') && !prev_space && !buf.is_empty() {
                buf.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !buf.is_empty() {
                buf.push(' ');
                prev_space = true;
            }
        } else {
            buf.push(ch);
            prev_space = false;
        }
    }

    let trimmed = buf
        .trim_start()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());

    let capped: String = trimmed.chars().take(MAX_FILENAME_COMPONENT_CHARS).collect();
    let cleaned = capped
        .trim_start()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());

    if cleaned.is_empty() {
        return "Unknown".to_string();
    }

    if is_windows_reserved_device_name(cleaned) {
        format!("_{cleaned}")
    } else {
        cleaned.to_string()
    }
}

/// Exact public contract identifier alias for [`sanitize_windows_filename`].
#[allow(non_snake_case)]
#[inline]
pub fn sanitize_Windows_filename(raw: &str) -> String {
    sanitize_windows_filename(raw)
}

/// Build the sanitized target album folder name `{artist} - {album_title} [CD-DA]`
/// (or `{artist} - {album_title} [Optical Import]` for Data Discs).
pub fn build_optical_rip_folder_name(
    artist: &str,
    album_title: &str,
    is_cdda_disc: bool,
) -> String {
    let artist_fallback = if artist.trim().is_empty() {
        "Unknown Artist"
    } else {
        artist.trim()
    };
    let album_fallback = if album_title.trim().is_empty() {
        if is_cdda_disc {
            "Audio CD"
        } else {
            "Optical Disc"
        }
    } else {
        album_title.trim()
    };

    let safe_artist = sanitize_Windows_filename(artist_fallback);
    let safe_album = sanitize_Windows_filename(album_fallback);
    let tag = if is_cdda_disc {
        "[CD-DA]"
    } else {
        "[Optical Import]"
    };
    format!("{safe_artist} - {safe_album} {tag}")
}

// ============================================================================
// Core Blocking Optical Rip & Data-Disc Import Engine
// ============================================================================

/// Execute a full or partial optical disc rip / Data-Disc lossless copy on a blocking worker thread.
///
/// Callers (`OpticalService`) may hold a `WatcherPauseGuard` around this call so background
/// library polling waits until the entire album folder and tags are finalized.
pub fn execute_optical_rip_blocking<F>(
    job: OpticalRipJob,
    cancel: &OpticalRipCancelToken,
    on_progress: F,
) -> AppResult<OpticalRipResult>
where
    F: Fn(OpticalRipProgressEvent),
{
    // Reuse a persistent RAII Win32 `OpticalDriveReadSession` across sequential CD-DA bursts
    // when ripping Audio CDs on Windows; `HandleGuard::drop` guarantees `CloseHandle` on cancel,
    // mid-rip disc eject, completion, or panic unwind.
    let persistent_session = if job.tracks.iter().any(|t| t.is_cdda) {
        OpticalDriveReadSession::open(&job.drive_letter).ok()
    } else {
        None
    };

    execute_optical_rip_with_reader(
        job,
        cancel,
        move |drive_letter, start_lba, sector_count| {
            if let Some(ref session) = persistent_session {
                session.read_sectors(start_lba, sector_count)
            } else {
                read_cdda_sectors_raw(drive_letter, start_lba, sector_count)
            }
        },
        on_progress,
    )
}

/// Execute an [`OpticalRipJob`] using an injectable raw CD-DA sector reader
/// `fn(drive_letter, start_lba, sector_count) -> AppResult<Vec<u8>>`.
pub fn execute_optical_rip_with_reader<R, F>(
    job: OpticalRipJob,
    cancel: &OpticalRipCancelToken,
    sector_reader: R,
    on_progress: F,
) -> AppResult<OpticalRipResult>
where
    R: Fn(&str, u32, u32) -> AppResult<Vec<u8>>,
    F: Fn(OpticalRipProgressEvent),
{
    if job.tracks.is_empty() {
        return Err(AppError::InvalidInput(
            "未选择任何要抓轨的光盘曲目".to_string(),
        ));
    }
    if job.target_root_dir.as_os_str().is_empty() {
        return Err(AppError::InvalidInput(
            "光盘抓轨保存目录不能为空".to_string(),
        ));
    }

    let is_cdda_disc = job.tracks.iter().any(|t| t.is_cdda);
    let album_folder_name =
        build_optical_rip_folder_name(&job.artist, &job.album_title, is_cdda_disc);
    let output_dir = job.target_root_dir.join(album_folder_name);
    let output_dir_str = output_dir.to_string_lossy().into_owned();
    let tracks_total = job.tracks.len() as u32;

    if cancel.is_cancelled() {
        let msg = "光盘无损抓轨已取消".to_string();
        on_progress(OpticalRipProgressEvent {
            running: false,
            disc_id: job.disc_id.clone(),
            current_track_no: 0,
            current_track_title: String::new(),
            tracks_done: 0,
            tracks_total,
            progress: 0.0,
            speed_multiplier: 0.0,
            verified_sectors: 0,
            retried_sectors: 0,
            cancelled: true,
            message: msg.clone(),
        });
        return Ok(OpticalRipResult {
            disc_id: job.disc_id,
            output_dir: output_dir_str,
            tracks_ripped: 0,
            bytes_written: 0,
            retried_sectors: 0,
            imported_album_id: None,
            cancelled: true,
            message: msg,
        });
    }

    let created_new_output_dir = !output_dir.exists();
    fs::create_dir_all(&output_dir).map_err(|e| {
        AppError::Io(format!(
            "无法创建光盘抓轨输出目录 '{}': {e}",
            output_dir.display()
        ))
    })?;

    let mut orphan_guard = OrphanOutputDirGuard::new(output_dir.clone(), created_new_output_dir);

    // Copy cached/disc cover art into `<output_dir>/cover.<ext>` cleanly without overwriting
    // pre-existing user files; tracked so pre-track-1 cancel/error removes only what we created.
    if let Some(ref raw_cover) = job.cover_path {
        let trimmed = raw_cover.trim();
        if !trimmed.is_empty() {
            let copied_cover_path = copy_cover_to_output_dir(Path::new(trimmed), &output_dir);
            orphan_guard.set_copied_cover(copied_cover_path);
        }
    }

    // Estimate per-track payload bytes for smooth linear progress across unequal track lengths.
    let mut seen_multi_image_sources: HashSet<String> = HashSet::new();
    let track_expected_bytes: Vec<u64> = job
        .tracks
        .iter()
        .map(|t| estimate_track_payload_bytes(t, &mut seen_multi_image_sources))
        .collect();
    let total_expected_bytes: u64 = track_expected_bytes.iter().copied().sum();

    let first_track = &job.tracks[0];
    let first_title = effective_track_title(first_track);
    on_progress(OpticalRipProgressEvent {
        running: true,
        disc_id: job.disc_id.clone(),
        current_track_no: first_track.track_no,
        current_track_title: first_title,
        tracks_done: 0,
        tracks_total,
        progress: 0.0,
        speed_multiplier: 0.0,
        verified_sectors: 0,
        retried_sectors: 0,
        cancelled: false,
        message: format!("准备无损抓轨 {tracks_total} 首光盘曲目..."),
    });

    let rip_started = Instant::now();
    let mut last_progress_emit = Instant::now()
        .checked_sub(PROGRESS_THROTTLE_INTERVAL)
        .unwrap_or_else(Instant::now);

    let mut used_filenames: HashSet<String> = HashSet::new();
    let mut copied_shared_sources: HashSet<String> = HashSet::new();
    let source_occurrence_counts = count_data_source_occurrences(&job.tracks);

    let mut tracks_ripped: u32 = 0;
    let mut total_bytes_written: u64 = 0;
    let mut total_io_bytes_processed: u64 = 0;
    let mut completed_expected_bytes: u64 = 0;
    let mut verified_sectors: u64 = 0;
    let mut retried_sectors: u32 = 0;

    for (idx, track) in job.tracks.iter().enumerate() {
        let track_title = effective_track_title(track);
        let track_artist = if track.artist.trim().is_empty() {
            job.artist.trim().to_string()
        } else {
            track.artist.trim().to_string()
        };

        if cancel.is_cancelled() {
            if tracks_ripped == 0 {
                orphan_guard.cleanup_now();
            }
            let pct = compute_progress_pct(
                completed_expected_bytes,
                0,
                total_expected_bytes,
                tracks_ripped,
                tracks_total,
            );
            let speed = compute_speed_multiplier(total_io_bytes_processed, rip_started.elapsed());
            let msg = format!("已停止光盘抓轨（已完成 {tracks_ripped}/{tracks_total} 首）");
            on_progress(OpticalRipProgressEvent {
                running: false,
                disc_id: job.disc_id.clone(),
                current_track_no: track.track_no,
                current_track_title: track_title,
                tracks_done: tracks_ripped,
                tracks_total,
                progress: pct,
                speed_multiplier: speed,
                verified_sectors,
                retried_sectors,
                cancelled: true,
                message: msg.clone(),
            });
            return Ok(OpticalRipResult {
                disc_id: job.disc_id,
                output_dir: output_dir_str,
                tracks_ripped,
                bytes_written: total_bytes_written,
                retried_sectors,
                imported_album_id: None,
                cancelled: true,
                message: msg,
            });
        }

        let start_pct = compute_progress_pct(
            completed_expected_bytes,
            0,
            total_expected_bytes,
            tracks_ripped,
            tracks_total,
        );
        let start_speed =
            compute_speed_multiplier(total_io_bytes_processed, rip_started.elapsed());
        on_progress(OpticalRipProgressEvent {
            running: true,
            disc_id: job.disc_id.clone(),
            current_track_no: track.track_no,
            current_track_title: track_title.clone(),
            tracks_done: tracks_ripped,
            tracks_total,
            progress: start_pct,
            speed_multiplier: start_speed,
            verified_sectors,
            retried_sectors,
            cancelled: false,
            message: format!(
                "正在抓轨 ({}/{}) {:02} - {}",
                idx + 1,
                tracks_total,
                track.track_no,
                track_title
            ),
        });

        let outcome = if track.is_cdda {
            rip_single_cdda_track(
                &job,
                track,
                &track_title,
                &track_artist,
                tracks_total,
                &output_dir,
                &mut used_filenames,
                cancel,
                &sector_reader,
                &mut verified_sectors,
                &mut retried_sectors,
                &mut total_io_bytes_processed,
                &mut last_progress_emit,
                rip_started,
                completed_expected_bytes,
                total_expected_bytes,
                tracks_ripped,
                &on_progress,
            )?
        } else {
            copy_single_data_disc_track(
                &job,
                track,
                &track_title,
                tracks_total,
                &output_dir,
                &mut used_filenames,
                &source_occurrence_counts,
                &mut copied_shared_sources,
                cancel,
                verified_sectors,
                retried_sectors,
                &mut total_io_bytes_processed,
                &mut last_progress_emit,
                rip_started,
                completed_expected_bytes,
                total_expected_bytes,
                tracks_ripped,
                &on_progress,
            )?
        };

        match outcome {
            TrackRipOutcome::Completed { bytes_written } => {
                orphan_guard.disarm();
                tracks_ripped = tracks_ripped.saturating_add(1);
                total_bytes_written = total_bytes_written.saturating_add(bytes_written);
                completed_expected_bytes =
                    completed_expected_bytes.saturating_add(track_expected_bytes[idx]);

                let done_pct = compute_progress_pct(
                    completed_expected_bytes,
                    0,
                    total_expected_bytes,
                    tracks_ripped,
                    tracks_total,
                );
                let speed =
                    compute_speed_multiplier(total_io_bytes_processed, rip_started.elapsed());
                on_progress(OpticalRipProgressEvent {
                    running: true,
                    disc_id: job.disc_id.clone(),
                    current_track_no: track.track_no,
                    current_track_title: track_title.clone(),
                    tracks_done: tracks_ripped,
                    tracks_total,
                    progress: done_pct,
                    speed_multiplier: speed,
                    verified_sectors,
                    retried_sectors,
                    cancelled: false,
                    message: format!(
                        "已完成 ({tracks_ripped}/{tracks_total}) {:02} - {track_title}",
                        track.track_no
                    ),
                });
                last_progress_emit = Instant::now();
            }
            TrackRipOutcome::Cancelled => {
                if tracks_ripped == 0 {
                    orphan_guard.cleanup_now();
                }
                let pct = compute_progress_pct(
                    completed_expected_bytes,
                    0,
                    total_expected_bytes,
                    tracks_ripped,
                    tracks_total,
                );
                let speed =
                    compute_speed_multiplier(total_io_bytes_processed, rip_started.elapsed());
                let msg = format!("已停止光盘抓轨（已完成 {tracks_ripped}/{tracks_total} 首）");
                on_progress(OpticalRipProgressEvent {
                    running: false,
                    disc_id: job.disc_id.clone(),
                    current_track_no: track.track_no,
                    current_track_title: track_title,
                    tracks_done: tracks_ripped,
                    tracks_total,
                    progress: pct,
                    speed_multiplier: speed,
                    verified_sectors,
                    retried_sectors,
                    cancelled: true,
                    message: msg.clone(),
                });
                return Ok(OpticalRipResult {
                    disc_id: job.disc_id,
                    output_dir: output_dir_str,
                    tracks_ripped,
                    bytes_written: total_bytes_written,
                    retried_sectors,
                    imported_album_id: None,
                    cancelled: true,
                    message: msg,
                });
            }
        }
    }

    let final_speed = compute_speed_multiplier(total_io_bytes_processed, rip_started.elapsed());
    let final_title = job
        .tracks
        .last()
        .map(effective_track_title)
        .unwrap_or_default();
    let final_track_no = job.tracks.last().map(|t| t.track_no).unwrap_or(0);
    let summary_msg = if is_cdda_disc {
        if job.secure_double_read {
            format!(
                "无损抓轨完成：共提取 {tracks_ripped} 首 CD-DA 曲目（校验 {verified_sectors} 扇区，重试 {retried_sectors} 扇区）"
            )
        } else {
            format!("无损抓轨完成：共提取 {tracks_ripped} 首 CD-DA 曲目")
        }
    } else {
        format!("光盘无损导入完成：共复制 {tracks_ripped} 首曲目")
    };

    on_progress(OpticalRipProgressEvent {
        running: false,
        disc_id: job.disc_id.clone(),
        current_track_no: final_track_no,
        current_track_title: final_title,
        tracks_done: tracks_ripped,
        tracks_total,
        progress: 100.0,
        speed_multiplier: final_speed,
        verified_sectors,
        retried_sectors,
        cancelled: false,
        message: summary_msg.clone(),
    });

    Ok(OpticalRipResult {
        disc_id: job.disc_id,
        output_dir: output_dir_str,
        tracks_ripped,
        bytes_written: total_bytes_written,
        retried_sectors,
        imported_album_id: None,
        cancelled: false,
        message: summary_msg,
    })
}

// ============================================================================
// Internal CD-DA Sector Ripping & Double-Read Verification
// ============================================================================

enum TrackRipOutcome {
    Completed { bytes_written: u64 },
    Cancelled,
}

/// RAII cleanup guard ensuring incomplete `.part` / `.tmp` files are always deleted on
/// mid-track cancellation, mid-rip disc eject, I/O failure, or panic unwind.
struct TempPartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempPartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempPartFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// RAII cleanup guard ensuring pre-copied cover art and a newly created empty output directory
/// are removed cleanly if ripping cancels or errors before track 1 finishes.
/// Uses strictly non-recursive `fs::remove_dir` so pre-existing user folders/files are never harmed.
struct OrphanOutputDirGuard {
    output_dir: PathBuf,
    created_new_output_dir: bool,
    copied_cover_path: Option<PathBuf>,
    armed: bool,
}

impl OrphanOutputDirGuard {
    fn new(output_dir: PathBuf, created_new_output_dir: bool) -> Self {
        Self {
            output_dir,
            created_new_output_dir,
            copied_cover_path: None,
            armed: true,
        }
    }

    fn set_copied_cover(&mut self, path: Option<PathBuf>) {
        self.copied_cover_path = path;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn cleanup_now(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if let Some(cover_path) = self.copied_cover_path.take() {
            let _ = fs::remove_file(cover_path);
        }
        if self.created_new_output_dir {
            let _ = fs::remove_dir(&self.output_dir);
        }
    }
}

impl Drop for OrphanOutputDirGuard {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

#[allow(clippy::too_many_arguments)]
fn rip_single_cdda_track<R, F>(
    job: &OpticalRipJob,
    track: &OpticalRipJobTrack,
    track_title: &str,
    track_artist: &str,
    tracks_total: u32,
    output_dir: &Path,
    used_filenames: &mut HashSet<String>,
    cancel: &OpticalRipCancelToken,
    sector_reader: &R,
    verified_sectors: &mut u64,
    retried_sectors: &mut u32,
    total_io_bytes_processed: &mut u64,
    last_progress_emit: &mut Instant,
    rip_started: Instant,
    completed_expected_bytes: u64,
    total_expected_bytes: u64,
    tracks_done: u32,
    on_progress: &F,
) -> AppResult<TrackRipOutcome>
where
    R: Fn(&str, u32, u32) -> AppResult<Vec<u8>>,
    F: Fn(OpticalRipProgressEvent),
{
    if track.sector_count == 0 {
        return Err(AppError::InvalidInput(format!(
            "CD-DA 音轨 #{:02} 扇区长度为 0，无法抓轨",
            track.track_no
        )));
    }

    let safe_title = sanitize_Windows_filename(track_title);
    let stem = format!("{:02} - {safe_title}", track.track_no);
    let final_filename = allocate_unique_filename(used_filenames, &stem, "wav");
    let final_path = output_dir.join(&final_filename);
    let part_path = output_dir.join(format!("{final_filename}.part"));
    let mut part_guard = TempPartFileGuard::new(part_path.clone());

    let channels = if track.channels == 0 {
        2
    } else {
        track.channels
    };
    let pcm_byte_len = (track.sector_count as u64).saturating_mul(CDDA_SECTOR_BYTES as u64);
    let wav_header = build_cdda_wav_header(pcm_byte_len, channels);

    let part_file = File::create(&part_path).map_err(|e| {
        AppError::Io(format!(
            "无法创建 CD-DA 临时抓轨文件 '{}': {e}",
            part_path.display()
        ))
    })?;
    let mut writer = BufWriter::with_capacity(WAV_WRITER_BUF_BYTES, part_file);

    let write_result: AppResult<bool> = (|| {
        writer.write_all(&wav_header)?;

        let mut sectors_done: u32 = 0;
        let mut track_pcm_written: u64 = 0;

        while sectors_done < track.sector_count {
            if cancel.is_cancelled() {
                return Ok(false);
            }

            let burst_sectors = (track.sector_count - sectors_done).min(CDDA_BURST_SECTORS);
            let burst_lba = track.start_lba.saturating_add(sectors_done);

            let pcm_burst = if job.secure_double_read {
                match read_and_verify_cdda_burst(
                    &job.drive_letter,
                    burst_lba,
                    burst_sectors,
                    cancel,
                    sector_reader,
                    verified_sectors,
                    retried_sectors,
                    total_io_bytes_processed,
                )? {
                    Some(verified_bytes) => verified_bytes,
                    None => return Ok(false),
                }
            } else {
                let raw =
                    read_exact_cdda_sectors(sector_reader, &job.drive_letter, burst_lba, burst_sectors)?;
                *total_io_bytes_processed =
                    total_io_bytes_processed.saturating_add(raw.len() as u64);
                raw
            };

            if cancel.is_cancelled() {
                return Ok(false);
            }

            // Redline #0: Write untouched bit-exact 16-bit / 44.1 kHz Red Book PCM bytes.
            writer.write_all(&pcm_burst)?;

            sectors_done = sectors_done.saturating_add(burst_sectors);
            track_pcm_written = track_pcm_written.saturating_add(pcm_burst.len() as u64);

            if last_progress_emit.elapsed() >= PROGRESS_THROTTLE_INTERVAL {
                let pct = compute_progress_pct(
                    completed_expected_bytes,
                    track_pcm_written,
                    total_expected_bytes,
                    tracks_done,
                    tracks_total,
                );
                let speed =
                    compute_speed_multiplier(*total_io_bytes_processed, rip_started.elapsed());
                on_progress(OpticalRipProgressEvent {
                    running: true,
                    disc_id: job.disc_id.clone(),
                    current_track_no: track.track_no,
                    current_track_title: track_title.to_string(),
                    tracks_done,
                    tracks_total,
                    progress: pct,
                    speed_multiplier: speed,
                    verified_sectors: *verified_sectors,
                    retried_sectors: *retried_sectors,
                    cancelled: false,
                    message: format!(
                        "正在抓轨 ({}/{}) {:02} - {} ({sectors_done}/{})",
                        tracks_done + 1,
                        tracks_total,
                        track.track_no,
                        track_title,
                        track.sector_count
                    ),
                });
                *last_progress_emit = Instant::now();
            }
        }

        writer.flush()?;
        Ok(true)
    })();

    // Always close the `.wav.part` handle before tagging, removing, or renaming on Windows.
    drop(writer);

    match write_result {
        Ok(true) => {}
        Ok(false) => {
            return Ok(TrackRipOutcome::Cancelled);
        }
        Err(err) => {
            return Err(err);
        }
    }

    if cancel.is_cancelled() {
        return Ok(TrackRipOutcome::Cancelled);
    }

    let min_valid_wav_len = (wav_header.len() as u64).saturating_add(pcm_byte_len);

    // Best-effort non-audio metadata tagging via `lofty` on `part_path` BEFORE atomic rename
    // so `final_path` never exists in an incomplete or half-tagged state in `output_dir`.
    best_effort_write_wav_metadata(
        &part_path,
        track_title,
        track_artist,
        &job.album_title,
        &job.artist,
        track.track_no,
        tracks_total,
        track.disc_no,
        job.year.as_deref(),
        track.isrc.as_deref(),
    );

    if cancel.is_cancelled() {
        return Ok(TrackRipOutcome::Cancelled);
    }

    let actual_part_len = fs::metadata(&part_path)
        .map_err(|e| {
            AppError::Io(format!(
                "无法校验抓轨临时文件 '{}': {e}",
                part_path.display()
            ))
        })?
        .len();
    if actual_part_len < min_valid_wav_len {
        return Err(AppError::Io(format!(
            "CD-DA 抓轨临时文件长度不完整 ({} < {}): {}",
            actual_part_len,
            min_valid_wav_len,
            part_path.display()
        )));
    }

    remove_existing_destination(&final_path);
    if let Err(err) = fs::rename(&part_path, &final_path) {
        return Err(AppError::Io(format!(
            "无法完成抓轨文件重命名 '{}' -> '{}': {err}",
            part_path.display(),
            final_path.display()
        )));
    }
    part_guard.disarm();

    let final_len = fs::metadata(&final_path)
        .map(|m| m.len())
        .unwrap_or(actual_part_len);

    Ok(TrackRipOutcome::Completed {
        bytes_written: final_len,
    })
}

/// Read a burst of `1..=26` CD-DA sectors twice and compare `crc32_fast(&pass1) == crc32_fast(&pass2)`.
/// On any CRC mismatch, falls back to sector-by-sector 3-pass majority/CRC verification and
/// increments `retried_sectors`. Returns `Ok(None)` if cancelled mid-verification.
#[allow(clippy::too_many_arguments)]
fn read_and_verify_cdda_burst<R>(
    drive_letter: &str,
    burst_lba: u32,
    burst_sectors: u32,
    cancel: &OpticalRipCancelToken,
    sector_reader: &R,
    verified_sectors: &mut u64,
    retried_sectors: &mut u32,
    total_io_bytes_processed: &mut u64,
) -> AppResult<Option<Vec<u8>>>
where
    R: Fn(&str, u32, u32) -> AppResult<Vec<u8>>,
{
    let pass1 = read_exact_cdda_sectors(sector_reader, drive_letter, burst_lba, burst_sectors)?;
    *total_io_bytes_processed = total_io_bytes_processed.saturating_add(pass1.len() as u64);

    if cancel.is_cancelled() {
        return Ok(None);
    }

    let pass2 = read_exact_cdda_sectors(sector_reader, drive_letter, burst_lba, burst_sectors)?;
    *total_io_bytes_processed = total_io_bytes_processed.saturating_add(pass2.len() as u64);

    if crc32_fast(&pass1) == crc32_fast(&pass2) && pass1 == pass2 {
        *verified_sectors = verified_sectors.saturating_add(burst_sectors as u64);
        return Ok(Some(pass1));
    }

    // Burst CRC mismatch: isolate differing sector(s) and perform 3-pass majority/CRC recovery.
    let mut recovered = Vec::with_capacity(pass1.len());

    for idx in 0..(burst_sectors as usize) {
        if cancel.is_cancelled() {
            return Ok(None);
        }

        let offset = idx * CDDA_SECTOR_BYTES;
        let end = offset + CDDA_SECTOR_BYTES;
        let s1 = &pass1[offset..end];
        let s2 = &pass2[offset..end];
        let c1 = crc32_fast(s1);
        let c2 = crc32_fast(s2);

        if c1 == c2 && s1 == s2 {
            *verified_sectors = verified_sectors.saturating_add(1);
            recovered.extend_from_slice(s1);
            continue;
        }

        // Sector discrepancy detected: increment retry counter and run 3-pass single-sector majority.
        *retried_sectors = retried_sectors.saturating_add(1);
        let sec_lba = burst_lba.saturating_add(idx as u32);

        let r1 = read_exact_cdda_sectors(sector_reader, drive_letter, sec_lba, 1)?;
        *total_io_bytes_processed = total_io_bytes_processed.saturating_add(r1.len() as u64);
        if cancel.is_cancelled() {
            return Ok(None);
        }

        let r2 = read_exact_cdda_sectors(sector_reader, drive_letter, sec_lba, 1)?;
        *total_io_bytes_processed = total_io_bytes_processed.saturating_add(r2.len() as u64);
        if cancel.is_cancelled() {
            return Ok(None);
        }

        let r3 = read_exact_cdda_sectors(sector_reader, drive_letter, sec_lba, 1)?;
        *total_io_bytes_processed = total_io_bytes_processed.saturating_add(r3.len() as u64);

        let rc1 = crc32_fast(&r1);
        let rc2 = crc32_fast(&r2);
        let rc3 = crc32_fast(&r3);

        if (rc1 == rc2 && r1 == r2) || (rc1 == rc3 && r1 == r3) {
            *verified_sectors = verified_sectors.saturating_add(1);
            recovered.extend_from_slice(&r1);
        } else if rc2 == rc3 && r2 == r3 {
            *verified_sectors = verified_sectors.saturating_add(1);
            recovered.extend_from_slice(&r2);
        } else if (rc1 == c1 && r1.as_slice() == s1) || (rc1 == c2 && r1.as_slice() == s2) {
            *verified_sectors = verified_sectors.saturating_add(1);
            recovered.extend_from_slice(&r1);
        } else if (rc2 == c1 && r2.as_slice() == s1) || (rc2 == c2 && r2.as_slice() == s2) {
            *verified_sectors = verified_sectors.saturating_add(1);
            recovered.extend_from_slice(&r2);
        } else if (rc3 == c1 && r3.as_slice() == s1) || (rc3 == c2 && r3.as_slice() == s2) {
            *verified_sectors = verified_sectors.saturating_add(1);
            recovered.extend_from_slice(&r3);
        } else {
            warn!(
                "CD-DA sector LBA {} failed 3-pass CRC consensus on drive '{}'; keeping final pass",
                sec_lba, drive_letter
            );
            recovered.extend_from_slice(&r3);
        }
    }

    Ok(Some(recovered))
}

fn read_exact_cdda_sectors<R>(
    sector_reader: &R,
    drive_letter: &str,
    start_lba: u32,
    sector_count: u32,
) -> AppResult<Vec<u8>>
where
    R: Fn(&str, u32, u32) -> AppResult<Vec<u8>>,
{
    let expected_bytes = (sector_count as usize).saturating_mul(CDDA_SECTOR_BYTES);
    let data = sector_reader(drive_letter, start_lba, sector_count)?;
    if data.len() != expected_bytes {
        return Err(AppError::Io(format!(
            "CD-DA 扇区读取字节数不匹配 (LBA {start_lba}, count {sector_count}): 期望 {expected_bytes} 字节，实际 {} 字节",
            data.len()
        )));
    }
    Ok(data)
}

// ============================================================================
// Internal Data-Disc Verbatim 256 KiB Stream Copy
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn copy_single_data_disc_track<F>(
    job: &OpticalRipJob,
    track: &OpticalRipJobTrack,
    track_title: &str,
    tracks_total: u32,
    output_dir: &Path,
    used_filenames: &mut HashSet<String>,
    source_occurrence_counts: &std::collections::HashMap<String, usize>,
    copied_shared_sources: &mut HashSet<String>,
    cancel: &OpticalRipCancelToken,
    verified_sectors: u64,
    retried_sectors: u32,
    total_io_bytes_processed: &mut u64,
    last_progress_emit: &mut Instant,
    rip_started: Instant,
    completed_expected_bytes: u64,
    total_expected_bytes: u64,
    tracks_done: u32,
    on_progress: &F,
) -> AppResult<TrackRipOutcome>
where
    F: Fn(OpticalRipProgressEvent),
{
    let raw_src = track
        .source_file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::InvalidInput(format!(
                "数据光盘曲目 #{:02} 缺少源文件路径",
                track.track_no
            ))
        })?;

    let src_path = Path::new(raw_src);
    if !src_path.is_file() {
        return Err(AppError::NotFound(format!(
            "未找到数据光盘源音频文件: {}",
            src_path.display()
        )));
    }

    let norm_src_key = normalize_source_key(raw_src);
    let is_shared_image = source_occurrence_counts
        .get(&norm_src_key)
        .copied()
        .unwrap_or(1)
        > 1;

    if is_shared_image && copied_shared_sources.contains(&norm_src_key) {
        return Ok(TrackRipOutcome::Completed { bytes_written: 0 });
    }

    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_Windows_filename(s).to_ascii_lowercase())
        .unwrap_or_else(|| {
            let fmt = track.format.trim().to_ascii_lowercase();
            if fmt.is_empty() {
                "bin".to_string()
            } else {
                sanitize_Windows_filename(&fmt)
            }
        });

    let final_filename = if is_shared_image {
        let orig_stem = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("DiscImage");
        let safe_stem = sanitize_Windows_filename(orig_stem);
        allocate_unique_filename(used_filenames, &safe_stem, &ext)
    } else {
        let clean_title = strip_redundant_track_prefix(track_title, track.track_no);
        let safe_title = sanitize_Windows_filename(&clean_title);
        let stem = format!("{:02} - {safe_title}", track.track_no);
        allocate_unique_filename(used_filenames, &stem, &ext)
    };

    let final_path = output_dir.join(&final_filename);
    let part_path = output_dir.join(format!("{final_filename}.part"));
    let mut part_guard = TempPartFileGuard::new(part_path.clone());

    let mut reader = File::open(src_path).map_err(|e| {
        AppError::Io(format!(
            "无法打开数据光盘源文件 '{}': {e}",
            src_path.display()
        ))
    })?;
    let part_file = File::create(&part_path).map_err(|e| {
        AppError::Io(format!(
            "无法创建临时导入文件 '{}': {e}",
            part_path.display()
        ))
    })?;
    let mut writer = BufWriter::with_capacity(DATA_DISC_COPY_CHUNK_BYTES, part_file);
    let mut chunk_buf = vec![0u8; DATA_DISC_COPY_CHUNK_BYTES];
    let mut track_bytes_copied: u64 = 0;

    let copy_result: AppResult<bool> = (|| {
        loop {
            if cancel.is_cancelled() {
                return Ok(false);
            }

            let read_n = reader.read(&mut chunk_buf)?;
            if read_n == 0 {
                break;
            }

            if cancel.is_cancelled() {
                return Ok(false);
            }

            // Redline #0: 100% bit-exact stream copy without touching a single sample or tag byte.
            writer.write_all(&chunk_buf[..read_n])?;

            let delta = read_n as u64;
            track_bytes_copied = track_bytes_copied.saturating_add(delta);
            *total_io_bytes_processed = total_io_bytes_processed.saturating_add(delta);

            if last_progress_emit.elapsed() >= PROGRESS_THROTTLE_INTERVAL {
                let pct = compute_progress_pct(
                    completed_expected_bytes,
                    track_bytes_copied,
                    total_expected_bytes,
                    tracks_done,
                    tracks_total,
                );
                let speed =
                    compute_speed_multiplier(*total_io_bytes_processed, rip_started.elapsed());
                on_progress(OpticalRipProgressEvent {
                    running: true,
                    disc_id: job.disc_id.clone(),
                    current_track_no: track.track_no,
                    current_track_title: track_title.to_string(),
                    tracks_done,
                    tracks_total,
                    progress: pct,
                    speed_multiplier: speed,
                    verified_sectors,
                    retried_sectors,
                    cancelled: false,
                    message: format!(
                        "正在无损复制 ({}/{}) {:02} - {}",
                        tracks_done + 1,
                        tracks_total,
                        track.track_no,
                        track_title
                    ),
                });
                *last_progress_emit = Instant::now();
            }
        }

        writer.flush()?;
        Ok(true)
    })();

    drop(writer);
    drop(reader);

    match copy_result {
        Ok(true) => {}
        Ok(false) => {
            return Ok(TrackRipOutcome::Cancelled);
        }
        Err(err) => {
            return Err(err);
        }
    }

    if cancel.is_cancelled() {
        return Ok(TrackRipOutcome::Cancelled);
    }

    remove_existing_destination(&final_path);
    if let Err(err) = fs::rename(&part_path, &final_path) {
        return Err(AppError::Io(format!(
            "无法重命名数据光盘导入文件 '{}' -> '{}': {err}",
            part_path.display(),
            final_path.display()
        )));
    }
    part_guard.disarm();

    if is_shared_image {
        copied_shared_sources.insert(norm_src_key);
        // Copy companion `.cue` sheet alongside a multi-track disc image when present,
        // supporting both EAC/Foobar2000 `CDImage.<ext>.cue` and classic `CDImage.cue` naming.
        let cue_candidates = [
            PathBuf::from(format!("{}.cue", src_path.display())),
            src_path.with_extension("cue"),
        ];
        let mut seen_cue_keys: HashSet<String> = HashSet::new();
        for companion_cue in cue_candidates {
            let cue_key = normalize_source_key(&companion_cue.to_string_lossy());
            if !seen_cue_keys.insert(cue_key) {
                continue;
            }
            if companion_cue.is_file() {
                if let Some(cue_name) = companion_cue.file_name().and_then(|s| s.to_str()) {
                    let dest_cue = output_dir.join(sanitize_Windows_filename(cue_name));
                    if let Ok(cue_bytes) = fs::read(&companion_cue) {
                        let _ = fs::write(dest_cue, cue_bytes);
                    }
                }
            }
        }
    }

    Ok(TrackRipOutcome::Completed {
        bytes_written: track_bytes_copied,
    })
}

// ============================================================================
// Non-Audio WAV Metadata Tagging (`lofty` Best-Effort) & Filesystem Helpers
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn best_effort_write_wav_metadata(
    wav_path: &Path,
    title: &str,
    artist: &str,
    album_title: &str,
    album_artist: &str,
    track_no: u32,
    tracks_total: u32,
    disc_no: u32,
    year: Option<&str>,
    isrc: Option<&str>,
) {
    if let Err(err) = try_write_wav_metadata(
        wav_path,
        title,
        artist,
        album_title,
        album_artist,
        track_no,
        tracks_total,
        disc_no,
        year,
        isrc,
    ) {
        warn!(
            "Best-effort lofty WAV tag write skipped for '{}' (pristine PCM retained): {}",
            wav_path.display(),
            err
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn try_write_wav_metadata(
    wav_path: &Path,
    title: &str,
    artist: &str,
    album_title: &str,
    album_artist: &str,
    track_no: u32,
    tracks_total: u32,
    disc_no: u32,
    year: Option<&str>,
    isrc: Option<&str>,
) -> AppResult<()> {
    let mut tagged = Probe::open(wav_path)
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
        let clean_title = clean_tag_string(title);
        if !clean_title.is_empty() {
            tag.set_title(clean_title);
        }

        let clean_artist = clean_tag_string(artist);
        if !clean_artist.is_empty() {
            tag.set_artist(clean_artist);
        }

        let clean_album = clean_tag_string(album_title);
        if !clean_album.is_empty() {
            tag.set_album(clean_album);
        }

        let clean_album_artist = clean_tag_string(album_artist);
        if !clean_album_artist.is_empty() {
            tag.insert_text(ItemKey::AlbumArtist, clean_album_artist);
        }

        if track_no > 0 {
            tag.set_track(track_no);
        }
        if tracks_total > 0 {
            tag.set_track_total(tracks_total);
        }
        if disc_no > 0 {
            tag.set_disk(disc_no);
        }

        if let Some(parsed_year) = year.and_then(parse_four_digit_year) {
            tag.set_year(parsed_year);
        }

        if let Some(raw_isrc) = isrc {
            let clean_isrc = clean_tag_string(raw_isrc);
            if !clean_isrc.is_empty() {
                tag.insert_text(ItemKey::Isrc, clean_isrc);
            }
        }
    }

    tagged
        .save_to_path(wav_path, WriteOptions::default())
        .map_err(|e| AppError::Io(e.to_string()))?;
    Ok(())
}

fn clean_tag_string(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|&c| c != '\0' && (!c.is_ascii_control() || c == ' '))
        .collect();
    filtered.trim().to_string()
}

fn parse_four_digit_year(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 {
        if let Ok(y) = digits[..4].parse::<u32>() {
            if (1000..=9999).contains(&y) {
                return Some(y);
            }
        }
    }
    None
}

fn copy_cover_to_output_dir(src_cover: &Path, output_dir: &Path) -> Option<PathBuf> {
    if !src_cover.is_file() {
        return None;
    }
    let Ok(bytes) = fs::read(src_cover) else {
        return None;
    };
    if bytes.is_empty() {
        return None;
    }

    let ext = detect_cover_extension(src_cover, &bytes);
    let dest = output_dir.join(format!("cover.{ext}"));
    if dest.exists() {
        // Never overwrite or take ownership of a pre-existing user cover file.
        return None;
    }
    match fs::write(&dest, &bytes) {
        Ok(()) => Some(dest),
        Err(err) => {
            warn!(
                "Failed to copy optical disc cover '{}' -> '{}': {}",
                src_cover.display(),
                dest.display(),
                err
            );
            None
        }
    }
}

fn detect_cover_extension<'a>(src_cover: &'a Path, bytes: &[u8]) -> &'a str {
    if let Some(ext) = src_cover.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("jpg") {
            return "jpg";
        }
        if ext.eq_ignore_ascii_case("jpeg") {
            return "jpeg";
        }
        if ext.eq_ignore_ascii_case("png") {
            return "png";
        }
        if ext.eq_ignore_ascii_case("webp") {
            return "webp";
        }
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        "png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}

fn remove_existing_destination(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
        let _ = fs::remove_file(path);
    }
}

fn effective_track_title(track: &OpticalRipJobTrack) -> String {
    let trimmed = track.title.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Some(ref src) = track.source_file_path {
        if let Some(stem) = Path::new(src).file_stem().and_then(|s| s.to_str()) {
            let clean = stem.trim();
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }
    format!("Track {:02}", track.track_no)
}

fn strip_redundant_track_prefix(title: &str, track_no: u32) -> String {
    let trimmed = title.trim();
    let padded_prefix = format!("{track_no:02} - ");
    if let Some(rest) = trimmed.strip_prefix(&padded_prefix) {
        let rest_trimmed = rest.trim();
        if !rest_trimmed.is_empty() {
            return rest_trimmed.to_string();
        }
    }
    let plain_prefix = format!("{track_no} - ");
    if let Some(rest) = trimmed.strip_prefix(&plain_prefix) {
        let rest_trimmed = rest.trim();
        if !rest_trimmed.is_empty() {
            return rest_trimmed.to_string();
        }
    }
    trimmed.to_string()
}

fn allocate_unique_filename(
    used_filenames: &mut HashSet<String>,
    stem: &str,
    ext: &str,
) -> String {
    let base = format!("{stem}.{ext}");
    let key = base.to_ascii_lowercase();
    if used_filenames.insert(key) {
        return base;
    }

    let mut suffix = 2u32;
    loop {
        let candidate = format!("{stem} ({suffix}).{ext}");
        let cand_key = candidate.to_ascii_lowercase();
        if used_filenames.insert(cand_key) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn normalize_source_key(raw_src: &str) -> String {
    let unified = raw_src.trim().replace('\\', "/");
    if cfg!(windows) {
        unified.to_ascii_lowercase()
    } else {
        unified
    }
}

fn count_data_source_occurrences(
    tracks: &[OpticalRipJobTrack],
) -> std::collections::HashMap<String, usize> {
    let mut counts = std::collections::HashMap::new();
    for t in tracks {
        if !t.is_cdda {
            if let Some(ref src) = t.source_file_path {
                let trimmed = src.trim();
                if !trimmed.is_empty() {
                    let key = normalize_source_key(trimmed);
                    *counts.entry(key).or_insert(0) += 1;
                }
            }
        }
    }
    counts
}

fn estimate_track_payload_bytes(
    track: &OpticalRipJobTrack,
    seen_sources: &mut HashSet<String>,
) -> u64 {
    if track.is_cdda {
        (track.sector_count as u64).saturating_mul(CDDA_SECTOR_BYTES as u64)
    } else if let Some(ref src) = track.source_file_path {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            return 0;
        }
        let key = normalize_source_key(trimmed);
        if !seen_sources.insert(key) {
            return 0;
        }
        fs::metadata(trimmed).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    }
}

fn compute_progress_pct(
    completed_expected_bytes: u64,
    current_track_bytes: u64,
    total_expected_bytes: u64,
    tracks_done: u32,
    tracks_total: u32,
) -> f64 {
    if total_expected_bytes > 0 {
        let done = completed_expected_bytes.saturating_add(current_track_bytes);
        let pct = ((done as f64) / (total_expected_bytes as f64)) * 100.0;
        pct.clamp(0.0, 99.9)
    } else if tracks_total > 0 {
        let pct = ((tracks_done as f64) / (tracks_total as f64)) * 100.0;
        pct.clamp(0.0, 99.9)
    } else {
        0.0
    }
}

fn compute_speed_multiplier(io_bytes_processed: u64, elapsed: Duration) -> f64 {
    if io_bytes_processed == 0 {
        return 0.0;
    }
    let secs = elapsed.as_secs_f64().max(1e-4);
    let raw = ((io_bytes_processed as f64) / secs) / RED_BOOK_1X_BYTES_PER_SEC;
    if raw.is_finite() && raw > 0.0 {
        ((raw * 10.0).round() / 10.0).min(999.9)
    } else {
        0.0
    }
}

// ============================================================================
// Offline Deterministic Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn make_deterministic_sector(lba: u32) -> [u8; CDDA_SECTOR_BYTES] {
        let mut sector = [0u8; CDDA_SECTOR_BYTES];
        // Generate deterministic 16-bit LE stereo sine-like integer ramp unique per LBA.
        let mut idx = 0usize;
        let mut frame = 0u32;
        while idx + 4 <= CDDA_SECTOR_BYTES {
            let left = ((lba.wrapping_mul(131).wrapping_add(frame.wrapping_mul(17))) & 0xFFFF) as i16;
            let right = left.wrapping_neg();
            let l_bytes = left.to_le_bytes();
            let r_bytes = right.to_le_bytes();
            sector[idx] = l_bytes[0];
            sector[idx + 1] = l_bytes[1];
            sector[idx + 2] = r_bytes[0];
            sector[idx + 3] = r_bytes[1];
            idx += 4;
            frame += 1;
        }
        sector
    }

    fn build_expected_track_pcm(start_lba: u32, sector_count: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity((sector_count as usize) * CDDA_SECTOR_BYTES);
        for offset in 0..sector_count {
            out.extend_from_slice(&make_deterministic_sector(start_lba + offset));
        }
        out
    }

    #[test]
    fn test_crc32_fast_ieee_standard_vectors() {
        assert_eq!(crc32_fast(b""), 0x0000_0000);
        assert_eq!(crc32_fast(b"123456789"), 0xCBF4_3926);
        let sec_a = make_deterministic_sector(150);
        let mut sec_b = sec_a;
        assert_eq!(crc32_fast(&sec_a), crc32_fast(&sec_b));
        sec_b[1176] ^= 0x01; // single-bit flip in middle of 2352-byte sector
        assert_ne!(crc32_fast(&sec_a), crc32_fast(&sec_b));
    }

    #[test]
    fn test_sanitize_windows_filename_edge_cases() {
        assert_eq!(
            sanitize_Windows_filename("  AC/DC: Back in Black? *Remaster*... . "),
            "ACDC Back in Black Remaster"
        );
        assert_eq!(sanitize_Windows_filename("<>:\"/\\|?*   ..."), "Unknown");
        assert_eq!(sanitize_Windows_filename(""), "Unknown");
        assert_eq!(sanitize_Windows_filename("CON"), "_CON");
        assert_eq!(sanitize_Windows_filename("aux.wav"), "_aux.wav");
        assert_eq!(
            sanitize_Windows_filename("陈佳 - 又见邓丽君 II"),
            "陈佳 - 又见邓丽君 II"
        );
    }

    #[test]
    fn test_optical_rip_request_serde_defaults() {
        let parsed: OpticalRipRequest = serde_json::from_str("{}").expect("deserialize empty req");
        assert!(parsed.secure_double_read);
        assert!(!parsed.sync_to_dap);
        assert!(parsed.drive_letter.is_none());
    }

    #[test]
    fn test_cdda_secure_double_read_with_jitter_recovery_and_wav_tags() {
        let tmp = TempDir::new().expect("tempdir");
        let cover_src = tmp.path().join("cached_cover.jpg");
        let fake_jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        fs::write(&cover_src, fake_jpeg).expect("write cover");

        // Track 1: 30 sectors (spans a 26-sector burst + 4-sector tail burst).
        // Inject a transient single-bit error on the FIRST 26-sector read at LBA 105,
        // and another single-bit error on the first single-sector retry pass so 2-of-3 majority wins!
        let call_counter = Mutex::new(0u32);
        let reader = |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
            let mut n = call_counter.lock().unwrap();
            *n += 1;
            let call_no = *n;
            drop(n);

            let mut pcm = build_expected_track_pcm(start_lba, count);
            if count == 26 && start_lba == 100 && call_no == 1 {
                // Corrupt 1 bit inside sector index 5 (LBA 105) during pass 1 of burst 1.
                pcm[5 * CDDA_SECTOR_BYTES + 42] ^= 0x80;
            } else if count == 1 && start_lba == 105 && call_no == 3 {
                // Also corrupt single-sector pass 1 of the 3-pass fallback; pass 2 & 3 will agree!
                pcm[99] ^= 0x04;
            }
            Ok(pcm)
        };

        let job = OpticalRipJob {
            disc_id: "test-disc-id-001".to_string(),
            drive_letter: "G:".to_string(),
            album_title: " Nocturnes: Op. 9? ".to_string(),
            artist: "Maurizio Pollini".to_string(),
            year: Some("2005".to_string()),
            cover_path: Some(cover_src.to_string_lossy().into_owned()),
            target_root_dir: tmp.path().join("library_out"),
            secure_double_read: true,
            tracks: vec![OpticalRipJobTrack {
                track_no: 1,
                disc_no: 1,
                title: "Nocturne in B-flat minor / Op. 9 No. 1".to_string(),
                artist: "Maurizio Pollini".to_string(),
                isrc: Some("DEF050500010".to_string()),
                is_cdda: true,
                start_lba: 100,
                sector_count: 30,
                channels: 2,
                source_file_path: None,
                format: "CD-DA".to_string(),
            }],
        };

        let cancel = OpticalRipCancelToken::new();
        let events: Mutex<Vec<OpticalRipProgressEvent>> = Mutex::new(Vec::new());
        let res = execute_optical_rip_with_reader(job, &cancel, reader, |ev| {
            events.lock().unwrap().push(ev);
        })
        .expect("rip succeeds");

        assert!(!res.cancelled);
        assert_eq!(res.tracks_ripped, 1);
        assert_eq!(res.retried_sectors, 1);

        let out_dir = PathBuf::from(&res.output_dir);
        assert!(out_dir.ends_with("Maurizio Pollini - Nocturnes Op. 9 [CD-DA]"));
        assert!(out_dir.join("cover.jpg").is_file());

        let wav_path = out_dir.join("01 - Nocturne in B-flat minor Op. 9 No. 1.wav");
        assert!(wav_path.is_file());
        assert!(!out_dir
            .join("01 - Nocturne in B-flat minor Op. 9 No. 1.wav.part")
            .exists());

        // Verify 100% bit-exact Red Book PCM bytes (zero DSP, zero glitch residue!).
        let expected_pcm = build_expected_track_pcm(100, 30);
        let file_bytes = fs::read(&wav_path).expect("read ripped wav");
        assert_eq!(&file_bytes[0..4], b"RIFF");
        assert_eq!(&file_bytes[8..12], b"WAVE");
        assert_eq!(&file_bytes[36..40], b"data");
        let data_len =
            u32::from_le_bytes([file_bytes[40], file_bytes[41], file_bytes[42], file_bytes[43]])
                as usize;
        assert_eq!(data_len, expected_pcm.len());
        assert_eq!(&file_bytes[44..44 + expected_pcm.len()], expected_pcm.as_slice());

        // Verify non-audio lofty metadata tags were persisted cleanly.
        let tagged = Probe::open(&wav_path)
            .unwrap()
            .read()
            .expect("lofty read wav");
        let tag = tagged.primary_tag().expect("wav primary tag");
        assert_eq!(
            tag.title().as_deref(),
            Some("Nocturne in B-flat minor / Op. 9 No. 1")
        );
        assert_eq!(tag.artist().as_deref(), Some("Maurizio Pollini"));
        assert_eq!(tag.album().as_deref(), Some("Nocturnes: Op. 9?"));
        assert_eq!(tag.track(), Some(1));
        assert_eq!(tag.year(), Some(2005));
        assert_eq!(tag.get_string(&ItemKey::Isrc), Some("DEF050500010"));

        let recorded = events.lock().unwrap();
        let last_ev = recorded.last().expect("final progress event");
        assert!(!last_ev.running);
        assert_eq!(last_ev.verified_sectors, 30);
        assert_eq!(last_ev.retried_sectors, 1);
        assert!((last_ev.progress - 100.0).abs() < 1e-6);
    }

    #[test]
    fn test_cdda_cancellation_deletes_part_file_cleanly() {
        let tmp = TempDir::new().expect("tempdir");
        let cancel = OpticalRipCancelToken::new();
        let cancel_in_reader = cancel.clone();

        let reader = move |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
            if start_lba >= 26 {
                cancel_in_reader.cancel();
            }
            Ok(build_expected_track_pcm(start_lba, count))
        };

        let job = OpticalRipJob {
            disc_id: "cancel-disc".to_string(),
            drive_letter: "G:".to_string(),
            album_title: "Test Cancel".to_string(),
            artist: "Test Artist".to_string(),
            year: None,
            cover_path: None,
            target_root_dir: tmp.path().to_path_buf(),
            secure_double_read: false,
            tracks: vec![OpticalRipJobTrack {
                track_no: 1,
                disc_no: 1,
                title: "Long Symphony".to_string(),
                artist: "Test Artist".to_string(),
                isrc: None,
                is_cdda: true,
                start_lba: 0,
                sector_count: 80,
                channels: 2,
                source_file_path: None,
                format: "CD-DA".to_string(),
            }],
        };

        let res = execute_optical_rip_with_reader(job, &cancel, reader, |_| {})
            .expect("cancelled rip returns Ok");
        assert!(res.cancelled);
        assert_eq!(res.tracks_ripped, 0);

        let out_dir = PathBuf::from(&res.output_dir);
        assert!(
            !out_dir.exists(),
            "incomplete .wav.part file and newly created empty output dir must be deleted on pre-track-1 cancel"
        );
    }

    #[test]
    fn test_data_disc_chunked_stream_copy_is_bit_exact() {
        let tmp = TempDir::new().expect("tempdir");
        let src_dir = tmp.path().join("fake_dvd");
        fs::create_dir_all(&src_dir).unwrap();

        // 600 KiB payload (> two 256 KiB chunks) to verify multi-chunk streaming copy.
        let src_payload: Vec<u8> = (0..(600 * 1024))
            .map(|i| ((i * 73 + 19) & 0xFF) as u8)
            .collect();
        let src_flac = src_dir.join("01 - HiRes Master.flac");
        fs::write(&src_flac, &src_payload).unwrap();

        let job = OpticalRipJob {
            disc_id: "datadisc-0123456789abcdef".to_string(),
            drive_letter: "G:".to_string(),
            album_title: "24-192 Reference Sampler".to_string(),
            artist: "Various Artists".to_string(),
            year: Some("2024".to_string()),
            cover_path: None,
            target_root_dir: tmp.path().join("dest"),
            secure_double_read: false,
            tracks: vec![OpticalRipJobTrack {
                track_no: 1,
                disc_no: 1,
                title: "01 - HiRes Master".to_string(),
                artist: "Various Artists".to_string(),
                isrc: None,
                is_cdda: false,
                start_lba: 0,
                sector_count: 0,
                channels: 2,
                source_file_path: Some(src_flac.to_string_lossy().into_owned()),
                format: "FLAC".to_string(),
            }],
        };

        let cancel = OpticalRipCancelToken::new();
        let res = execute_optical_rip_with_reader(
            job,
            &cancel,
            |_d, _lba, _cnt| Err(AppError::Internal("CD-DA reader must not be called".into())),
            |_| {},
        )
        .expect("data disc copy succeeds");

        assert!(!res.cancelled);
        assert_eq!(res.tracks_ripped, 1);
        assert_eq!(res.bytes_written, src_payload.len() as u64);

        let out_dir = PathBuf::from(&res.output_dir);
        assert!(out_dir.ends_with("Various Artists - 24-192 Reference Sampler [Optical Import]"));
        let copied_path = out_dir.join("01 - HiRes Master.flac");
        assert!(copied_path.is_file());
        assert_eq!(fs::read(&copied_path).unwrap(), src_payload);
    }

    #[test]
    fn test_mid_rip_disc_eject_and_data_disc_cancel_never_leave_corrupt_or_tmp_files() {
        let tmp = TempDir::new().expect("tempdir");

        // 1. Mid-rip physical disc eject on Track 2 after Track 1 completed:
        //    Track 1 `.wav` stays bit-exact; Track 2 `.wav.part` and `.wav` MUST NOT exist!
        let eject_reader = |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
            if start_lba >= 126 {
                return Err(AppError::Io(
                    "读取光驱 G: CD-DA 扇区 LBA 126 失败 (光驱内未检测到就绪碟片, Win32 error 1112)"
                        .to_string(),
                ));
            }
            Ok(build_expected_track_pcm(start_lba, count))
        };

        let eject_job = OpticalRipJob {
            disc_id: "eject-disc-002".to_string(),
            drive_letter: "G:".to_string(),
            album_title: "Eject Safety Suite".to_string(),
            artist: "Glenn Gould".to_string(),
            year: Some("1981".to_string()),
            cover_path: None,
            target_root_dir: tmp.path().join("eject_out"),
            secure_double_read: false,
            tracks: vec![
                OpticalRipJobTrack {
                    track_no: 1,
                    disc_no: 1,
                    title: "Aria".to_string(),
                    artist: "Glenn Gould".to_string(),
                    isrc: None,
                    is_cdda: true,
                    start_lba: 0,
                    sector_count: 30,
                    channels: 2,
                    source_file_path: None,
                    format: "CD-DA".to_string(),
                },
                OpticalRipJobTrack {
                    track_no: 2,
                    disc_no: 1,
                    title: "Variation 1".to_string(),
                    artist: "Glenn Gould".to_string(),
                    isrc: None,
                    is_cdda: true,
                    start_lba: 100,
                    sector_count: 60,
                    channels: 2,
                    source_file_path: None,
                    format: "CD-DA".to_string(),
                },
            ],
        };

        let cancel = OpticalRipCancelToken::new();
        let err = execute_optical_rip_with_reader(eject_job, &cancel, eject_reader, |_| {})
            .expect_err("mid-rip disc eject must surface I/O error cleanly");
        assert!(err.to_string().contains("1112"));

        let album_out = tmp
            .path()
            .join("eject_out")
            .join("Glenn Gould - Eject Safety Suite [CD-DA]");
        assert!(album_out.join("01 - Aria.wav").is_file());
        assert!(!album_out.join("02 - Variation 1.wav").exists());
        assert!(!album_out.join("02 - Variation 1.wav.part").exists());

        // 2. Data-disc `.flac` copy cancelled mid-stream deletes `.flac.part` and leaves zero `.flac`
        let src_dir = tmp.path().join("data_cancel_src");
        fs::create_dir_all(&src_dir).unwrap();
        let src_flac = src_dir.join("01 - Big Track.flac");
        fs::write(&src_flac, vec![0x5Au8; 1024 * 1024]).unwrap();

        let data_cancel = OpticalRipCancelToken::new();
        let data_cancel_cb = data_cancel.clone();
        let data_job = OpticalRipJob {
            disc_id: "data-cancel-001".to_string(),
            drive_letter: "G:".to_string(),
            album_title: "Data Cancel Test".to_string(),
            artist: "Artist".to_string(),
            year: None,
            cover_path: None,
            target_root_dir: tmp.path().join("data_cancel_out"),
            secure_double_read: false,
            tracks: vec![OpticalRipJobTrack {
                track_no: 1,
                disc_no: 1,
                title: "Big Track".to_string(),
                artist: "Artist".to_string(),
                isrc: None,
                is_cdda: false,
                start_lba: 0,
                sector_count: 0,
                channels: 2,
                source_file_path: Some(src_flac.to_string_lossy().into_owned()),
                format: "FLAC".to_string(),
            }],
        };

        let data_res = execute_optical_rip_with_reader(
            data_job,
            &data_cancel,
            |_d, _l, _c| Ok(Vec::new()),
            move |ev| {
                if ev.running && ev.current_track_no == 1 {
                    data_cancel_cb.cancel();
                }
            },
        )
        .expect("cancelled data disc copy returns Ok");
        assert!(data_res.cancelled);
        assert_eq!(data_res.tracks_ripped, 0);
        let data_out_dir = PathBuf::from(&data_res.output_dir);
        assert!(!data_out_dir.join("01 - Big Track.flac").exists());
        assert!(!data_out_dir.join("01 - Big Track.flac.part").exists());
    }

    #[test]
    fn test_pre_track1_cancel_cleans_new_dir_and_cover_but_preserves_preexisting_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let cover_src = tmp.path().join("src_cover.jpg");
        let fake_jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        fs::write(&cover_src, fake_jpeg).expect("write src cover");

        // Case 1: Newly created output_dir + pre-copied cover.jpg -> both removed cleanly on cancel.
        {
            let cancel = OpticalRipCancelToken::new();
            let cancel_in_reader = cancel.clone();
            let reader = move |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
                cancel_in_reader.cancel();
                Ok(build_expected_track_pcm(start_lba, count))
            };

            let job = OpticalRipJob {
                disc_id: "orphan-clean-disc".to_string(),
                drive_letter: "G:".to_string(),
                album_title: "Orphan Album".to_string(),
                artist: "Orphan Artist".to_string(),
                year: None,
                cover_path: Some(cover_src.to_string_lossy().into_owned()),
                target_root_dir: tmp.path().join("fresh_root"),
                secure_double_read: false,
                tracks: vec![OpticalRipJobTrack {
                    track_no: 1,
                    disc_no: 1,
                    title: "Opening".to_string(),
                    artist: "Orphan Artist".to_string(),
                    isrc: None,
                    is_cdda: true,
                    start_lba: 0,
                    sector_count: 60,
                    channels: 2,
                    source_file_path: None,
                    format: "CD-DA".to_string(),
                }],
            };

            let res = execute_optical_rip_with_reader(job, &cancel, reader, |_| {})
                .expect("cancelled rip returns Ok");
            assert!(res.cancelled);
            assert_eq!(res.tracks_ripped, 0);
            let out_dir = PathBuf::from(&res.output_dir);
            assert!(
                !out_dir.join("cover.jpg").exists(),
                "pre-copied cover.jpg must be deleted on pre-track-1 cancel"
            );
            assert!(
                !out_dir.exists(),
                "newly created empty output_dir must be deleted on pre-track-1 cancel"
            );
        }

        // Case 2: Pre-existing output_dir with pre-existing cover.jpg & user file -> both preserved!
        {
            let preexisting_root = tmp.path().join("existing_root");
            let preexisting_dir =
                preexisting_root.join("Existing Artist - Existing Album [CD-DA]");
            fs::create_dir_all(&preexisting_dir).expect("create pre-existing dir");
            let existing_note = preexisting_dir.join("notes.txt");
            let existing_cover = preexisting_dir.join("cover.jpg");
            fs::write(&existing_note, b"keep me").expect("write user note");
            fs::write(&existing_cover, b"EXISTING_USER_COVER").expect("write user cover");

            let cancel = OpticalRipCancelToken::new();
            let cancel_in_reader = cancel.clone();
            let reader = move |_drive: &str, start_lba: u32, count: u32| -> AppResult<Vec<u8>> {
                cancel_in_reader.cancel();
                Ok(build_expected_track_pcm(start_lba, count))
            };

            let job = OpticalRipJob {
                disc_id: "preexisting-dir-disc".to_string(),
                drive_letter: "G:".to_string(),
                album_title: "Existing Album".to_string(),
                artist: "Existing Artist".to_string(),
                year: None,
                cover_path: Some(cover_src.to_string_lossy().into_owned()),
                target_root_dir: preexisting_root,
                secure_double_read: false,
                tracks: vec![OpticalRipJobTrack {
                    track_no: 1,
                    disc_no: 1,
                    title: "Opening".to_string(),
                    artist: "Existing Artist".to_string(),
                    isrc: None,
                    is_cdda: true,
                    start_lba: 0,
                    sector_count: 60,
                    channels: 2,
                    source_file_path: None,
                    format: "CD-DA".to_string(),
                }],
            };

            let res = execute_optical_rip_with_reader(job, &cancel, reader, |_| {})
                .expect("cancelled rip returns Ok");
            assert!(res.cancelled);
            assert_eq!(res.tracks_ripped, 0);
            assert!(
                preexisting_dir.is_dir(),
                "pre-existing output_dir must remain intact on cancel"
            );
            assert_eq!(fs::read(&existing_note).unwrap(), b"keep me");
            assert_eq!(
                fs::read(&existing_cover).unwrap(),
                b"EXISTING_USER_COVER",
                "pre-existing user cover.jpg must never be overwritten or deleted"
            );
        }
    }

    #[test]
    fn test_data_disc_copies_compound_flac_cue_companion_sheet() {
        let tmp = TempDir::new().expect("tempdir");
        let src_dir = tmp.path().join("eac_archive");
        fs::create_dir_all(&src_dir).unwrap();

        let img_bytes = vec![0x42u8; 4096];
        let src_img = src_dir.join("CDImage.flac");
        let src_cue = src_dir.join("CDImage.flac.cue");
        let cue_contents = b"FILE \"CDImage.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n  TRACK 02 AUDIO\r\n    INDEX 01 03:15:00\r\n";
        fs::write(&src_img, &img_bytes).unwrap();
        fs::write(&src_cue, cue_contents).unwrap();
        assert!(!src_dir.join("CDImage.cue").exists());

        let src_img_str = src_img.to_string_lossy().into_owned();
        let job = OpticalRipJob {
            disc_id: "eac-compound-cue-001".to_string(),
            drive_letter: "G:".to_string(),
            album_title: "EAC Archive".to_string(),
            artist: "Master Artist".to_string(),
            year: None,
            cover_path: None,
            target_root_dir: tmp.path().join("dest_eac"),
            secure_double_read: false,
            tracks: vec![
                OpticalRipJobTrack {
                    track_no: 1,
                    disc_no: 1,
                    title: "Part I".to_string(),
                    artist: "Master Artist".to_string(),
                    isrc: None,
                    is_cdda: false,
                    start_lba: 0,
                    sector_count: 0,
                    channels: 2,
                    source_file_path: Some(src_img_str.clone()),
                    format: "FLAC".to_string(),
                },
                OpticalRipJobTrack {
                    track_no: 2,
                    disc_no: 1,
                    title: "Part II".to_string(),
                    artist: "Master Artist".to_string(),
                    isrc: None,
                    is_cdda: false,
                    start_lba: 0,
                    sector_count: 0,
                    channels: 2,
                    source_file_path: Some(src_img_str),
                    format: "FLAC".to_string(),
                },
            ],
        };

        let cancel = OpticalRipCancelToken::new();
        let res = execute_optical_rip_with_reader(
            job,
            &cancel,
            |_d, _lba, _cnt| Err(AppError::Internal("CD-DA reader must not be called".into())),
            |_| {},
        )
        .expect("data disc shared image copy succeeds");

        assert!(!res.cancelled);
        assert_eq!(res.tracks_ripped, 2);

        let out_dir = PathBuf::from(&res.output_dir);
        assert_eq!(fs::read(out_dir.join("CDImage.flac")).unwrap(), img_bytes);
        let copied_cue = out_dir.join("CDImage.flac.cue");
        assert!(
            copied_cue.is_file(),
            "companion CDImage.flac.cue must be copied when CDImage.cue is absent"
        );
        assert_eq!(fs::read(&copied_cue).unwrap(), cue_contents);
    }
}
