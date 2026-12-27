//! Offline, strictly read-only batch audiophile master purity & fake-upsample audit engine.
//!
//! Redline #0 guarantee:
//! - Strictly offline read-only forensic inspection — never touches live playback or modifies
//!   any audio file or metadata on disk.
//! - Deduplicates shared `.cue` / `.iso` backing paths per album so monolithic whole-disc
//!   lossless images are never redundantly scanned N times.
//! - Bounded parallel worker pool (`std::thread::scope`, up to 4 OS threads) with cooperative
//!   cancellation, throttled progress emission, severity-first deterministic sorting, and
//!   RFC 4180 UTF-8-BOM CSV report export for zero-garble Excel CJK viewing on Windows.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::audio::purity::{self, MasterPurityReport};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalAlbum, LocalTrack};

/// Tauri event name emitted during batch master purity scanning.
pub const BATCH_PURITY_PROGRESS_EVENT: &str = "library:batch-purity-progress";

/// Upper bound on concurrent read-only forensic worker threads.
const MAX_BATCH_PURITY_WORKERS: usize = 4;

/// Minimum interval between intermediate progress event emissions.
const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(60);

/// Sample count threshold at or above which a clean lossless track is flagged as clipped.
const CLIPPED_SAMPLES_THRESHOLD: u64 = 64;

/// UTF-8 BOM + RFC 4180 Chinese CSV header row for Windows Excel compatibility.
const CSV_HEADER_LINE: &str = "\u{FEFF}专辑,艺人,曲目,格式,采样率(Hz),容器位深,有效位深,动态范围(DR),削波采样,频谱截断(Hz),检测结论,文件路径\r\n";

/// Real-time progress payload emitted on [`BATCH_PURITY_PROGRESS_EVENT`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchPurityProgressEvent {
    pub running: bool,
    pub done: u32,
    pub total: u32,
    pub anomalies_found: u32,
    pub current_title: String,
    pub progress: f64,
    pub cancelled: bool,
}

/// Per-track forensic audit record returned in [`BatchPurityReport::items`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchPurityItem {
    pub album_id: String,
    pub album_title: String,
    pub artist: String,
    pub track_id: String,
    pub track_title: String,
    pub file_path: String,
    pub format: String,
    pub sample_rate: u32,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    pub dynamic_range_dr: Option<u8>,
    pub clipped_samples: u64,
    pub cutoff_freq_hz: Option<u32>,
    pub spectrum_verdict: Option<String>,
    pub purity_verdict: String,
    /// `"clean"` | `"suspectedUpsample"` | `"paddedBitDepth"` | `"clipped"` | `"corrupted"` | `"lossy"`
    pub anomaly_kind: String,
    pub summary_label: String,
}

/// Aggregated batch purity audit summary across selected or full-library albums.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchPurityReport {
    pub scanned_tracks: u32,
    pub clean_count: u32,
    pub upsample_count: u32,
    pub padded_count: u32,
    pub clipped_count: u32,
    pub corrupted_count: u32,
    pub cancelled: bool,
    pub items: Vec<BatchPurityItem>,
}

/// Cooperative cancellation handle shared between IPC commands and batch purity workers.
#[derive(Debug, Clone)]
pub struct BatchPurityControl {
    cancelled: Arc<AtomicBool>,
}

impl Default for BatchPurityControl {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchPurityControl {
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

/// Classify a single [`MasterPurityReport`] into `(anomaly_kind, summary_label)` using strict
/// audiophile forensic priority order:
///
/// 1. `!report.integrity_ok || report.purity_verdict == "corrupted"` -> `"corrupted"`
/// 2. `report.purity_verdict == "lossy"` or `spectrum.verdict == "lossyTranscode"` -> `"lossy"`
/// 3. `spectrum.verdict == "suspectedUpsample"` -> `"suspectedUpsample"`
/// 4. `report.purity_verdict == "paddedContainer"` -> `"paddedBitDepth"`
/// 5. `report.clipped_samples >= 64` -> `"clipped"`
/// 6. Otherwise -> `"clean"`
pub fn classify_purity_anomaly(report: &MasterPurityReport) -> (&'static str, String) {
    if !report.integrity_ok || report.purity_verdict == "corrupted" {
        let label = if report.purity_label.trim().is_empty() {
            "文件损坏或结构不完整".to_string()
        } else {
            report.purity_label.clone()
        };
        return ("corrupted", label);
    }

    if report.purity_verdict == "lossy" {
        let label = if report.purity_label.trim().is_empty() {
            "有损压缩音频".to_string()
        } else {
            report.purity_label.clone()
        };
        return ("lossy", label);
    }

    if let Some(spec) = report
        .spectrum
        .as_ref()
        .filter(|s| s.verdict == "lossyTranscode")
    {
        let label = if spec.verdict_label.trim().is_empty() {
            "疑似有损转码（17.5 kHz 以下截止）".to_string()
        } else {
            spec.verdict_label.clone()
        };
        return ("lossy", label);
    }

    if let Some(spec) = report
        .spectrum
        .as_ref()
        .filter(|s| s.verdict == "suspectedUpsample")
    {
        let label = if spec.verdict_label.trim().is_empty() {
            "疑似 44.1/48 kHz 升频（22 kHz 截止）".to_string()
        } else {
            spec.verdict_label.clone()
        };
        return ("suspectedUpsample", label);
    }

    if report.purity_verdict == "paddedContainer" {
        let label = if report.purity_label.trim().is_empty() {
            if report.container_bit_depth > report.effective_bit_depth
                && report.effective_bit_depth > 0
            {
                let pad = report.container_bit_depth - report.effective_bit_depth;
                format!(
                    "容器 {}-bit / 实测有效 {}-bit（低 {} 位补零）",
                    report.container_bit_depth, report.effective_bit_depth, pad
                )
            } else {
                "低位补零音频".to_string()
            }
        } else {
            report.purity_label.clone()
        };
        return ("paddedBitDepth", label);
    }

    if report.clipped_samples >= CLIPPED_SAMPLES_THRESHOLD {
        return (
            "clipped",
            format!("检测到 {} 个削波采样", report.clipped_samples),
        );
    }

    let label = if report.purity_label.trim().is_empty() {
        "无损音源检测正常".to_string()
    } else {
        report.purity_label.clone()
    };
    ("clean", label)
}

#[derive(Debug, Clone)]
struct CandidateTrack {
    album_id: String,
    album_title: String,
    album_artist: String,
    track: LocalTrack,
}

fn normalize_backing_path_key(raw: &str) -> String {
    raw.trim().replace('/', "\\").to_lowercase()
}

#[inline]
fn has_sacd_iso_scheme(raw: &str) -> bool {
    raw.as_bytes()
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"sacd-iso://"))
}

fn is_sacd_iso_virtual_track(track: &LocalTrack) -> bool {
    let fp = track.file_path.trim();
    if fp.is_empty() || has_sacd_iso_scheme(fp) {
        return true;
    }
    if track
        .cue_path
        .as_deref()
        .map(str::trim)
        .is_some_and(has_sacd_iso_scheme)
    {
        return true;
    }
    Path::new(fp)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
}

fn safe_duration_secs(track: &LocalTrack) -> f64 {
    if track.duration_secs.is_finite() && track.duration_secs > 0.0 {
        track.duration_secs
    } else {
        0.0
    }
}

/// Select up to 2 representative distinct tracks from an album (middle track + longest track),
/// preserving natural album track order.
fn pick_representative_album_tracks(distinct_tracks: Vec<LocalTrack>) -> Vec<LocalTrack> {
    if distinct_tracks.len() <= 2 {
        return distinct_tracks;
    }

    let mid_idx = distinct_tracks.len() / 2;
    let mut other_best_idx: Option<usize> = None;
    let mut other_best_dur = -1.0_f64;

    for (idx, track) in distinct_tracks.iter().enumerate() {
        if idx == mid_idx {
            continue;
        }
        let dur = safe_duration_secs(track);
        if dur > other_best_dur {
            other_best_dur = dur;
            other_best_idx = Some(idx);
        }
    }

    let second_idx = other_best_idx.unwrap_or(0);
    let (first, second) = if mid_idx <= second_idx {
        (mid_idx, second_idx)
    } else {
        (second_idx, mid_idx)
    };

    let mut selected = Vec::with_capacity(2);
    for (idx, track) in distinct_tracks.into_iter().enumerate() {
        if idx == first || idx == second {
            selected.push(track);
        }
    }
    selected
}

fn collect_target_albums(db: &Database, album_ids: Option<&[String]>) -> AppResult<Vec<LocalAlbum>> {
    match album_ids {
        Some(ids) => {
            let mut seen = HashSet::with_capacity(ids.len());
            let mut albums = Vec::with_capacity(ids.len());
            for raw_id in ids {
                let id = raw_id.trim();
                if id.is_empty() || !seen.insert(id.to_string()) {
                    continue;
                }
                if let Some(album) = db.get_local_album(id)? {
                    albums.push(album);
                }
            }
            Ok(albums)
        }
        None => db.list_local_albums(None, None, false),
    }
}

fn collect_candidate_tracks(
    db: &Database,
    albums: &[LocalAlbum],
    sample_per_album: bool,
    control: &BatchPurityControl,
) -> AppResult<Vec<CandidateTrack>> {
    let mut candidates = Vec::new();

    for album in albums {
        if control.is_cancelled() {
            break;
        }

        let album_tracks = db.get_album_tracks(&album.id)?;
        let mut seen_backing_files: HashSet<String> = HashSet::with_capacity(album_tracks.len());
        let mut distinct_tracks: Vec<LocalTrack> = Vec::with_capacity(album_tracks.len());

        for track in album_tracks {
            if is_sacd_iso_virtual_track(&track) {
                continue;
            }
            let file_key = normalize_backing_path_key(&track.file_path);
            if file_key.is_empty() || !seen_backing_files.insert(file_key) {
                continue;
            }
            distinct_tracks.push(track);
        }

        let chosen = if sample_per_album {
            pick_representative_album_tracks(distinct_tracks)
        } else {
            distinct_tracks
        };

        for track in chosen {
            candidates.push(CandidateTrack {
                album_id: album.id.clone(),
                album_title: album.title.clone(),
                album_artist: album.artist.clone(),
                track,
            });
        }
    }

    Ok(candidates)
}

fn fallback_unreadable_report(track: &LocalTrack, err: &AppError) -> MasterPurityReport {
    let label = match err {
        AppError::NotFound(_) => "音频文件缺失或路径失效".to_string(),
        _ => format!("文件无法读取（{err}）"),
    };
    let format = if track.format.trim().is_empty() {
        "AUDIO".to_string()
    } else {
        track.format.clone()
    };
    MasterPurityReport {
        file_path: track.file_path.clone(),
        format,
        container_bit_depth: track.bit_depth,
        effective_bit_depth: 0,
        purity_verdict: "corrupted".to_string(),
        purity_label: label,
        sample_rate: track.sample_rate,
        channels: track.channels,
        total_frames: 0,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: false,
        integrity_detail: err.to_string(),
        spectrum: None,
    }
}

fn audit_single_candidate(cand: &CandidateTrack) -> BatchPurityItem {
    let path = Path::new(cand.track.file_path.trim());
    let report = match purity::inspect_track_purity(path) {
        Ok(rep) => rep,
        Err(err) => fallback_unreadable_report(&cand.track, &err),
    };

    let (anomaly_code, summary_label) = classify_purity_anomaly(&report);

    let artist = if !cand.track.artist.trim().is_empty() {
        cand.track.artist.clone()
    } else {
        cand.album_artist.clone()
    };

    let track_title = if !cand.track.title.trim().is_empty() {
        cand.track.title.clone()
    } else {
        cand.album_title.clone()
    };

    let format = if !report.format.trim().is_empty() {
        report.format.clone()
    } else if !cand.track.format.trim().is_empty() {
        cand.track.format.clone()
    } else {
        "AUDIO".to_string()
    };

    let sample_rate = if report.sample_rate > 0 {
        report.sample_rate
    } else {
        cand.track.sample_rate
    };

    let cutoff_freq_hz = report.spectrum.as_ref().and_then(|s| s.cutoff_freq_hz);
    let spectrum_verdict = report
        .spectrum
        .as_ref()
        .map(|s| s.verdict.clone())
        .filter(|v| !v.is_empty());

    BatchPurityItem {
        album_id: cand.album_id.clone(),
        album_title: cand.album_title.clone(),
        artist,
        track_id: cand.track.id.clone(),
        track_title,
        file_path: cand.track.file_path.clone(),
        format,
        sample_rate,
        container_bit_depth: report.container_bit_depth,
        effective_bit_depth: report.effective_bit_depth,
        dynamic_range_dr: report.dynamic_range_dr,
        clipped_samples: report.clipped_samples,
        cutoff_freq_hz,
        spectrum_verdict,
        purity_verdict: report.purity_verdict,
        anomaly_kind: anomaly_code.to_string(),
        summary_label,
    }
}

fn anomaly_severity_rank(anomaly_kind: &str) -> u8 {
    match anomaly_kind {
        "corrupted" => 0,
        "lossy" => 1,
        "suspectedUpsample" => 2,
        "paddedBitDepth" => 3,
        "clipped" => 4,
        "clean" => 5,
        _ => 4,
    }
}

/// Run an offline, strictly read-only batch master purity & fake-upsample audit over selected
/// local albums (or the entire local library when `album_ids` is `None`).
pub fn run_batch_purity_audit<F>(
    db: &Database,
    album_ids: Option<&[String]>,
    sample_per_album: bool,
    control: &BatchPurityControl,
    on_progress: F,
) -> AppResult<BatchPurityReport>
where
    F: Fn(BatchPurityProgressEvent) + Send + Sync,
{
    if control.is_cancelled() {
        on_progress(BatchPurityProgressEvent {
            running: false,
            done: 0,
            total: 0,
            anomalies_found: 0,
            current_title: String::new(),
            progress: 0.0,
            cancelled: true,
        });
        return Ok(BatchPurityReport {
            cancelled: true,
            ..Default::default()
        });
    }

    let albums = collect_target_albums(db, album_ids)?;
    let candidates = collect_candidate_tracks(db, &albums, sample_per_album, control)?;
    let total = candidates.len() as u32;

    if control.is_cancelled() {
        on_progress(BatchPurityProgressEvent {
            running: false,
            done: 0,
            total,
            anomalies_found: 0,
            current_title: String::new(),
            progress: 0.0,
            cancelled: true,
        });
        return Ok(BatchPurityReport {
            cancelled: true,
            ..Default::default()
        });
    }

    if candidates.is_empty() {
        on_progress(BatchPurityProgressEvent {
            running: false,
            done: 0,
            total: 0,
            anomalies_found: 0,
            current_title: String::new(),
            progress: 100.0,
            cancelled: false,
        });
        return Ok(BatchPurityReport::default());
    }

    on_progress(BatchPurityProgressEvent {
        running: true,
        done: 0,
        total,
        anomalies_found: 0,
        current_title: String::new(),
        progress: 0.0,
        cancelled: false,
    });

    let worker_count = candidates.len().min(MAX_BATCH_PURITY_WORKERS).max(1);
    let candidates_ref: &[CandidateTrack] = &candidates;
    let on_progress_ref: &F = &on_progress;
    let next_idx = AtomicUsize::new(0);
    let done_count = AtomicU32::new(0);
    let anomalies_count = AtomicU32::new(0);
    let progress_gate = Mutex::new(Instant::now() - Duration::from_millis(200));

    let next_idx_ref = &next_idx;
    let done_count_ref = &done_count;
    let anomalies_count_ref = &anomalies_count;
    let progress_gate_ref = &progress_gate;

    let worker_chunks: Vec<Vec<(usize, BatchPurityItem)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    if control.is_cancelled() {
                        break;
                    }
                    let idx = next_idx_ref.fetch_add(1, Ordering::SeqCst);
                    if idx >= candidates_ref.len() {
                        break;
                    }
                    if control.is_cancelled() {
                        break;
                    }

                    let item = audit_single_candidate(&candidates_ref[idx]);
                    if item.anomaly_kind != "clean" {
                        anomalies_count_ref.fetch_add(1, Ordering::SeqCst);
                    }
                    let done = done_count_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let anomalies = anomalies_count_ref.load(Ordering::SeqCst);

                    if let Ok(mut last_ts) = progress_gate_ref.lock() {
                        let now = Instant::now();
                        if done == 1
                            || done >= total
                            || now.duration_since(*last_ts) >= PROGRESS_THROTTLE_INTERVAL
                        {
                            *last_ts = now;
                            let pct = ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                            on_progress_ref(BatchPurityProgressEvent {
                                running: true,
                                done,
                                total,
                                anomalies_found: anomalies,
                                current_title: format!(
                                    "{} - {}",
                                    item.album_title, item.track_title
                                ),
                                progress: pct,
                                cancelled: control.is_cancelled(),
                            });
                        }
                    }

                    local.push((idx, item));
                }
                local
            }));
        }

        let mut collected = Vec::with_capacity(worker_count);
        for handle in handles {
            if let Ok(chunk) = handle.join() {
                collected.push(chunk);
            }
        }
        collected
    });

    let total_scanned: usize = worker_chunks.iter().map(Vec::len).sum();
    let mut indexed_items: Vec<(usize, BatchPurityItem)> = Vec::with_capacity(total_scanned);
    for chunk in worker_chunks {
        indexed_items.extend(chunk);
    }

    // Deterministic anomalies-first sort preserving album/track scan order within each tier.
    indexed_items.sort_by(|(idx_a, item_a), (idx_b, item_b)| {
        anomaly_severity_rank(&item_a.anomaly_kind)
            .cmp(&anomaly_severity_rank(&item_b.anomaly_kind))
            .then_with(|| idx_a.cmp(idx_b))
    });

    let mut clean_count: u32 = 0;
    let mut upsample_count: u32 = 0;
    let mut padded_count: u32 = 0;
    let mut clipped_count: u32 = 0;
    let mut corrupted_count: u32 = 0;
    let mut anomalies_found: u32 = 0;

    let mut items = Vec::with_capacity(indexed_items.len());
    for (_, item) in indexed_items {
        match item.anomaly_kind.as_str() {
            "clean" => clean_count += 1,
            "suspectedUpsample" => {
                upsample_count += 1;
                anomalies_found += 1;
            }
            "paddedBitDepth" => {
                padded_count += 1;
                anomalies_found += 1;
            }
            "clipped" => {
                clipped_count += 1;
                anomalies_found += 1;
            }
            "corrupted" => {
                corrupted_count += 1;
                anomalies_found += 1;
            }
            _ => {
                anomalies_found += 1;
            }
        }
        items.push(item);
    }

    let scanned_tracks = items.len() as u32;
    let cancelled = control.is_cancelled();
    let final_progress = if cancelled {
        if total > 0 {
            ((scanned_tracks as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    } else {
        100.0
    };

    on_progress(BatchPurityProgressEvent {
        running: false,
        done: scanned_tracks,
        total,
        anomalies_found,
        current_title: String::new(),
        progress: final_progress,
        cancelled,
    });

    Ok(BatchPurityReport {
        scanned_tracks,
        clean_count,
        upsample_count,
        padded_count,
        clipped_count,
        corrupted_count,
        cancelled,
        items,
    })
}

fn push_rfc4180_csv_field(out: &mut String, value: &str) {
    let needs_quotes = value.contains([',', '"', '\r', '\n'])
        || value.starts_with(' ')
        || value.ends_with(' ');
    if needs_quotes {
        out.push('"');
        for ch in value.chars() {
            if ch == '"' {
                out.push_str("\"\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(value);
    }
}

/// Export batch purity audit items as a UTF-8 with BOM (`\u{FEFF}`) RFC 4180 CSV file with
/// Chinese headers so Microsoft Excel on Windows opens CJK text with zero garbling.
pub fn export_batch_purity_csv(items: &[BatchPurityItem], output_path: &Path) -> AppResult<String> {
    if output_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput("CSV 导出路径不能为空".to_string()));
    }

    let target_path: PathBuf = if output_path.is_dir() {
        output_path.join("HiResDesk-Purity-Audit.csv")
    } else {
        output_path.to_path_buf()
    };

    if let Some(parent) = target_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let mut csv = String::with_capacity(CSV_HEADER_LINE.len() + items.len() * 140);
    csv.push_str(CSV_HEADER_LINE);

    for item in items {
        let dr_str = item
            .dynamic_range_dr
            .map(|dr| dr.to_string())
            .unwrap_or_default();
        let cutoff_str = item
            .cutoff_freq_hz
            .map(|hz| hz.to_string())
            .unwrap_or_default();
        let verdict_text = if item.summary_label.trim().is_empty() {
            item.anomaly_kind.as_str()
        } else {
            item.summary_label.as_str()
        };

        push_rfc4180_csv_field(&mut csv, &item.album_title);
        csv.push(',');
        push_rfc4180_csv_field(&mut csv, &item.artist);
        csv.push(',');
        push_rfc4180_csv_field(&mut csv, &item.track_title);
        csv.push(',');
        push_rfc4180_csv_field(&mut csv, &item.format);
        csv.push(',');
        csv.push_str(&item.sample_rate.to_string());
        csv.push(',');
        csv.push_str(&item.container_bit_depth.to_string());
        csv.push(',');
        csv.push_str(&item.effective_bit_depth.to_string());
        csv.push(',');
        csv.push_str(&dr_str);
        csv.push(',');
        csv.push_str(&item.clipped_samples.to_string());
        csv.push(',');
        csv.push_str(&cutoff_str);
        csv.push(',');
        push_rfc4180_csv_field(&mut csv, verdict_text);
        csv.push(',');
        push_rfc4180_csv_field(&mut csv, &item.file_path);
        csv.push_str("\r\n");
    }

    fs::write(&target_path, csv.as_bytes())?;
    Ok(target_path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::spectrum_audit::UltrasonicSpectrumReport;
    use std::io::Write;
    use tempfile::tempdir;

    fn write_test_wav(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        raw_payload: &[u8],
    ) {
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
        let data_size = raw_payload.len() as u32;
        let riff_size = 36 + data_size;

        let mut f = fs::File::create(path).expect("create synthetic wav");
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
        f.write_all(raw_payload).unwrap();
    }

    fn build_native_96k_24bit_payload(frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * 6);
        for i in 0..frames {
            let t = (i as f64) / 96_000.0;
            let sig = 0.35 * (std::f64::consts::TAU * 9_500.0 * t).sin()
                + 0.18 * (std::f64::consts::TAU * 31_000.0 * t).sin();
            let s = ((sig * 8_388_607.0).round() as i32) | 1;
            let b = s.to_le_bytes();
            out.extend_from_slice(&b[0..3]);
            out.extend_from_slice(&b[0..3]);
        }
        out
    }

    fn build_upsampled_96k_24bit_payload(frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * 6);
        for i in 0..frames {
            let t = (i as f64) / 96_000.0;
            let sig = 0.45 * (std::f64::consts::TAU * 8_200.0 * t).sin();
            let mut s = (sig * 8_388_607.0).round() as i32;
            if i == 0 {
                s |= 1; // Ensure low byte is non-zero so container is true 24-bit, isolating upsample verdict
            }
            let b = s.to_le_bytes();
            out.extend_from_slice(&b[0..3]);
            out.extend_from_slice(&b[0..3]);
        }
        out
    }

    fn build_padded_44k_24bit_payload(frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * 6);
        for i in 0..frames {
            let t = (i as f64) / 44_100.0;
            let sig = 0.35 * (std::f64::consts::TAU * 7_500.0 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 19_200.0 * t).sin();
            let s16 = (sig * 32_767.0).round() as i16;
            let b16 = s16.to_le_bytes();
            // Zero-pad LSB in 24-bit LE container: [0x00, lo16, hi16]
            let frame_sample = [0u8, b16[0], b16[1]];
            out.extend_from_slice(&frame_sample);
            out.extend_from_slice(&frame_sample);
        }
        out
    }

    fn make_test_album(id: &str, title: &str, artist: &str, folder: &Path) -> LocalAlbum {
        LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: "FLAC 24/96".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: folder.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 180.0,
            is_favorite: false,
            added_at: 1_700_000_000,
            ..Default::default()
        }
    }

    fn make_test_track(
        id: &str,
        album_id: &str,
        track_no: u32,
        title: &str,
        file_path: &str,
        cue_path: Option<String>,
        duration_secs: f64,
    ) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: album_id.to_string(),
            disc_no: 1,
            track_no,
            title: title.to_string(),
            artist: String::new(),
            file_path: file_path.to_string(),
            cue_path,
            start_secs: 0.0,
            end_secs: None,
            duration_secs,
            format: "WAV".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 4608,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    #[test]
    fn classify_purity_anomaly_respects_priority_ladder() {
        let mut base = MasterPurityReport {
            file_path: "track.flac".to_string(),
            format: "FLAC".to_string(),
            container_bit_depth: 24,
            effective_bit_depth: 24,
            purity_verdict: "trueMaster".to_string(),
            purity_label: "24-bit 原生无损".to_string(),
            sample_rate: 96_000,
            channels: 2,
            total_frames: 96_000,
            dynamic_range_dr: Some(12),
            peak_dbfs: Some(-1.0),
            rms_dbfs: Some(-14.0),
            clipped_samples: 0,
            integrity_ok: true,
            integrity_detail: "OK".to_string(),
            spectrum: Some(UltrasonicSpectrumReport {
                verdict: "nativeHiRes".to_string(),
                verdict_label: "高解析无损".to_string(),
                ..Default::default()
            }),
        };

        assert_eq!(classify_purity_anomaly(&base).0, "clean");

        // 5. Clipped (>= 64 samples)
        base.clipped_samples = 128;
        let (kind, label) = classify_purity_anomaly(&base);
        assert_eq!(kind, "clipped");
        assert!(label.contains("128"));

        // 4. Padded container overrides clipped
        base.purity_verdict = "paddedContainer".to_string();
        base.purity_label = "容器 24-bit / 实测有效 16-bit（低 8 位补零）".to_string();
        assert_eq!(classify_purity_anomaly(&base).0, "paddedBitDepth");

        // 3. Suspected upsample overrides padded container
        base.spectrum.as_mut().unwrap().verdict = "suspectedUpsample".to_string();
        base.spectrum.as_mut().unwrap().verdict_label = "疑似升频".to_string();
        assert_eq!(
            classify_purity_anomaly(&base),
            ("suspectedUpsample", "疑似升频".to_string())
        );

        // 2. Lossy transcode / lossy overrides suspected upsample
        base.spectrum.as_mut().unwrap().verdict = "lossyTranscode".to_string();
        base.spectrum.as_mut().unwrap().verdict_label = "疑似有损转码".to_string();
        assert_eq!(
            classify_purity_anomaly(&base),
            ("lossy", "疑似有损转码".to_string())
        );

        // 1. Corrupted / !integrity_ok overrides everything
        base.integrity_ok = false;
        base.purity_label = "文件截断".to_string();
        assert_eq!(
            classify_purity_anomaly(&base),
            ("corrupted", "文件截断".to_string())
        );
    }

    #[test]
    fn batch_audit_deduplicates_cue_skips_sacd_sorts_anomalies_and_exports_bom_csv() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Album 1: Whole-disc CUE sharing 1 clean 96k/24b WAV across 3 CUE tracks + 1 SACD ISO track
        let alb1_dir = dir.path().join("alb1");
        fs::create_dir_all(&alb1_dir).unwrap();
        let cue_wav = alb1_dir.join("CDImage.wav");
        write_test_wav(&cue_wav, 96_000, 2, 24, &build_native_96k_24bit_payload(4096));
        let cue_wav_str = cue_wav.to_string_lossy().into_owned();
        let cue_sheet_str = alb1_dir.join("CDImage.cue").to_string_lossy().into_owned();

        let alb1 = make_test_album("alb-1", "Clean CUE Master", "Audiophile Quartet", &alb1_dir);
        db.upsert_local_album(&alb1).unwrap();
        db.replace_album_tracks(
            &alb1.id,
            &[
                make_test_track(
                    "t-1",
                    &alb1.id,
                    1,
                    "Movement I",
                    &cue_wav_str,
                    Some(cue_sheet_str.clone()),
                    210.0,
                ),
                make_test_track(
                    "t-2",
                    &alb1.id,
                    2,
                    "Movement II",
                    &cue_wav_str,
                    Some(cue_sheet_str.clone()),
                    240.0,
                ),
                make_test_track(
                    "t-3",
                    &alb1.id,
                    3,
                    "Movement III",
                    &cue_wav_str,
                    Some(cue_sheet_str),
                    195.0,
                ),
                make_test_track(
                    "t-sacd",
                    &alb1.id,
                    4,
                    "SACD Layer",
                    &alb1_dir.join("disc.iso").to_string_lossy(),
                    Some("sacd-iso://track/1".to_string()),
                    300.0,
                ),
            ],
        )
        .unwrap();

        // Album 2: Contains 1 fake upsampled 96k WAV and 1 zero-padded 24-bit WAV
        let alb2_dir = dir.path().join("alb2");
        fs::create_dir_all(&alb2_dir).unwrap();
        let upsample_wav = alb2_dir.join("01_upsampled.wav");
        let padded_wav = alb2_dir.join("02_padded.wav");
        write_test_wav(
            &upsample_wav,
            96_000,
            2,
            24,
            &build_upsampled_96k_24bit_payload(4096),
        );
        write_test_wav(
            &padded_wav,
            44_100,
            2,
            24,
            &build_padded_44k_24bit_payload(4096),
        );

        let alb2 = make_test_album("alb-2", "经典母带, \"特别版\"", "陈佳", &alb2_dir);
        db.upsert_local_album(&alb2).unwrap();
        db.replace_album_tracks(
            &alb2.id,
            &[
                make_test_track(
                    "t-up",
                    &alb2.id,
                    1,
                    "升频曲目",
                    &upsample_wav.to_string_lossy(),
                    None,
                    200.0,
                ),
                make_test_track(
                    "t-pad",
                    &alb2.id,
                    2,
                    "补零曲目",
                    &padded_wav.to_string_lossy(),
                    None,
                    220.0,
                ),
            ],
        )
        .unwrap();

        let ctl = BatchPurityControl::new();
        let events: Mutex<Vec<BatchPurityProgressEvent>> = Mutex::new(Vec::new());
        let report = run_batch_purity_audit(&db, None, false, &ctl, |ev| {
            events.lock().unwrap().push(ev);
        })
        .unwrap();

        // 1 deduplicated CUE WAV + 2 tracks in Album 2 = 3 scanned tracks (SACD ISO skipped)
        assert!(!report.cancelled);
        assert_eq!(report.scanned_tracks, 3);
        assert_eq!(report.clean_count, 1);
        assert_eq!(report.upsample_count, 1);
        assert_eq!(report.padded_count, 1);
        assert_eq!(report.clipped_count, 0);
        assert_eq!(report.corrupted_count, 0);

        // Anomalies sorted strictly ahead of clean tracks
        assert_eq!(report.items[0].anomaly_kind, "suspectedUpsample");
        assert_eq!(report.items[1].anomaly_kind, "paddedBitDepth");
        assert_eq!(report.items[2].anomaly_kind, "clean");

        let logged = events.lock().unwrap();
        assert!(!logged.is_empty());
        let last_ev = logged.last().unwrap();
        assert!(!last_ev.running);
        assert_eq!(last_ev.done, 3);
        assert_eq!(last_ev.anomalies_found, 2);

        // Verify UTF-8 BOM + RFC 4180 CSV escaping for CJK, commas, and double quotes
        let csv_path = dir.path().join("export").join("purity_report.csv");
        let written = export_batch_purity_csv(&report.items, &csv_path).unwrap();
        assert_eq!(Path::new(&written), csv_path.as_path());

        let raw_bytes = fs::read(&csv_path).unwrap();
        assert!(raw_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        let text = String::from_utf8(raw_bytes).unwrap();
        assert!(text.contains(
            "专辑,艺人,曲目,格式,采样率(Hz),容器位深,有效位深,动态范围(DR),削波采样,频谱截断(Hz),检测结论,文件路径\r\n"
        ));
        assert!(text.contains("\"经典母带, \"\"特别版\"\"\",陈佳,升频曲目,WAV,96000,24,24,"));

        // Verify pre-cancelled control token exits immediately and cleanly, and reset() restores scanning
        ctl.cancel();
        assert!(ctl.is_cancelled());
        let cancelled_rep = run_batch_purity_audit(&db, None, true, &ctl, |_| {}).unwrap();
        assert!(cancelled_rep.cancelled);
        assert_eq!(cancelled_rep.scanned_tracks, 0);

        ctl.reset();
        assert!(!ctl.is_cancelled());

        // Verify camelCase JSON contract for IPC types and event constant
        assert_eq!(BATCH_PURITY_PROGRESS_EVENT, "library:batch-purity-progress");
        let report_json = serde_json::to_string(&report).unwrap();
        assert!(report_json.contains("\"scannedTracks\":3"));
        assert!(report_json.contains("\"cleanCount\":1"));
        assert!(report_json.contains("\"upsampleCount\":1"));
        assert!(report_json.contains("\"paddedCount\":1"));
        assert!(report_json.contains("\"anomalyKind\":\"suspectedUpsample\""));
        assert!(report_json.contains("\"containerBitDepth\":24"));
        assert!(report_json.contains("\"effectiveBitDepth\":16"));
    }

    #[test]
    fn sample_per_album_picks_at_most_two_representative_tracks() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();
        let alb_dir = dir.path().join("multi_track_album");
        fs::create_dir_all(&alb_dir).unwrap();

        let alb = make_test_album("alb-sample", "Five Tracks", "Artist", &alb_dir);
        db.upsert_local_album(&alb).unwrap();

        let mut tracks = Vec::new();
        let durations = [120.0, 180.0, 210.0, 360.0, 150.0];
        for (i, &dur) in durations.iter().enumerate() {
            let p = alb_dir.join(format!("{:02}.wav", i + 1));
            write_test_wav(&p, 96_000, 2, 24, &build_native_96k_24bit_payload(2048));
            tracks.push(make_test_track(
                &format!("tr-{}", i + 1),
                &alb.id,
                (i + 1) as u32,
                &format!("Track {}", i + 1),
                &p.to_string_lossy(),
                None,
                dur,
            ));
        }
        db.replace_album_tracks(&alb.id, &tracks).unwrap();

        let ctl = BatchPurityControl::new();
        let sampled = run_batch_purity_audit(
            &db,
            Some(&[alb.id.clone()]),
            true,
            &ctl,
            |_| {},
        )
        .unwrap();

        assert_eq!(sampled.scanned_tracks, 2);
        let scanned_ids: Vec<&str> = sampled.items.iter().map(|i| i.track_id.as_str()).collect();
        // Middle track is index 2 ("tr-3", 210s) and longest track is index 3 ("tr-4", 360s)
        assert_eq!(scanned_ids, vec!["tr-3", "tr-4"]);
    }
}
