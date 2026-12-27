//! Fast read-only 16..=128-bar acoustic waveform peak envelope extractor with 32-entry LRU cache.
//!
//! Strictly offline & read-only — zero audio playback pipeline intrusion:
//! - `.wav` / `.wave` (RIFF / RF64): parses `fmt ` + `data` chunks and seeks evenly spaced 4 KiB
//!   windows over the requested `[start_secs, end_secs]` sub-range to compute true 8/16/24/32-bit
//!   integer PCM & 32/64-bit IEEE float amplitude peaks.
//! - `.aiff` / `.aif` (FORM AIFF / AIFC): parses `COMM` + `SSND` chunks (`NONE`/`twos`/`sowt`/
//!   `fl32`/`fl64`) and computes true PCM amplitude peaks over `[start_secs, end_secs]`.
//! - `.dsf` (4096 B channel-plane aligned, LSB-first), `.dff` (interleaved, MSB-first), and
//!   Scarlett Book SACD `.iso` / `sacd-iso://track/N?path=...`: decodes real 1-bit DSD blocks
//!   through the multi-stage CIC5 + Blackman-windowed sinc FIR audible baseband low-pass decimator
//!   (`44.1 / 48 kHz`) for true dynamic musical envelopes without flat SDM-noise brick walls.
//! - ALL standalone & `.cue` sub-range `.flac` / `.m4a` / `.alac` / `.mp3` / `.ogg` / `.oga`
//!   files decode real Symphonia audio samples for their 128-bar envelope.
//! - Zero synthetic `sin()` or `fallback_organic_contour` fake waveforms anywhere.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use lofty::file::AudioFile;
use lofty::probe::Probe as LoftyProbe;
use once_cell::sync::Lazy;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::audio::sacd_iso::{inspect_sacd_iso, is_sacd_iso_file, SacdIsoInfo};
use crate::error::{AppError, AppResult};
use crate::forensic::purity::decode_ieee_extended_80;
use crate::forensic::spectrum_fft;
pub use crate::models::WaveformEnvelope;

const MIN_BAR_COUNT: usize = 16;
const MAX_BAR_COUNT: usize = 128;
/// Strictly bounded 32-entry LRU cache to keep memory footprint tiny on 4GB RAM DAPs.
const WAVEFORM_CACHE_MAX_ENTRIES: usize = 32;
const WAV_WINDOW_BYTES: usize = 4096;
const GENERIC_WINDOW_BYTES: usize = 2048;
const SACD_SECTOR_PAYLOAD_BYTES: usize = 2048;
const SACD_MASTER_TOC_LSN: u64 = 510;
const SYMPHONIA_SEQUENTIAL_MAX_SECS: f64 = 15.0;
const SYMPHONIA_MAX_SEEK_PROBES: usize = 64;
const DSD_WAVEFORM_MAX_BYTES_PER_BAR: usize = 128 * 1024;
const DSD_WAVEFORM_TARGET_AUDIO_SAMPLES: usize = 768;
const MAX_WAVEFORM_CHANNELS: usize = 16;
const MAX_WAVEFORM_PACKET_CAP: usize = 65_536;
const MIN_PEAK_LEVEL: f32 = 0.14;

/// Persistent SQLite `waveform_cache` key descriptor:
/// `(file_path, cue_path, start_secs_ms, end_secs_ms, mtime_secs, size_bytes)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WaveformCacheId {
    pub file_path: String,
    pub cue_path: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub mtime_secs: u64,
    pub size_bytes: u64,
}

/// Cache key: `(normalized_path, cue_key, bar_count, start_ms, end_ms)`.
type WaveformCacheKey = (String, String, usize, u64, u64);

static WAVEFORM_CACHE: Lazy<Mutex<HashMap<WaveformCacheKey, (u64, u64, u64, WaveformEnvelope)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

static CACHE_ACCESS_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_cache_tick() -> u64 {
    CACHE_ACCESS_COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn file_mtime_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Build a canonical cache key `(file_path, cue_path, start_ms, end_ms, mtime_secs, size_bytes)`
/// suitable for persisting 128-bar waveform envelopes in SQLite `waveform_cache`.
pub fn build_waveform_cache_key(
    file_path: &Path,
    cue_path: Option<&str>,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> WaveformCacheId {
    let sacd = resolve_sacd_target_with_cue(file_path, cue_path);
    let target_disk_path = sacd
        .as_ref()
        .map(|s| s.iso_path.as_path())
        .unwrap_or(file_path);
    let (mtime_secs, size_bytes) = fs::metadata(target_disk_path)
        .map(|m| (file_mtime_secs(&m), m.len()))
        .unwrap_or((0, 0));
    let (_, _, start_ms, end_ms, _) = sanitize_time_range(start_secs, end_secs);
    let norm_file = normalize_cache_path(
        &target_disk_path.to_string_lossy(),
        sacd.as_ref().and_then(|s| s.track_no),
    );
    let norm_cue = cue_path
        .map(|s| s.trim().replace('\\', "/").to_ascii_lowercase())
        .unwrap_or_default();
    WaveformCacheId {
        file_path: norm_file,
        cue_path: norm_cue,
        start_ms,
        end_ms,
        mtime_secs,
        size_bytes,
    }
}

fn normalize_cache_path(raw: &str, sacd_track_no: Option<u32>) -> String {
    let mut norm = raw.trim().replace('\\', "/").to_ascii_lowercase();
    if let Some(tno) = sacd_track_no {
        if !norm.contains("#track=") && !norm.contains("?track=") {
            norm.push_str(&format!("#track={tno}"));
        }
    }
    norm
}

fn sanitize_time_range(
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> (Option<f64>, Option<f64>, u64, u64, bool) {
    let start_opt = start_secs.filter(|s| s.is_finite() && *s > 0.0);
    let end_opt = end_secs
        .filter(|e| e.is_finite() && *e > 0.0)
        .filter(|&e| start_opt.map_or(true, |s| e > s));
    let has_subrange = start_opt.is_some() || end_opt.is_some();
    let start_ms = start_opt
        .map(|s| (s * 1000.0).round() as u64)
        .unwrap_or(0);
    let end_ms = end_opt
        .map(|e| (e * 1000.0).round() as u64)
        .unwrap_or(u64::MAX);
    (start_opt, end_opt, start_ms, end_ms, has_subrange)
}

fn lookup_cached_envelope(
    cache_key: &WaveformCacheKey,
    file_size: u64,
    mtime_secs: u64,
) -> Option<WaveformEnvelope> {
    let mut guard = WAVEFORM_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = guard.get_mut(cache_key)?;
    if entry.1 != file_size || entry.2 != mtime_secs {
        guard.remove(cache_key);
        return None;
    }
    entry.0 = next_cache_tick();
    Some(entry.3.clone())
}

fn insert_cached_envelope(
    cache_key: WaveformCacheKey,
    file_size: u64,
    mtime_secs: u64,
    envelope: WaveformEnvelope,
) {
    let mut guard = WAVEFORM_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while guard.len() >= WAVEFORM_CACHE_MAX_ENTRIES && !guard.contains_key(&cache_key) {
        let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, (tick, _, _, _))| *tick)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        guard.remove(&oldest_key);
    }
    guard.insert(cache_key, (next_cache_tick(), file_size, mtime_secs, envelope));
}

/// Drop cached waveform envelopes under low-memory pressure (`onTrimMemory`).
pub fn clear_waveform_cache() {
    let mut guard = WAVEFORM_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.clear();
}

// ============================================================================
// SACD `.iso` & `sacd-iso://` Virtual URI Resolution + 1-Bit PDM Sector Sampler
// ============================================================================

#[derive(Debug, Clone)]
struct ResolvedSacdTarget {
    iso_path: PathBuf,
    track_no: Option<u32>,
}

fn normalize_uri_file_path(raw_candidate: &str) -> PathBuf {
    let trimmed = raw_candidate.trim();
    let direct = PathBuf::from(trimmed);
    if direct.exists() {
        return direct;
    }

    let strip_win_slash = |s: &str| -> String {
        let bytes = s.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            s[1..].to_string()
        } else {
            s.to_string()
        }
    };

    let win_adjusted = PathBuf::from(strip_win_slash(trimmed));
    if win_adjusted.exists() {
        return win_adjusted;
    }

    if let Ok(decoded) = urlencoding::decode(trimmed) {
        let dec_adj = PathBuf::from(strip_win_slash(decoded.as_ref()));
        if dec_adj.exists() {
            return dec_adj;
        }
        return dec_adj;
    }

    win_adjusted
}

fn parse_track_param_from_tail(tail: &str) -> Option<u32> {
    let cleaned = tail.trim().trim_start_matches(['#', '?', '&']);
    if cleaned.is_empty() {
        return None;
    }
    if let Ok(n) = cleaned.parse::<u32>() {
        if n > 0 {
            return Some(n);
        }
    }
    for part in cleaned.split(['&', '#', '?']) {
        let part = part.trim();
        if let Some(val) = part
            .strip_prefix("track=")
            .or_else(|| part.strip_prefix("TRACK="))
            .or_else(|| part.strip_prefix("trackNo="))
            .or_else(|| part.strip_prefix("t="))
        {
            let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn split_path_and_track_suffix(input: &str) -> (String, Option<u32>) {
    if let Some(idx) = input.rfind('#') {
        if let Some(tno) = parse_track_param_from_tail(&input[idx + 1..]) {
            return (input[..idx].to_string(), Some(tno));
        }
    }
    if let Some(idx) = input.rfind('?') {
        if let Some(tno) = parse_track_param_from_tail(&input[idx + 1..]) {
            return (input[..idx].to_string(), Some(tno));
        }
    }
    let lower = input.to_ascii_lowercase();
    if let Some(iso_pos) = lower.rfind(".iso/") {
        let after_slash = &input[iso_pos + 5..];
        if let Ok(tno) = after_slash.trim_matches('/').parse::<u32>() {
            if tno > 0 {
                return (input[..iso_pos + 4].to_string(), Some(tno));
            }
        }
    }
    if let Some(iso_pos) = lower.rfind(".iso::") {
        let after_sep = &input[iso_pos + 6..];
        if let Ok(tno) = after_sep.trim().parse::<u32>() {
            if tno > 0 {
                return (input[..iso_pos + 4].to_string(), Some(tno));
            }
        }
    }
    (input.to_string(), None)
}

fn resolve_sacd_target_with_cue(
    path: &Path,
    cue_path: Option<&str>,
) -> Option<ResolvedSacdTarget> {
    // Prefer `cue_path` when it encodes `sacd-iso://track/N?path=...` or `sacd-iso://track/N`
    if let Some(raw_cue) = cue_path.map(str::trim).filter(|s| !s.is_empty()) {
        if raw_cue
            .get(..11)
            .is_some_and(|p| p.eq_ignore_ascii_case("sacd-iso://"))
        {
            let parsed = resolve_sacd_target(Path::new(raw_cue));
            if let Some(mut target) = parsed {
                let has_real_iso = target
                    .iso_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                    && !target
                        .iso_path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with("sacd-iso://");
                if !has_real_iso {
                    if let Some(from_file) = resolve_sacd_target(path) {
                        target.iso_path = from_file.iso_path;
                    } else {
                        target.iso_path = path.to_path_buf();
                    }
                }
                return Some(target);
            }
        }
    }
    resolve_sacd_target(path)
}

fn resolve_sacd_target(path: &Path) -> Option<ResolvedSacdTarget> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("sacd-iso://") {
        let mut rest = &trimmed["sacd-iso://".len()..];
        if rest
            .as_bytes()
            .get(..10)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"localhost/"))
        {
            rest = &rest[9..];
        }

        // Pattern A: `sacd-iso://track/<N>?path=<iso>` or `sacd-iso://track/<N>|<iso>`
        if rest
            .as_bytes()
            .get(..6)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"track/"))
        {
            let after_track = &rest[6..];
            let digit_len = after_track
                .bytes()
                .take_while(|b| b.is_ascii_digit())
                .count();
            let track_no = (digit_len > 0)
                .then(|| after_track[..digit_len].parse::<u32>().ok())
                .flatten()
                .filter(|&n| n > 0);
            let remainder = after_track[digit_len..].trim_start_matches('/');
            if let Some(stripped_pipe) = remainder
                .strip_prefix('|')
                .or_else(|| remainder.strip_prefix('#'))
            {
                if !stripped_pipe.trim().is_empty() {
                    return Some(ResolvedSacdTarget {
                        iso_path: normalize_uri_file_path(stripped_pipe),
                        track_no,
                    });
                }
            }
            if let Some(q_stripped) = remainder.strip_prefix('?') {
                for kv in q_stripped.split('&') {
                    if let Some((k, v)) = kv.split_once('=') {
                        if k.eq_ignore_ascii_case("path")
                            || k.eq_ignore_ascii_case("file")
                            || k.eq_ignore_ascii_case("iso")
                        {
                            return Some(ResolvedSacdTarget {
                                iso_path: normalize_uri_file_path(v),
                                track_no,
                            });
                        }
                    }
                }
            }
            return Some(ResolvedSacdTarget {
                iso_path: PathBuf::from(trimmed),
                track_no,
            });
        }

        // Pattern B: `sacd-iso:///storage/.../Album.iso#track=2`
        let (path_part, track_no) = split_path_and_track_suffix(rest);
        return Some(ResolvedSacdTarget {
            iso_path: normalize_uri_file_path(&path_part),
            track_no,
        });
    }

    // Pattern C: `/storage/.../Album.iso#track=2` or `?track=2`
    if !path.is_file() && (lower.contains(".iso#") || lower.contains(".iso?") || lower.contains(".iso/")) {
        let (path_part, track_no) = split_path_and_track_suffix(trimmed);
        if track_no.is_some() || path_part.to_ascii_lowercase().ends_with(".iso") {
            return Some(ResolvedSacdTarget {
                iso_path: normalize_uri_file_path(&path_part),
                track_no,
            });
        }
    }

    // Pattern D: Plain `.iso` file on disk
    let is_iso_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("iso"));
    if is_iso_ext && is_sacd_iso_file(path) {
        return Some(ResolvedSacdTarget {
            iso_path: path.to_path_buf(),
            track_no: None,
        });
    }

    None
}

fn detect_sacd_sector_geometry(file: &mut File, file_size: u64) -> (u64, u64) {
    for (sector_size, header_skip) in [(2048u64, 0u64), (2064u64, 12u64)] {
        let toc_offset = SACD_MASTER_TOC_LSN * sector_size + header_skip;
        if toc_offset + 8 <= file_size {
            let mut sig = [0u8; 8];
            if read_window_bytes(file, toc_offset, &mut sig).ok() == Some(8) && &sig == b"SACDMTOC"
            {
                return (sector_size, header_skip);
            }
        }
    }
    (2048, 0)
}

fn select_sacd_lsn_window(
    info: &SacdIsoInfo,
    track_no: Option<u32>,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<(u32, u32)> {
    if let Some(tno) = track_no {
        let track = info
            .tracks
            .iter()
            .find(|t| t.track_no == tno)
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "SACD ISO '{}' 中未找到第 {} 轨",
                    info.iso_path, tno
                ))
            })?;
        let base_start = track.start_lsn;
        let base_len = track.length_lsn.max(1);
        if (start_opt.is_some() || end_opt.is_some()) && track.duration_secs > 0.0 {
            let s = start_opt.unwrap_or(0.0).clamp(0.0, track.duration_secs);
            let e = end_opt
                .unwrap_or(track.duration_secs)
                .clamp(s, track.duration_secs);
            if e > s && s < track.duration_secs {
                let r0 = s / track.duration_secs;
                let r1 = e / track.duration_secs;
                let sub_off = ((base_len as f64) * r0).floor() as u32;
                let sub_end = (((base_len as f64) * r1).ceil() as u32)
                    .clamp(sub_off.saturating_add(1), base_len);
                return Ok((
                    base_start.saturating_add(sub_off),
                    sub_end.saturating_sub(sub_off).max(1),
                ));
            }
        }
        return Ok((base_start, base_len));
    }

    if start_opt.is_some() || end_opt.is_some() {
        let req_start = start_opt.unwrap_or(0.0).max(0.0);
        let mut cum_secs = 0.0_f64;
        for t in &info.tracks {
            let dur = t.duration_secs.max(0.0);
            let t_start = cum_secs;
            let t_end = cum_secs + dur;
            cum_secs = t_end;
            if dur <= 0.0 {
                continue;
            }
            // Exact or overlapping match against disc timeline
            if req_start >= t_start - 0.5 && req_start < t_end - 0.05 {
                let local_s = (req_start - t_start).clamp(0.0, dur);
                let local_e = end_opt
                    .map(|e| (e - t_start).clamp(local_s, dur))
                    .unwrap_or(dur);
                let r0 = local_s / dur;
                let r1 = (local_e / dur).max(r0);
                let off0 = ((t.length_lsn as f64) * r0).floor() as u32;
                let off1 = (((t.length_lsn as f64) * r1).ceil() as u32)
                    .clamp(off0.saturating_add(1), t.length_lsn.max(1));
                return Ok((
                    t.start_lsn.saturating_add(off0),
                    off1.saturating_sub(off0).max(1),
                ));
            }
        }
    }

    let first = info.tracks.first().ok_or_else(|| {
        AppError::InvalidInput(format!("SACD ISO '{}' 不包含立体声音轨", info.iso_path))
    })?;
    Ok((first.start_lsn, first.length_lsn.max(1)))
}

/// Compute real audible-band RMS/Peak envelope energy (`0.0..=1.0`) from multi-channel
/// CIC5+FIR decimated PCM samples (`44.1 / 48 kHz`), avoiding phase cancellation across channels.
fn compute_decimated_channels_energy(channels: &[Vec<f64>]) -> f64 {
    let mut max_abs = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;

    for ch in channels {
        for &s in ch {
            if !s.is_finite() {
                continue;
            }
            let a = s.abs().min(1.0);
            if a > max_abs {
                max_abs = a;
            }
            sum_sq += a * a;
            count += 1;
        }
    }

    if count == 0 {
        return 0.0;
    }
    let rms = (sum_sq / (count as f64)).sqrt().min(1.0);
    let peak = max_abs.min(1.0);
    (rms * 0.65 + peak * 0.35).clamp(0.0, 1.0)
}

fn sample_sacd_iso_track_peaks(
    iso_path: &Path,
    track_no: Option<u32>,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
    bars: usize,
) -> AppResult<Vec<f32>> {
    let info = inspect_sacd_iso(iso_path)?;
    let (start_lsn, sector_count) = select_sacd_lsn_window(&info, track_no, start_opt, end_opt)?;

    let mut file = File::open(iso_path)?;
    let file_size = file.metadata()?.len();
    let (sector_size, header_skip) = detect_sacd_sector_geometry(&mut file, file_size);
    let dsd_sr = info.sample_rate.max(2_822_400);
    let target_audio_sr = spectrum_fft::dsd_target_audio_rate(dsd_sr);

    let mut raw = Vec::with_capacity(bars);
    let mut sector_buf = [0u8; SACD_SECTOR_PAYLOAD_BYTES * 2];

    for i in 0..bars {
        let rel_lsn = ((i as u128 * sector_count as u128) / (bars as u128)) as u32;
        let target_lsn = start_lsn.saturating_add(rel_lsn.min(sector_count.saturating_sub(1)));
        let payload_offset = (target_lsn as u64)
            .saturating_mul(sector_size)
            .saturating_add(header_skip);

        if payload_offset.saturating_add(SACD_SECTOR_PAYLOAD_BYTES as u64) > file_size {
            raw.push(0.0);
            continue;
        }

        let got1 = read_window_bytes(
            &mut file,
            payload_offset,
            &mut sector_buf[..SACD_SECTOR_PAYLOAD_BYTES],
        )?;
        let mut total_got = got1;

        // Read a second adjacent stereo sector (4 KiB total = 2048 B/ch = ~256 settled audio samples @ 44.1 kHz)
        let next_lsn = rel_lsn.saturating_add(1);
        if got1 == SACD_SECTOR_PAYLOAD_BYTES && next_lsn < sector_count {
            let next_offset = ((start_lsn.saturating_add(next_lsn)) as u64)
                .saturating_mul(sector_size)
                .saturating_add(header_skip);
            if next_offset.saturating_add(SACD_SECTOR_PAYLOAD_BYTES as u64) <= file_size {
                if let Ok(got2) = read_window_bytes(
                    &mut file,
                    next_offset,
                    &mut sector_buf[SACD_SECTOR_PAYLOAD_BYTES..SACD_SECTOR_PAYLOAD_BYTES * 2],
                ) {
                    total_got += got2;
                }
            }
        }

        let energy = if info.is_dst_compressed {
            compute_byte_delta_energy(&sector_buf[..total_got])
        } else {
            let ch_pcm = spectrum_fft::decimate_interleaved_dsd_to_channels(
                &sector_buf[..total_got],
                2,
                false,
                dsd_sr,
                target_audio_sr,
                2,
            );
            compute_decimated_channels_energy(&ch_pcm)
        };
        raw.push(energy);
    }

    if info.is_dst_compressed {
        let smoothed = smooth_three_tap(&raw);
        let min_v = smoothed.iter().copied().fold(f64::INFINITY, f64::min);
        let max_v = smoothed.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if !max_v.is_finite() || (max_v - min_v) <= 1e-5 {
            return Ok(vec![MIN_PEAK_LEVEL; bars]);
        }
        return Ok(normalize_to_peak_range(&smoothed));
    }

    let max_val = raw.iter().copied().fold(0.0_f64, f64::max);
    if max_val <= 1e-6 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    let smoothed = smooth_three_tap(&raw);
    let s_max = smoothed.iter().copied().fold(0.0_f64, f64::max).max(1e-6);
    Ok(smoothed
        .into_iter()
        .map(|v| {
            let norm = (v / s_max).clamp(0.0, 1.0);
            let shaped = norm.powf(0.85);
            let scaled = MIN_PEAK_LEVEL as f64 + (1.0 - MIN_PEAK_LEVEL as f64) * shaped;
            (scaled as f32).clamp(MIN_PEAK_LEVEL, 1.0)
        })
        .collect())
}

// ============================================================================
// Native WAV / RF64 & AIFF / AIFC PCM Sub-Range Samplers
// ============================================================================

#[derive(Debug, Clone, Copy)]
enum WavSampleFormat {
    PcmInt,
    IeeeFloat,
}

#[derive(Debug, Clone, Copy)]
struct WavLayout {
    sample_format: WavSampleFormat,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    block_align: u16,
    data_offset: u64,
    data_size: u64,
}

fn read_window_bytes(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(AppError::from(e)),
        }
    }
    Ok(total)
}

fn slice_pcm_byte_window(
    data_offset: u64,
    data_size: u64,
    sample_rate: u32,
    frame_align: u64,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> (u64, u64) {
    if (start_opt.is_none() && end_opt.is_none()) || sample_rate == 0 || frame_align == 0 {
        return (data_offset, data_size);
    }
    let total_frames = data_size / frame_align;
    if total_frames == 0 {
        return (data_offset, data_size);
    }
    let start_frame = start_opt
        .map(|s| ((s.max(0.0) * (sample_rate as f64)).round() as u64).min(total_frames.saturating_sub(1)))
        .unwrap_or(0);
    let mut end_frame = end_opt
        .map(|e| ((e.max(0.0) * (sample_rate as f64)).round() as u64).min(total_frames))
        .unwrap_or(total_frames);
    if end_frame <= start_frame {
        end_frame = total_frames.max(start_frame.saturating_add(1));
    }
    let sub_offset = data_offset.saturating_add(start_frame.saturating_mul(frame_align));
    let sub_size = end_frame
        .saturating_sub(start_frame)
        .saturating_mul(frame_align)
        .min(data_size.saturating_sub(start_frame.saturating_mul(frame_align)));
    if sub_size == 0 {
        (data_offset, data_size)
    } else {
        (sub_offset, sub_size)
    }
}

fn parse_wav_layout(file: &mut File, file_size: u64) -> Option<WavLayout> {
    if file_size < 44 {
        return None;
    }

    let mut riff_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut riff_hdr).ok()? < 12 {
        return None;
    }

    let is_riff = &riff_hdr[0..4] == b"RIFF";
    let is_rf64 = &riff_hdr[0..4] == b"RF64";
    if (!is_riff && !is_rf64) || &riff_hdr[8..12] != b"WAVE" {
        return None;
    }

    let mut offset: u64 = 12;
    let mut fmt_info: Option<(WavSampleFormat, u16, u32, u16, u16)> = None;
    let mut data_chunk: Option<(u64, u64)> = None;
    let mut rf64_data_size: Option<u64> = None;

    for _ in 0..64 {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut chunk_hdr = [0u8; 8];
        if read_window_bytes(file, offset, &mut chunk_hdr).ok()? < 8 {
            break;
        }

        let chunk_id = &chunk_hdr[0..4];
        let raw_chunk_size =
            u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]);
        let payload_offset = offset + 8;

        if is_rf64 && chunk_id == b"ds64" && raw_chunk_size >= 24 {
            let mut ds64 = [0u8; 24];
            if read_window_bytes(file, payload_offset, &mut ds64).ok()? == 24 {
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
            }
        } else if chunk_id == b"fmt " && raw_chunk_size >= 16 {
            let read_len = (raw_chunk_size as usize).min(40);
            let mut fmt_buf = [0u8; 40];
            let got = read_window_bytes(file, payload_offset, &mut fmt_buf[..read_len]).ok()?;
            if got >= 16 {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);

                let sample_format = match format_tag {
                    1 => Some(WavSampleFormat::PcmInt),
                    3 => Some(WavSampleFormat::IeeeFloat),
                    0xFFFE if got >= 40 => {
                        let sub_tag = u32::from_le_bytes([
                            fmt_buf[24],
                            fmt_buf[25],
                            fmt_buf[26],
                            fmt_buf[27],
                        ]);
                        match sub_tag {
                            1 => Some(WavSampleFormat::PcmInt),
                            3 => Some(WavSampleFormat::IeeeFloat),
                            _ => None,
                        }
                    }
                    _ => None,
                };

                if let Some(sf) = sample_format {
                    let valid_bits = match sf {
                        WavSampleFormat::PcmInt => matches!(bits_per_sample, 8 | 16 | 24 | 32),
                        WavSampleFormat::IeeeFloat => matches!(bits_per_sample, 32 | 64),
                    };
                    if valid_bits && channels > 0 {
                        fmt_info = Some((sf, channels, sample_rate, bits_per_sample, block_align));
                    }
                }
            }
        } else if chunk_id == b"data" {
            let effective_size = if raw_chunk_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
            } else {
                raw_chunk_size as u64
            };
            let clamped_size = effective_size.min(file_size.saturating_sub(payload_offset));
            if clamped_size > 0 {
                data_chunk = Some((payload_offset, clamped_size));
            }
        }

        if fmt_info.is_some() && data_chunk.is_some() {
            break;
        }

        let chunk_body_size = if chunk_id == b"data" && raw_chunk_size == u32::MAX {
            rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
        } else {
            raw_chunk_size as u64
        };
        let padded_size = chunk_body_size.saturating_add(chunk_body_size & 1);
        let next_offset = payload_offset.saturating_add(padded_size);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (sample_format, channels, sample_rate, bits_per_sample, block_align) = fmt_info?;
    let (data_offset, data_size) = data_chunk?;
    Some(WavLayout {
        sample_format,
        channels,
        sample_rate,
        bits_per_sample,
        block_align,
        data_offset,
        data_size,
    })
}

fn decode_wav_window_energy(bytes: &[u8], layout: WavLayout) -> f64 {
    let bytes_per_sample = (layout.bits_per_sample / 8) as usize;
    if bytes_per_sample == 0 || bytes.len() < bytes_per_sample {
        return 0.0;
    }
    let aligned_len = (bytes.len() / bytes_per_sample) * bytes_per_sample;
    let data = &bytes[..aligned_len];

    let mut max_abs = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;

    match (layout.sample_format, layout.bits_per_sample) {
        (WavSampleFormat::PcmInt, 16) => {
            for chunk in data.chunks_exact(2) {
                let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32_768.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (WavSampleFormat::PcmInt, 24) => {
            for chunk in data.chunks_exact(3) {
                let raw = ((chunk[0] as u32)
                    | ((chunk[1] as u32) << 8)
                    | ((chunk[2] as u32) << 16)) as i32;
                let signed = (raw << 8) >> 8;
                let sample = signed as f64 / 8_388_608.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (WavSampleFormat::PcmInt, 32) => {
            for chunk in data.chunks_exact(4) {
                let sample = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64
                    / 2_147_483_648.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (WavSampleFormat::PcmInt, 8) => {
            for &b in data {
                let sample = (b as f64 - 128.0) / 128.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (WavSampleFormat::IeeeFloat, 32) => {
            for chunk in data.chunks_exact(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64;
                let sample = if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (WavSampleFormat::IeeeFloat, 64) => {
            for chunk in data.chunks_exact(8) {
                let v = f64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                let sample = if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        _ => return 0.0,
    }

    if count == 0 {
        return 0.0;
    }
    let rms = (sum_sq / count as f64).sqrt().min(1.0);
    let peak = max_abs.min(1.0);
    (rms * 0.65 + peak * 0.35).clamp(0.0, 1.0)
}

fn sample_wav_peaks(
    file: &mut File,
    mut layout: WavLayout,
    bars: usize,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<Vec<f32>> {
    let bytes_per_sample = (layout.bits_per_sample / 8).max(1) as u64;
    let frame_align = if layout.block_align > 0 {
        layout.block_align as u64
    } else {
        (layout.channels.max(1) as u64).saturating_mul(bytes_per_sample)
    }
    .max(bytes_per_sample);

    let (sub_off, sub_size) = slice_pcm_byte_window(
        layout.data_offset,
        layout.data_size,
        layout.sample_rate,
        frame_align,
        start_opt,
        end_opt,
    );
    layout.data_offset = sub_off;
    layout.data_size = sub_size;

    let mut raw = Vec::with_capacity(bars);
    let mut buf = [0u8; WAV_WINDOW_BYTES];

    for i in 0..bars {
        let seg_start = (i as u128 * layout.data_size as u128 / bars as u128) as u64;
        let seg_end = ((i + 1) as u128 * layout.data_size as u128 / bars as u128) as u64;
        let seg_len = seg_end.saturating_sub(seg_start);

        let window_len = if seg_len >= WAV_WINDOW_BYTES as u64 {
            WAV_WINDOW_BYTES
        } else {
            seg_len.max(frame_align).min(WAV_WINDOW_BYTES as u64) as usize
        };

        let centered = if seg_len > window_len as u64 {
            seg_start + (seg_len - window_len as u64) / 2
        } else {
            seg_start
        };

        let mut rel_offset = (centered / frame_align) * frame_align;
        if rel_offset >= layout.data_size {
            rel_offset = (layout.data_size.saturating_sub(frame_align) / frame_align) * frame_align;
        }
        let max_avail = layout.data_size.saturating_sub(rel_offset) as usize;
        let to_read = window_len.min(max_avail);

        if to_read < bytes_per_sample as usize {
            raw.push(0.0);
            continue;
        }

        let got = read_window_bytes(file, layout.data_offset + rel_offset, &mut buf[..to_read])?;
        raw.push(decode_wav_window_energy(&buf[..got], layout));
    }

    scale_positive_energies_to_peaks(&raw, bars)
}

#[derive(Debug, Clone, Copy)]
enum AiffSampleFormat {
    PcmBigEndian,
    PcmLittleEndian,
    IeeeFloatBigEndian,
}

#[derive(Debug, Clone, Copy)]
struct AiffLayout {
    sample_format: AiffSampleFormat,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    block_align: u16,
    data_offset: u64,
    data_size: u64,
}

fn parse_aiff_layout(file: &mut File, file_size: u64) -> Option<AiffLayout> {
    if file_size < 46 {
        return None;
    }

    let mut form_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut form_hdr).ok()? < 12 {
        return None;
    }

    if &form_hdr[0..4] != b"FORM" {
        return None;
    }
    let is_aiff = &form_hdr[8..12] == b"AIFF";
    let is_aifc = &form_hdr[8..12] == b"AIFC";
    if !is_aiff && !is_aifc {
        return None;
    }

    let mut offset: u64 = 12;
    let mut comm_info: Option<(AiffSampleFormat, u16, u32, u16, u64)> = None;
    let mut ssnd_chunk: Option<(u64, u64)> = None;

    for _ in 0..64 {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut chunk_hdr = [0u8; 8];
        if read_window_bytes(file, offset, &mut chunk_hdr).ok()? < 8 {
            break;
        }

        let chunk_id = &chunk_hdr[0..4];
        let raw_chunk_size =
            u32::from_be_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;
        let payload_offset = offset + 8;

        if chunk_id == b"COMM" && raw_chunk_size >= 18 {
            let read_len = (raw_chunk_size as usize).min(22);
            let mut comm_buf = [0u8; 22];
            let got = read_window_bytes(file, payload_offset, &mut comm_buf[..read_len]).ok()?;
            if got >= 18 {
                let channels = u16::from_be_bytes([comm_buf[0], comm_buf[1]]);
                let num_sample_frames =
                    u32::from_be_bytes([comm_buf[2], comm_buf[3], comm_buf[4], comm_buf[5]]) as u64;
                let sample_size = u16::from_be_bytes([comm_buf[6], comm_buf[7]]);
                let mut ext80 = [0u8; 10];
                ext80.copy_from_slice(&comm_buf[8..18]);
                let sr_f64 = decode_ieee_extended_80(ext80);
                let sample_rate = if sr_f64.is_finite() && sr_f64 > 0.0 {
                    sr_f64.round() as u32
                } else {
                    0
                };
                let comp_type = if is_aifc && got >= 22 {
                    [comm_buf[18], comm_buf[19], comm_buf[20], comm_buf[21]]
                } else {
                    *b"NONE"
                };

                let sample_format_and_bits = match (&comp_type, sample_size) {
                    (b"NONE" | b"twos", 8 | 16 | 24 | 32) => {
                        Some((AiffSampleFormat::PcmBigEndian, sample_size))
                    }
                    (b"sowt", 16 | 24 | 32) => {
                        Some((AiffSampleFormat::PcmLittleEndian, sample_size))
                    }
                    (b"fl32" | b"FL32", _) => Some((AiffSampleFormat::IeeeFloatBigEndian, 32)),
                    (b"fl64" | b"FL64", _) => Some((AiffSampleFormat::IeeeFloatBigEndian, 64)),
                    _ => None,
                };

                if let Some((sf, bits)) = sample_format_and_bits {
                    if channels > 0 {
                        comm_info = Some((sf, channels, sample_rate, bits, num_sample_frames));
                    }
                }
            }
        } else if chunk_id == b"SSND" && raw_chunk_size >= 8 {
            let mut ssnd_hdr = [0u8; 8];
            if read_window_bytes(file, payload_offset, &mut ssnd_hdr).ok()? == 8 {
                let ssnd_offset =
                    u32::from_be_bytes([ssnd_hdr[0], ssnd_hdr[1], ssnd_hdr[2], ssnd_hdr[3]]) as u64;
                let data_offset = payload_offset.saturating_add(8).saturating_add(ssnd_offset);
                let declared_audio =
                    raw_chunk_size.saturating_sub(8u64.saturating_add(ssnd_offset));
                let clamped_size = declared_audio.min(file_size.saturating_sub(data_offset));
                if clamped_size > 0 {
                    ssnd_chunk = Some((data_offset, clamped_size));
                }
            }
        }

        if comm_info.is_some() && ssnd_chunk.is_some() {
            break;
        }

        let padded_size = raw_chunk_size.saturating_add(raw_chunk_size & 1);
        let next_offset = payload_offset.saturating_add(padded_size);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (sample_format, channels, sample_rate, bits_per_sample, num_sample_frames) = comm_info?;
    let (data_offset, ssnd_size) = ssnd_chunk?;
    let bytes_per_sample = (bits_per_sample / 8).max(1);
    let block_align = channels.saturating_mul(bytes_per_sample);
    let expected_bytes = num_sample_frames.saturating_mul(block_align as u64);
    let data_size = if expected_bytes > 0 {
        ssnd_size.min(expected_bytes)
    } else {
        ssnd_size
    };
    if data_size == 0 {
        return None;
    }

    Some(AiffLayout {
        sample_format,
        channels,
        sample_rate,
        bits_per_sample,
        block_align,
        data_offset,
        data_size,
    })
}

fn decode_aiff_window_energy(bytes: &[u8], layout: AiffLayout) -> f64 {
    let bytes_per_sample = (layout.bits_per_sample / 8) as usize;
    if bytes_per_sample == 0 || bytes.len() < bytes_per_sample {
        return 0.0;
    }
    let aligned_len = (bytes.len() / bytes_per_sample) * bytes_per_sample;
    let data = &bytes[..aligned_len];

    let mut max_abs = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;

    match (layout.sample_format, layout.bits_per_sample) {
        (AiffSampleFormat::PcmBigEndian, 16) => {
            for chunk in data.chunks_exact(2) {
                let sample = i16::from_be_bytes([chunk[0], chunk[1]]) as f64 / 32_768.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::PcmBigEndian, 24) => {
            for chunk in data.chunks_exact(3) {
                let raw = ((chunk[0] as u32) << 16)
                    | ((chunk[1] as u32) << 8)
                    | (chunk[2] as u32);
                let signed = ((raw << 8) as i32) >> 8;
                let sample = signed as f64 / 8_388_608.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::PcmBigEndian, 32) => {
            for chunk in data.chunks_exact(4) {
                let sample = i32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64
                    / 2_147_483_648.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::PcmBigEndian, 8) => {
            for &b in data {
                let sample = (b as i8 as f64) / 128.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::PcmLittleEndian, 16) => {
            for chunk in data.chunks_exact(2) {
                let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32_768.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::PcmLittleEndian, 24) => {
            for chunk in data.chunks_exact(3) {
                let raw = (chunk[0] as u32)
                    | ((chunk[1] as u32) << 8)
                    | ((chunk[2] as u32) << 16);
                let signed = ((raw << 8) as i32) >> 8;
                let sample = signed as f64 / 8_388_608.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::PcmLittleEndian, 32) => {
            for chunk in data.chunks_exact(4) {
                let sample = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64
                    / 2_147_483_648.0;
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::IeeeFloatBigEndian, 32) => {
            for chunk in data.chunks_exact(4) {
                let v = f32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64;
                let sample = if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (AiffSampleFormat::IeeeFloatBigEndian, 64) => {
            for chunk in data.chunks_exact(8) {
                let v = f64::from_be_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                let sample = if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let a = sample.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += sample * sample;
                count += 1;
            }
        }
        _ => return 0.0,
    }

    if count == 0 {
        return 0.0;
    }
    let rms = (sum_sq / count as f64).sqrt().min(1.0);
    let peak = max_abs.min(1.0);
    (rms * 0.65 + peak * 0.35).clamp(0.0, 1.0)
}

fn sample_aiff_peaks(
    file: &mut File,
    mut layout: AiffLayout,
    bars: usize,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<Vec<f32>> {
    let bytes_per_sample = (layout.bits_per_sample / 8).max(1) as u64;
    let frame_align = if layout.block_align > 0 {
        layout.block_align as u64
    } else {
        (layout.channels.max(1) as u64).saturating_mul(bytes_per_sample)
    }
    .max(bytes_per_sample);

    let (sub_off, sub_size) = slice_pcm_byte_window(
        layout.data_offset,
        layout.data_size,
        layout.sample_rate,
        frame_align,
        start_opt,
        end_opt,
    );
    layout.data_offset = sub_off;
    layout.data_size = sub_size;

    let mut raw = Vec::with_capacity(bars);
    let mut buf = [0u8; WAV_WINDOW_BYTES];

    for i in 0..bars {
        let seg_start = (i as u128 * layout.data_size as u128 / bars as u128) as u64;
        let seg_end = ((i + 1) as u128 * layout.data_size as u128 / bars as u128) as u64;
        let seg_len = seg_end.saturating_sub(seg_start);

        let window_len = if seg_len >= WAV_WINDOW_BYTES as u64 {
            WAV_WINDOW_BYTES
        } else {
            seg_len.max(frame_align).min(WAV_WINDOW_BYTES as u64) as usize
        };

        let centered = if seg_len > window_len as u64 {
            seg_start + (seg_len - window_len as u64) / 2
        } else {
            seg_start
        };

        let mut rel_offset = (centered / frame_align) * frame_align;
        if rel_offset >= layout.data_size {
            rel_offset = (layout.data_size.saturating_sub(frame_align) / frame_align) * frame_align;
        }
        let max_avail = layout.data_size.saturating_sub(rel_offset) as usize;
        let to_read = window_len.min(max_avail);

        if to_read < bytes_per_sample as usize {
            raw.push(0.0);
            continue;
        }

        let got = read_window_bytes(file, layout.data_offset + rel_offset, &mut buf[..to_read])?;
        raw.push(decode_aiff_window_energy(&buf[..got], layout));
    }

    scale_positive_energies_to_peaks(&raw, bars)
}

fn scale_positive_energies_to_peaks(raw: &[f64], bars: usize) -> AppResult<Vec<f32>> {
    let max_val = raw.iter().copied().fold(0.0_f64, f64::max);
    if max_val <= 1e-6 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    let peaks = raw
        .iter()
        .map(|&v| {
            let norm = (v / max_val).clamp(0.0, 1.0);
            let shaped = norm.powf(0.85);
            let scaled = MIN_PEAK_LEVEL as f64 + (1.0 - MIN_PEAK_LEVEL as f64) * shaped;
            (scaled as f32).clamp(MIN_PEAK_LEVEL, 1.0)
        })
        .collect();

    Ok(peaks)
}

// ============================================================================
// Sony `.dsf` & Philips `.dff` DSD Sub-Range Samplers
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct DsdContainerWindow {
    audio_offset: u64,
    audio_size: u64,
    duration_secs: f64,
    sample_rate: u32,
    channels: usize,
    block_per_ch: usize,
    block_align: u64,
    lsb_first: bool,
    is_dst: bool,
    is_planar_dsf: bool,
}

fn parse_dsf_window(file: &mut File, file_size: u64) -> Option<DsdContainerWindow> {
    if file_size < 92 {
        return None;
    }
    let mut dsd_hdr = [0u8; 28];
    if read_window_bytes(file, 0, &mut dsd_hdr).ok()? < 28 || &dsd_hdr[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes(dsd_hdr[4..12].try_into().ok()?);
    if dsd_chunk_size < 28 || dsd_chunk_size.saturating_add(52) > file_size {
        return None;
    }
    let mut fmt = [0u8; 52];
    if read_window_bytes(file, dsd_chunk_size, &mut fmt).ok()? < 52 || &fmt[0..4] != b"fmt " {
        return None;
    }
    let fmt_chunk_size = u64::from_le_bytes(fmt[4..12].try_into().ok()?);
    let channels = u32::from_le_bytes(fmt[24..28].try_into().ok()?).max(1) as usize;
    let sample_rate = u32::from_le_bytes(fmt[28..32].try_into().ok()?);
    let bits_per_sample = u32::from_le_bytes(fmt[32..36].try_into().ok()?);
    let sample_count = u64::from_le_bytes(fmt[36..44].try_into().ok()?);
    let block_per_ch = u32::from_le_bytes(fmt[44..48].try_into().ok()?).max(1) as usize;
    if sample_rate == 0
        || channels > MAX_WAVEFORM_CHANNELS
        || block_per_ch > DSD_WAVEFORM_MAX_BYTES_PER_BAR
    {
        return None;
    }

    let data_hdr_off = dsd_chunk_size.saturating_add(fmt_chunk_size);
    if data_hdr_off.saturating_add(12) > file_size {
        return None;
    }
    let mut data_hdr = [0u8; 12];
    if read_window_bytes(file, data_hdr_off, &mut data_hdr).ok()? < 12 || &data_hdr[0..4] != b"data"
    {
        return None;
    }
    let data_chunk_size = u64::from_le_bytes(data_hdr[4..12].try_into().ok()?);
    let audio_offset = data_hdr_off + 12;
    let audio_size = data_chunk_size
        .saturating_sub(12)
        .min(file_size.saturating_sub(audio_offset));
    if audio_size == 0 {
        return None;
    }

    let duration_secs = (sample_count as f64) / (sample_rate as f64);
    let superblock = (block_per_ch as u64).saturating_mul(channels as u64).max(8);
    if superblock > (DSD_WAVEFORM_MAX_BYTES_PER_BAR as u64) {
        return None;
    }
    Some(DsdContainerWindow {
        audio_offset,
        audio_size,
        duration_secs,
        sample_rate,
        channels,
        block_per_ch,
        block_align: superblock,
        lsb_first: bits_per_sample <= 1,
        is_dst: false,
        is_planar_dsf: true,
    })
}

fn parse_dff_window(file: &mut File, file_size: u64) -> Option<DsdContainerWindow> {
    if file_size < 32 {
        return None;
    }
    let mut top = [0u8; 16];
    if read_window_bytes(file, 0, &mut top).ok()? < 16
        || &top[0..4] != b"FRM8"
        || &top[12..16] != b"DSD "
    {
        return None;
    }

    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut is_dst = false;
    let mut audio_chunk: Option<(u64, u64)> = None;
    let mut pos = 16u64;

    for _ in 0..128 {
        if pos.saturating_add(12) > file_size {
            break;
        }
        let mut ck = [0u8; 12];
        if read_window_bytes(file, pos, &mut ck).ok()? < 12 {
            break;
        }
        let id = &ck[0..4];
        let size = u64::from_be_bytes(ck[4..12].try_into().ok()?);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(file_size);

        match id {
            b"PROP" if size >= 4 => {
                let mut ptype = [0u8; 4];
                if read_window_bytes(file, data_start, &mut ptype).ok()? == 4 && &ptype == b"SND " {
                    let mut sub_pos = data_start + 4;
                    for _ in 0..64 {
                        if sub_pos.saturating_add(12) > data_end {
                            break;
                        }
                        let mut sub_ck = [0u8; 12];
                        if read_window_bytes(file, sub_pos, &mut sub_ck).ok()? < 12 {
                            break;
                        }
                        let sub_id = &sub_ck[0..4];
                        let sub_sz = u64::from_be_bytes(sub_ck[4..12].try_into().ok()?);
                        let sub_data = sub_pos + 12;
                        match sub_id {
                            b"FS  " if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b).ok()? == 4 {
                                    sample_rate = u32::from_be_bytes(b);
                                }
                            }
                            b"CHNL" if sub_sz >= 2 => {
                                let mut b = [0u8; 2];
                                if read_window_bytes(file, sub_data, &mut b).ok()? == 2 {
                                    channels = u16::from_be_bytes(b);
                                }
                            }
                            b"CMPR" if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b).ok()? == 4
                                    && &b == b"DST "
                                {
                                    is_dst = true;
                                }
                            }
                            _ => {}
                        }
                        let padded = sub_sz.saturating_add(sub_sz & 1);
                        let next = sub_data.saturating_add(padded);
                        if next <= sub_pos {
                            break;
                        }
                        sub_pos = next;
                    }
                }
            }
            b"DSD " => {
                let avail = size.min(file_size.saturating_sub(data_start));
                if avail > 0 {
                    audio_chunk = Some((data_start, avail));
                }
            }
            b"DST " => {
                let avail = size.min(file_size.saturating_sub(data_start));
                if avail > 0 {
                    is_dst = true;
                    audio_chunk = Some((data_start, avail));
                }
            }
            _ => {}
        }

        let padded = size.saturating_add(size & 1);
        let next = data_start.saturating_add(padded);
        if next <= pos || next >= file_size {
            break;
        }
        pos = next;
    }

    let (audio_offset, audio_size) = audio_chunk?;
    if sample_rate == 0 || channels == 0 || (channels as usize) > MAX_WAVEFORM_CHANNELS {
        return None;
    }
    let ch = channels as usize;
    let bytes_per_sec = ((sample_rate as f64) * (ch as f64)) / 8.0;
    let duration_secs = if !is_dst && bytes_per_sec > 0.0 {
        (audio_size as f64) / bytes_per_sec
    } else {
        0.0
    };

    Some(DsdContainerWindow {
        audio_offset,
        audio_size,
        duration_secs,
        sample_rate,
        channels: ch,
        block_per_ch: 0,
        block_align: (ch as u64).max(1),
        lsb_first: false,
        is_dst,
        is_planar_dsf: false,
    })
}

fn sample_dsd_window_peaks(
    file: &mut File,
    win: DsdContainerWindow,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
    bars: usize,
) -> AppResult<Vec<f32>> {
    let align = win.block_align.max(1);
    let (range_offset, range_size) =
        if (start_opt.is_some() || end_opt.is_some()) && win.duration_secs > 0.0 {
            let s = start_opt.unwrap_or(0.0).clamp(0.0, win.duration_secs);
            let e = end_opt
                .unwrap_or(win.duration_secs)
                .clamp(s, win.duration_secs);
            let r0 = (s / win.duration_secs).clamp(0.0, 1.0);
            let r1 = (e / win.duration_secs).clamp(r0, 1.0);
            let b0 = ((((win.audio_size as f64) * r0) as u64) / align) * align;
            let b1 = (((((win.audio_size as f64) * r1).ceil() as u64) / align) * align)
                .clamp(b0.saturating_add(align), win.audio_size);
            (
                win.audio_offset.saturating_add(b0),
                b1.saturating_sub(b0).max(align.min(win.audio_size)),
            )
        } else {
            (win.audio_offset, win.audio_size)
        };

    let target_audio_sr = spectrum_fft::dsd_target_audio_rate(win.sample_rate);
    let ratio = ((win.sample_rate as f64) / (target_audio_sr as f64))
        .round()
        .max(1.0) as usize;
    let target_bytes_per_ch = ((DSD_WAVEFORM_TARGET_AUDIO_SAMPLES * ratio) + 7) / 8;

    let read_win_bytes = if win.is_planar_dsf {
        let sb_len = win.block_per_ch.saturating_mul(win.channels).max(1);
        let max_sb = (DSD_WAVEFORM_MAX_BYTES_PER_BAR / sb_len).max(1);
        let want_sb = ((target_bytes_per_ch + win.block_per_ch.max(1) - 1) / win.block_per_ch.max(1))
            .clamp(1, max_sb);
        (want_sb * sb_len).min(range_size as usize)
    } else {
        let ch = win.channels.max(1);
        let max_frames = (DSD_WAVEFORM_MAX_BYTES_PER_BAR / ch).max(1);
        let want_frames = target_bytes_per_ch.clamp(64, max_frames);
        (want_frames * ch).min(range_size as usize)
    };

    if read_win_bytes == 0 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    let mut raw = Vec::with_capacity(bars);
    let mut buf = vec![0u8; read_win_bytes];

    for i in 0..bars {
        let seg_start = (i as u128 * range_size as u128 / bars as u128) as u64;
        let seg_end = ((i + 1) as u128 * range_size as u128 / bars as u128) as u64;
        let seg_len = seg_end.saturating_sub(seg_start);
        let centered = if seg_len > read_win_bytes as u64 {
            seg_start + (seg_len - read_win_bytes as u64) / 2
        } else {
            seg_start
        };
        let mut rel_offset = (centered / align) * align;
        if rel_offset.saturating_add(align) > range_size && range_size >= align {
            rel_offset = ((range_size - align) / align) * align;
        }
        let avail = range_size.saturating_sub(rel_offset) as usize;
        let to_read = (read_win_bytes.min(avail) / (align as usize)) * (align as usize);
        if to_read < (align as usize) {
            raw.push(0.0);
            continue;
        }
        let got = read_window_bytes(file, range_offset + rel_offset, &mut buf[..to_read])?;
        let energy = if win.is_dst {
            compute_byte_delta_energy(&buf[..got])
        } else if win.is_planar_dsf {
            let ch_pcm = spectrum_fft::decimate_dsf_planar_to_channels(
                &buf[..got],
                win.channels,
                win.block_per_ch,
                win.lsb_first,
                win.sample_rate,
                target_audio_sr,
                2,
            );
            compute_decimated_channels_energy(&ch_pcm)
        } else {
            let ch_pcm = spectrum_fft::decimate_interleaved_dsd_to_channels(
                &buf[..got],
                win.channels,
                false,
                win.sample_rate,
                target_audio_sr,
                2,
            );
            compute_decimated_channels_energy(&ch_pcm)
        };
        raw.push(energy);
    }

    if win.is_dst {
        let smoothed = smooth_three_tap(&raw);
        return Ok(normalize_to_peak_range(&smoothed));
    }

    let smoothed = smooth_three_tap(&raw);
    scale_positive_energies_to_peaks(&smoothed, bars)
}

// ============================================================================
// Symphonia Sub-Range PCM Seek Window Sampler (`.flac` / `.m4a` / `.mp3` / `.ogg`)
// ============================================================================

fn interpolate_probes_to_bars(probes: &[f64], bars: usize) -> Vec<f64> {
    if probes.is_empty() {
        return vec![0.0; bars];
    }
    if probes.len() == bars {
        return probes.to_vec();
    }
    if probes.len() == 1 {
        return vec![probes[0]; bars];
    }
    let last_idx = (probes.len() - 1) as f64;
    let denom = bars.saturating_sub(1).max(1) as f64;
    (0..bars)
        .map(|i| {
            let pos = (i as f64 / denom) * last_idx;
            let i0 = (pos.floor() as usize).min(probes.len() - 1);
            let i1 = (i0 + 1).min(probes.len() - 1);
            let frac = pos - (i0 as f64);
            probes[i0] * (1.0 - frac) + probes[i1] * frac
        })
        .collect()
}

fn sample_symphonia_subrange_peaks(
    path: &Path,
    bars: usize,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> Option<Vec<f32>> {
    let file = File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)?;

    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.filter(|&sr| sr > 0)?;
    let time_base = track.codec_params.time_base;
    let total_duration = match (track.codec_params.n_frames, time_base) {
        (Some(frames), Some(tb)) => {
            let t = tb.calc_time(frames);
            (t.seconds as f64) + t.frac
        }
        (Some(frames), None) => (frames as f64) / (sample_rate as f64),
        _ => LoftyProbe::open(path)
            .ok()
            .and_then(|p| p.read().ok())
            .map(|t| t.properties().duration().as_secs_f64())
            .unwrap_or(0.0),
    };

    let range_start = start_opt.unwrap_or(0.0).max(0.0);
    let range_end_opt = match end_opt {
        Some(e) if e > range_start => {
            if total_duration > 0.0 {
                Some(e.min(total_duration))
            } else {
                Some(e)
            }
        }
        _ if total_duration > range_start => Some(total_duration),
        _ => None,
    };

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .ok()?;

    let packet_time_secs = |ts: u64| -> f64 {
        if let Some(tb) = time_base {
            let t = tb.calc_time(ts);
            (t.seconds as f64) + t.frac
        } else {
            (ts as f64) / (sample_rate as f64)
        }
    };

    // Unknown total duration on a standalone file: decode sequentially (bounded) and bin into `bars`.
    let Some(range_end) = range_end_opt else {
        let mut frame_energies: Vec<f64> = Vec::with_capacity(2048);
        let mut reusable_sb: Option<(usize, u32, usize, SampleBuffer<f32>)> = None;
        for _ in 0..4096 {
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(ref e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    break
                }
                Err(SymphoniaError::ResetRequired) => {
                    decoder.reset();
                    continue;
                }
                Err(_) => break,
            };
            if packet.track_id() != track_id {
                continue;
            }
            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => break,
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let spec = *decoded.spec();
            let ch = spec.channels.count();
            let cap = decoded.capacity();
            if ch == 0 || ch > MAX_WAVEFORM_CHANNELS || cap == 0 || cap > MAX_WAVEFORM_PACKET_CAP {
                return None;
            }
            let need_new = reusable_sb
                .as_ref()
                .map_or(true, |(c, r, sc, _)| *c < cap || *r != spec.rate || *sc != ch);
            if need_new {
                reusable_sb = Some((cap, spec.rate, ch, SampleBuffer::<f32>::new(cap as u64, spec)));
            }
            let Some((_, _, _, ref mut sb)) = reusable_sb else {
                return None;
            };
            sb.copy_interleaved_ref(decoded);
            let mut max_abs = 0.0_f64;
            let mut sum_sq = 0.0_f64;
            let samples = sb.samples();
            for &s in samples {
                let v = if s.is_finite() {
                    (s as f64).clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let a = v.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += v * v;
            }
            if !samples.is_empty() {
                let rms = (sum_sq / (samples.len() as f64)).sqrt().min(1.0);
                frame_energies.push((0.65 * rms + 0.35 * max_abs.min(1.0)).clamp(0.0, 1.0));
            }
        }
        if frame_energies.is_empty() {
            return None;
        }
        let expanded = interpolate_probes_to_bars(&frame_energies, bars);
        let smoothed = smooth_three_tap(&expanded);
        return scale_positive_energies_to_peaks(&smoothed, bars).ok();
    };

    let range_dur = range_end - range_start;
    if !range_dur.is_finite() || range_dur <= 0.01 {
        return None;
    }

    // Fast single-seek sequential binning for short tracks/ranges (<= 15s)
    if range_dur <= SYMPHONIA_SEQUENTIAL_MAX_SECS {
        if range_start > 0.0 {
            let whole = range_start.floor() as u64;
            let frac = (range_start - (whole as f64)).clamp(0.0, 0.999_999);
            let _ = format.seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time: Time::new(whole, frac),
                    track_id: Some(track_id),
                },
            );
            decoder.reset();
        }

        let mut bin_sum_sq = vec![0.0_f64; bars];
        let mut bin_max_abs = vec![0.0_f64; bars];
        let mut bin_counts = vec![0u64; bars];
        let mut reusable_sb: Option<(usize, u32, usize, SampleBuffer<f32>)> = None;

        loop {
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(ref e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    break
                }
                Err(SymphoniaError::ResetRequired) => {
                    decoder.reset();
                    continue;
                }
                Err(_) => break,
            };
            if packet.track_id() != track_id {
                continue;
            }
            let pkt_start_sec = packet_time_secs(packet.ts());
            if pkt_start_sec >= range_end + 0.05 {
                break;
            }

            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => break,
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let pkt_end_sec = pkt_start_sec + (frames as f64) / (sample_rate as f64);
            if pkt_end_sec <= range_start {
                continue;
            }

            let spec = *decoded.spec();
            let ch = spec.channels.count();
            let cap = decoded.capacity();
            if ch == 0 || ch > MAX_WAVEFORM_CHANNELS || cap == 0 || cap > MAX_WAVEFORM_PACKET_CAP {
                return None;
            }
            let need_new = reusable_sb
                .as_ref()
                .map_or(true, |(c, r, sc, _)| *c < cap || *r != spec.rate || *sc != ch);
            if need_new {
                reusable_sb = Some((cap, spec.rate, ch, SampleBuffer::<f32>::new(cap as u64, spec)));
            }
            let Some((_, _, _, ref mut sb)) = reusable_sb else {
                return None;
            };
            sb.copy_interleaved_ref(decoded);
            let samples = sb.samples();
            let inv_sr = 1.0 / (sample_rate as f64);

            for (f_idx, frame) in samples.chunks_exact(ch).enumerate() {
                let t = pkt_start_sec + (f_idx as f64) * inv_sr;
                if t < range_start {
                    continue;
                }
                if t >= range_end {
                    break;
                }
                let bin = (((t - range_start) / range_dur) * (bars as f64)).floor() as usize;
                let bin = bin.min(bars - 1);
                for &s in frame {
                    let v = if s.is_finite() {
                        (s as f64).clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let a = v.abs();
                    if a > bin_max_abs[bin] {
                        bin_max_abs[bin] = a;
                    }
                    bin_sum_sq[bin] += v * v;
                    bin_counts[bin] += 1;
                }
            }
        }

        if bin_counts.iter().all(|&c| c == 0) {
            return None;
        }
        let energies: Vec<f64> = (0..bars)
            .map(|b| {
                if bin_counts[b] == 0 {
                    0.0
                } else {
                    let rms = (bin_sum_sq[b] / (bin_counts[b] as f64)).sqrt().min(1.0);
                    let peak = bin_max_abs[b].min(1.0);
                    (0.65 * rms + 0.35 * peak).clamp(0.0, 1.0)
                }
            })
            .collect();
        let smoothed = smooth_three_tap(&energies);
        return scale_positive_energies_to_peaks(&smoothed, bars).ok();
    }

    // Long sub-range (> 15s, e.g. 180.0..412.5s inside a 74-minute FLAC image):
    // Coarse-seek `num_probes` evenly spaced windows strictly inside `[range_start, range_end]`.
    let num_probes = bars.min(SYMPHONIA_MAX_SEEK_PROBES);
    let mut probe_energies = Vec::with_capacity(num_probes);
    let mut reusable_sb: Option<(usize, u32, usize, SampleBuffer<f32>)> = None;

    for k in 0..num_probes {
        let ratio = ((k as f64) + 0.5) / (num_probes as f64);
        let target_sec = (range_start + ratio * range_dur).clamp(range_start, range_end);
        let whole = target_sec.floor() as u64;
        let frac = (target_sec - (whole as f64)).clamp(0.0, 0.999_999);

        if format
            .seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time: Time::new(whole, frac),
                    track_id: Some(track_id),
                },
            )
            .is_err()
        {
            return None;
        }
        decoder.reset();

        let mut max_abs = 0.0_f64;
        let mut sum_sq = 0.0_f64;
        let mut count = 0usize;
        let mut frames_collected = 0usize;

        for _ in 0..8 {
            if frames_collected >= 2048 {
                break;
            }
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(ref e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    break
                }
                Err(SymphoniaError::ResetRequired) => {
                    decoder.reset();
                    continue;
                }
                Err(_) => break,
            };
            if packet.track_id() != track_id {
                continue;
            }
            let pkt_sec = packet_time_secs(packet.ts());
            if pkt_sec > range_end + 0.25 {
                break;
            }

            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => break,
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }

            let spec = *decoded.spec();
            let ch = spec.channels.count();
            let cap = decoded.capacity();
            if ch == 0 || ch > MAX_WAVEFORM_CHANNELS || cap == 0 || cap > MAX_WAVEFORM_PACKET_CAP {
                return None;
            }
            let need_new = reusable_sb
                .as_ref()
                .map_or(true, |(c, r, sc, _)| *c < cap || *r != spec.rate || *sc != ch);
            if need_new {
                reusable_sb = Some((cap, spec.rate, ch, SampleBuffer::<f32>::new(cap as u64, spec)));
            }
            let Some((_, _, _, ref mut sb)) = reusable_sb else {
                return None;
            };
            sb.copy_interleaved_ref(decoded);
            for &s in sb.samples() {
                let v = if s.is_finite() {
                    (s as f64).clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let a = v.abs();
                if a > max_abs {
                    max_abs = a;
                }
                sum_sq += v * v;
                count += 1;
            }
            frames_collected += frames;
        }

        let energy = if count > 0 {
            let rms = (sum_sq / (count as f64)).sqrt().min(1.0);
            let peak = max_abs.min(1.0);
            (0.65 * rms + 0.35 * peak).clamp(0.0, 1.0)
        } else {
            0.0
        };
        probe_energies.push(energy);
    }

    if probe_energies.iter().all(|&e| e <= 0.0) {
        return None;
    }

    let expanded = interpolate_probes_to_bars(&probe_energies, bars);
    let smoothed = smooth_three_tap(&expanded);
    scale_positive_energies_to_peaks(&smoothed, bars).ok()
}

// ============================================================================
// Generic Byte-Delta Container & Sub-Range Fallback
// ============================================================================

fn compute_header_skip(file_size: u64) -> u64 {
    if file_size <= 64 {
        return 0;
    }
    let two_percent = file_size / 50;
    if file_size <= 16_384 {
        two_percent.min(4096)
    } else {
        two_percent.clamp(4096, 512 * 1024).min(file_size / 4)
    }
}

fn compute_byte_delta_energy(bytes: &[u8]) -> f64 {
    if bytes.len() < 2 {
        return 0.0;
    }
    let mut sum_delta = 0.0_f64;
    let mut sum_delta_sq = 0.0_f64;
    for pair in bytes.windows(2) {
        let d = (pair[1] as i32 - pair[0] as i32).abs() as f64;
        sum_delta += d;
        sum_delta_sq += d * d;
    }
    let count = (bytes.len() - 1) as f64;
    let mean_delta = sum_delta / count;
    let rms_delta = (sum_delta_sq / count).sqrt();
    0.55 * mean_delta + 0.45 * rms_delta
}

fn smooth_three_tap(values: &[f64]) -> Vec<f64> {
    let n = values.len();
    if n <= 2 {
        return values.to_vec();
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = if i > 0 { values[i - 1] } else { values[i] };
        let curr = values[i];
        let next = if i + 1 < n { values[i + 1] } else { values[i] };
        out.push(0.2 * prev + 0.6 * curr + 0.2 * next);
    }
    out
}

fn normalize_to_peak_range(values: &[f64]) -> Vec<f32> {
    let n = values.len();
    if n == 0 {
        return Vec::new();
    }
    let min_v = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let spread = max_v - min_v;
    if !spread.is_finite() || spread <= 1e-6 {
        return vec![MIN_PEAK_LEVEL; n];
    }
    values
        .iter()
        .map(|&v| {
            let norm = ((v - min_v) / spread).clamp(0.0, 1.0);
            let shaped = norm.powf(0.85);
            let mapped = MIN_PEAK_LEVEL as f64 + (1.0 - MIN_PEAK_LEVEL as f64) * shaped;
            (mapped as f32).clamp(MIN_PEAK_LEVEL, 1.0)
        })
        .collect()
}

fn sample_generic_peaks_window(
    file: &mut File,
    path_for_probe: &Path,
    file_size: u64,
    bars: usize,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<Vec<f32>> {
    if file_size < 4 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    let base_start = compute_header_skip(file_size);
    let base_len = file_size.saturating_sub(base_start);
    if base_len < 2 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    let (payload_start, payload_len) = if start_opt.is_some() || end_opt.is_some() {
        let total_dur = LoftyProbe::open(path_for_probe)
            .ok()
            .and_then(|p| p.guess_file_type().ok())
            .and_then(|p| p.read().ok())
            .map(|t| t.properties().duration().as_secs_f64())
            .unwrap_or(0.0);
        if total_dur > 0.0 {
            let s = start_opt.unwrap_or(0.0).clamp(0.0, total_dur);
            let e = end_opt.unwrap_or(total_dur).clamp(s, total_dur);
            let r0 = (s / total_dur).clamp(0.0, 1.0);
            let r1 = (e / total_dur).clamp(r0, 1.0);
            let off0 = ((base_len as f64) * r0).floor() as u64;
            let off1 = (((base_len as f64) * r1).ceil() as u64)
                .clamp(off0.saturating_add(2), base_len);
            (
                base_start.saturating_add(off0),
                off1.saturating_sub(off0).max(2),
            )
        } else {
            (base_start, base_len)
        }
    } else {
        (base_start, base_len)
    };

    let mut raw = Vec::with_capacity(bars);
    let mut buf = [0u8; GENERIC_WINDOW_BYTES];

    for i in 0..bars {
        let seg_start = (i as u128 * payload_len as u128 / bars as u128) as u64;
        let seg_end = ((i + 1) as u128 * payload_len as u128 / bars as u128) as u64;
        let seg_len = seg_end.saturating_sub(seg_start);

        let (rel_offset, to_read) = if seg_len >= GENERIC_WINDOW_BYTES as u64 {
            let centered = seg_start + (seg_len - GENERIC_WINDOW_BYTES as u64) / 2;
            (centered, GENERIC_WINDOW_BYTES)
        } else {
            let off = seg_start.min(payload_len.saturating_sub(1));
            let avail = payload_len.saturating_sub(off);
            let want = seg_len
                .max(32)
                .min(GENERIC_WINDOW_BYTES as u64)
                .min(avail);
            (off, want as usize)
        };

        let got = read_window_bytes(file, payload_start + rel_offset, &mut buf[..to_read])?;
        raw.push(compute_byte_delta_energy(&buf[..got]));
    }

    let min_e = raw.iter().copied().fold(f64::INFINITY, f64::min);
    let max_e = raw.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let spread = max_e - min_e;

    if !spread.is_finite() || spread <= 1e-4 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    let smoothed = smooth_three_tap(&raw);
    let s_min = smoothed.iter().copied().fold(f64::INFINITY, f64::min);
    let s_max = smoothed.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let s_spread = s_max - s_min;
    if !s_spread.is_finite() || s_spread <= 1e-5 {
        return Ok(vec![MIN_PEAK_LEVEL; bars]);
    }

    Ok(normalize_to_peak_range(&smoothed))
}

// ============================================================================
// Public Entry Points
// ============================================================================

/// Compute a fast normalized acoustic waveform envelope (`16..=128` bars) for a local audio track.
pub fn compute_waveform_envelope(path: &Path, bar_count: usize) -> AppResult<WaveformEnvelope> {
    compute_waveform_envelope_with_cue(path, None, bar_count, None, None)
}

/// Compute a fast normalized acoustic waveform envelope (`16..=128` bars) scoped strictly to an
/// optional `[start_secs, end_secs]` sub-range (`.cue` virtual tracks) or `sacd-iso://` track.
pub fn compute_waveform_envelope_range(
    path: &Path,
    bar_count: usize,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> AppResult<WaveformEnvelope> {
    compute_waveform_envelope_with_cue(path, None, bar_count, start_secs, end_secs)
}

/// Compute a real decoded acoustic waveform envelope (`16..=128` bars) supporting standalone
/// audio files, `.cue` `[start_secs, end_secs]` virtual tracks, and `sacd-iso://track/N?path=...`
/// URIs passed via either `path` or `cue_path`.
pub fn compute_waveform_envelope_with_cue(
    path: &Path,
    cue_path: Option<&str>,
    bar_count: usize,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> AppResult<WaveformEnvelope> {
    let bars = bar_count.clamp(MIN_BAR_COUNT, MAX_BAR_COUNT);
    let raw_path_str = path.to_string_lossy().into_owned();
    let (start_opt, end_opt, start_ms, end_ms, _has_subrange) =
        sanitize_time_range(start_secs, end_secs);
    let cue_key = cue_path
        .map(|s| s.trim().replace('\\', "/").to_ascii_lowercase())
        .unwrap_or_default();

    // 1. Check for `sacd-iso://...` virtual URI (from `cue_path` or `path`) or SACD `.iso` image
    if let Some(sacd_target) = resolve_sacd_target_with_cue(path, cue_path) {
        let meta = fs::metadata(&sacd_target.iso_path).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                AppError::NotFound(format!(
                    "SACD ISO 镜像文件不存在: {}",
                    sacd_target.iso_path.display()
                ))
            } else {
                AppError::Io(format!(
                    "读取 SACD ISO 元数据失败 '{}': {}",
                    sacd_target.iso_path.display(),
                    e
                ))
            }
        })?;
        if !meta.is_file() {
            return Err(AppError::InvalidInput(format!(
                "路径不是有效的 SACD ISO 文件: {}",
                sacd_target.iso_path.display()
            )));
        }

        let file_size = meta.len();
        let mtime_secs = file_mtime_secs(&meta);
        let norm_key_path = normalize_cache_path(
            &sacd_target.iso_path.to_string_lossy(),
            sacd_target.track_no,
        );
        let cache_key = (norm_key_path, cue_key, bars, start_ms, end_ms);

        if let Some(mut cached) = lookup_cached_envelope(&cache_key, file_size, mtime_secs) {
            cached.file_path = raw_path_str;
            return Ok(cached);
        }

        let peaks = sample_sacd_iso_track_peaks(
            &sacd_target.iso_path,
            sacd_target.track_no,
            start_opt,
            end_opt,
            bars,
        )?;
        let envelope = WaveformEnvelope {
            file_path: raw_path_str,
            peaks,
        };
        insert_cached_envelope(cache_key, file_size, mtime_secs, envelope.clone());
        return Ok(envelope);
    }

    // 2. Standard audio container on disk
    let meta = fs::metadata(path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            AppError::NotFound(format!("音频文件不存在: {}", path.display()))
        } else {
            AppError::Io(format!(
                "读取音频文件元数据失败 '{}': {}",
                path.display(),
                e
            ))
        }
    })?;

    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "路径不是有效的音频文件: {}",
            path.display()
        )));
    }

    let file_size = meta.len();
    let mtime_secs = file_mtime_secs(&meta);
    let norm_path = normalize_cache_path(&raw_path_str, None);
    let cache_key = (norm_path, cue_key, bars, start_ms, end_ms);

    if let Some(cached) = lookup_cached_envelope(&cache_key, file_size, mtime_secs) {
        return Ok(cached);
    }

    let mut file = File::open(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let peaks = if ext == "wav" || ext == "wave" {
        if let Some(layout) = parse_wav_layout(&mut file, file_size) {
            sample_wav_peaks(&mut file, layout, bars, start_opt, end_opt)?
        } else if let Some(sym_peaks) =
            sample_symphonia_subrange_peaks(path, bars, start_opt, end_opt)
        {
            sym_peaks
        } else {
            sample_generic_peaks_window(&mut file, path, file_size, bars, start_opt, end_opt)?
        }
    } else if ext == "aiff" || ext == "aif" {
        if let Some(layout) = parse_aiff_layout(&mut file, file_size) {
            sample_aiff_peaks(&mut file, layout, bars, start_opt, end_opt)?
        } else if let Some(sym_peaks) =
            sample_symphonia_subrange_peaks(path, bars, start_opt, end_opt)
        {
            sym_peaks
        } else {
            sample_generic_peaks_window(&mut file, path, file_size, bars, start_opt, end_opt)?
        }
    } else if ext == "dsf" {
        if let Some(dsd_win) = parse_dsf_window(&mut file, file_size) {
            sample_dsd_window_peaks(&mut file, dsd_win, start_opt, end_opt, bars)?
        } else {
            sample_generic_peaks_window(&mut file, path, file_size, bars, start_opt, end_opt)?
        }
    } else if ext == "dff" {
        if let Some(dsd_win) = parse_dff_window(&mut file, file_size) {
            sample_dsd_window_peaks(&mut file, dsd_win, start_opt, end_opt, bars)?
        } else {
            sample_generic_peaks_window(&mut file, path, file_size, bars, start_opt, end_opt)?
        }
    } else if matches!(
        ext.as_str(),
        "flac" | "m4a" | "alac" | "mp3" | "ogg" | "oga" | "aac" | "mp4"
    ) {
        if let Some(sym_peaks) = sample_symphonia_subrange_peaks(path, bars, start_opt, end_opt) {
            sym_peaks
        } else {
            sample_generic_peaks_window(&mut file, path, file_size, bars, start_opt, end_opt)?
        }
    } else if let Some(sym_peaks) = sample_symphonia_subrange_peaks(path, bars, start_opt, end_opt)
    {
        sym_peaks
    } else {
        sample_generic_peaks_window(&mut file, path, file_size, bars, start_opt, end_opt)?
    };

    let envelope = WaveformEnvelope {
        file_path: raw_path_str,
        peaks,
    };
    insert_cached_envelope(cache_key, file_size, mtime_secs, envelope.clone());
    Ok(envelope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    fn write_pcm_wav(path: &Path, bits_per_sample: u16, sample_values: &[f64]) {
        let channels: u16 = 1;
        let sample_rate: u32 = 48_000;
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * channels as u32 * bytes_per_sample;
        let data_size = sample_values.len() as u32 * bytes_per_sample;
        let riff_size = 36 + data_size;

        let mut f = File::create(path).expect("create test wav");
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

        let mut payload = Vec::with_capacity(data_size as usize);
        for &v in sample_values {
            let clamped = v.clamp(-1.0, 1.0);
            match bits_per_sample {
                16 => {
                    let s = (clamped * 32_767.0).round() as i16;
                    payload.extend_from_slice(&s.to_le_bytes());
                }
                24 => {
                    let s = (clamped * 8_388_607.0).round() as i32;
                    let bytes = s.to_le_bytes();
                    payload.extend_from_slice(&bytes[0..3]);
                }
                32 => {
                    let s = (clamped * 2_147_483_647.0).round() as i32;
                    payload.extend_from_slice(&s.to_le_bytes());
                }
                _ => unreachable!(),
            }
        }
        f.write_all(&payload).unwrap();
    }

    fn write_minimal_sacd_iso_two_tracks(iso_path: &Path) {
        // Build a valid Scarlet Book SACD ISO (2048 B/sector):
        // LSN 510: SACDMTOC -> points Area 1 TWOCHTOC at LSN 520 (size 4 sectors)
        // LSN 520: TWOCHTOC (2 tracks, uncompressed DSD64 2,822,400 Hz)
        // LSN 521: SACDTRL1 (Track 1: LSN 530..+8, Track 2: LSN 538..+8)
        let total_sectors = 550usize;
        let mut img = vec![0x69u8; total_sectors * 2048];

        let mtoc = &mut img[510 * 2048..511 * 2048];
        mtoc.fill(0);
        mtoc[0..8].copy_from_slice(b"SACDMTOC");
        mtoc[64..68].copy_from_slice(&520u32.to_be_bytes());
        mtoc[82..84].copy_from_slice(&4u16.to_be_bytes());

        let twoch = &mut img[520 * 2048..521 * 2048];
        twoch.fill(0);
        twoch[0..8].copy_from_slice(b"TWOCHTOC");
        twoch[10..12].copy_from_slice(&4u16.to_be_bytes());
        twoch[16..20].copy_from_slice(&2_822_400u32.to_be_bytes());
        twoch[20] = 2; // uncompressed DSD
        twoch[21] = 2;
        twoch[69] = 2; // 2 tracks

        let trl1 = &mut img[521 * 2048..522 * 2048];
        trl1.fill(0);
        trl1[0..8].copy_from_slice(b"SACDTRL1");
        // Track 1: start_lsn = 530, length_lsn = 8
        trl1[8..12].copy_from_slice(&530u32.to_be_bytes());
        trl1[8 + 255 * 4..8 + 255 * 4 + 4].copy_from_slice(&8u32.to_be_bytes());
        // Track 2: start_lsn = 538, length_lsn = 8
        trl1[12..16].copy_from_slice(&538u32.to_be_bytes());
        trl1[8 + 255 * 4 + 4..8 + 255 * 4 + 8].copy_from_slice(&8u32.to_be_bytes());

        // Track 1 sectors (530..538): quiet first half (0x69 silence), loud second half (0xFF high modulation)
        for s in 530..534 {
            img[s * 2048..(s + 1) * 2048].fill(0x6B);
        }
        for s in 534..538 {
            img[s * 2048..(s + 1) * 2048].fill(0xFE);
        }

        // Track 2 sectors (538..546): loud first half (0xFF), quiet second half (0x6B)
        for s in 538..542 {
            img[s * 2048..(s + 1) * 2048].fill(0xFE);
        }
        for s in 542..546 {
            img[s * 2048..(s + 1) * 2048].fill(0x6B);
        }

        fs::write(iso_path, img).unwrap();
    }

    #[test]
    fn test_wav_16_24_32_bit_pcm_envelopes_128_bars() {
        let dir = tempdir().unwrap();
        let total_samples = 65_536usize;
        let samples: Vec<f64> = (0..total_samples)
            .map(|i| {
                let amp = if i < total_samples / 2 { 0.08 } else { 0.92 };
                amp * ((i as f64) * 0.15).sin()
            })
            .collect();

        for bits in [16u16, 24u16, 32u16] {
            let wav_path = dir.path().join(format!("tone_{bits}bit.wav"));
            write_pcm_wav(&wav_path, bits, &samples);

            let env = compute_waveform_envelope(&wav_path, 128).unwrap();
            assert_eq!(env.peaks.len(), 128);
            assert!(env
                .peaks
                .iter()
                .all(|&p| p.is_finite() && (MIN_PEAK_LEVEL..=1.0).contains(&p)));

            let first_half: f32 = env.peaks[..56].iter().sum::<f32>() / 56.0;
            let second_half: f32 = env.peaks[72..].iter().sum::<f32>() / 56.0;
            assert!(second_half > first_half + 0.35);
        }
    }

    #[test]
    fn test_wav_cue_subrange_isolates_virtual_track_window_and_32_lru_cap() {
        clear_waveform_cache();
        let dir = tempdir().unwrap();
        let wav_path = dir.path().join("disc_image.wav");

        // 4 seconds @ 48 kHz = 192,000 samples:
        // Track 1 (0.0..2.0s): quiet -> loud crescendo
        // Track 2 (2.0..4.0s): loud -> quiet decrescendo
        let sr = 48_000usize;
        let mut samples = Vec::with_capacity(sr * 4);
        for i in 0..(sr * 2) {
            let amp = if i < sr { 0.05 } else { 0.90 };
            samples.push(amp * ((i as f64) * 0.11).sin());
        }
        for i in 0..(sr * 2) {
            let amp = if i < sr { 0.90 } else { 0.05 };
            samples.push(amp * ((i as f64) * 0.11).sin());
        }
        write_pcm_wav(&wav_path, 24, &samples);

        let t1 = compute_waveform_envelope_range(&wav_path, 64, Some(0.0), Some(2.0)).unwrap();
        let t2 = compute_waveform_envelope_range(&wav_path, 64, Some(2.0), Some(4.0)).unwrap();
        assert_eq!(t1.peaks.len(), 64);
        assert_eq!(t2.peaks.len(), 64);

        let t1_head: f32 = t1.peaks[..24].iter().sum::<f32>() / 24.0;
        let t1_tail: f32 = t1.peaks[40..].iter().sum::<f32>() / 24.0;
        assert!(t1_tail > t1_head + 0.35, "Track 1 sub-range must crescendo");

        let t2_head: f32 = t2.peaks[..24].iter().sum::<f32>() / 24.0;
        let t2_tail: f32 = t2.peaks[40..].iter().sum::<f32>() / 24.0;
        assert!(t2_head > t2_tail + 0.35, "Track 2 sub-range must decrescendo");

        // Verify LRU cache stays strictly capped at <= 32 entries
        for idx in 0..40 {
            let s = (idx as f64) * 0.05;
            let _ = compute_waveform_envelope_range(&wav_path, 32, Some(s), Some(s + 0.5)).unwrap();
        }
        let cache_len = WAVEFORM_CACHE.lock().unwrap().len();
        assert!(
            cache_len <= WAVEFORM_CACHE_MAX_ENTRIES,
            "cache_len={cache_len} exceeded 32 cap"
        );
    }

    #[test]
    fn test_sacd_iso_virtual_uri_samples_only_requested_track_sectors() {
        clear_waveform_cache();
        let dir = tempdir().unwrap();
        let iso_path = dir.path().join("scarlet_test.iso");
        write_minimal_sacd_iso_two_tracks(&iso_path);

        let uri_t1 = format!("sacd-iso://{}#track=1", iso_path.display());
        let uri_t2 = format!("sacd-iso://{}#track=2", iso_path.display());

        let env1 = compute_waveform_envelope_range(Path::new(&uri_t1), 32, None, None).unwrap();
        let env2 = compute_waveform_envelope_range(Path::new(&uri_t2), 32, None, None).unwrap();
        assert_eq!(env1.file_path, uri_t1);
        assert_eq!(env2.file_path, uri_t2);
        assert_eq!(env1.peaks.len(), 32);
        assert_eq!(env2.peaks.len(), 32);

        let e1_first: f32 = env1.peaks[..12].iter().sum::<f32>() / 12.0;
        let e1_second: f32 = env1.peaks[20..].iter().sum::<f32>() / 12.0;
        assert!(e1_second > e1_first + 0.25);

        let e2_first: f32 = env2.peaks[..12].iter().sum::<f32>() / 12.0;
        let e2_second: f32 = env2.peaks[20..].iter().sum::<f32>() / 12.0;
        assert!(e2_first > e2_second + 0.25);
    }

    #[test]
    fn test_generic_container_clamping_and_missing_error() {
        let dir = tempdir().unwrap();
        let flat_dsf = dir.path().join("constant.dsf");
        fs::write(&flat_dsf, vec![0x69u8; 32_768]).unwrap();

        let env = compute_waveform_envelope(&flat_dsf, 256).unwrap();
        assert_eq!(env.peaks.len(), 128);
        let low = compute_waveform_envelope(&flat_dsf, 4).unwrap();
        assert_eq!(low.peaks.len(), 16);

        let missing = dir.path().join("does_not_exist.flac");
        assert!(matches!(
            compute_waveform_envelope(&missing, 128),
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn test_sacd_iso_cue_path_and_cache_key_differentiate_tracks() {
        clear_waveform_cache();
        let dir = tempdir().unwrap();
        let iso_path = dir.path().join("scarlet_cue.iso");
        write_minimal_sacd_iso_two_tracks(&iso_path);

        let e1 = compute_waveform_envelope_with_cue(
            &iso_path,
            Some("sacd-iso://track/1"),
            32,
            None,
            None,
        )
        .unwrap();
        let e2 = compute_waveform_envelope_with_cue(
            &iso_path,
            Some(&format!("sacd-iso://track/2?path={}", iso_path.display())),
            32,
            None,
            None,
        )
        .unwrap();

        let e1_head: f32 = e1.peaks[..12].iter().sum::<f32>() / 12.0;
        let e1_tail: f32 = e1.peaks[20..].iter().sum::<f32>() / 12.0;
        let e2_head: f32 = e2.peaks[..12].iter().sum::<f32>() / 12.0;
        let e2_tail: f32 = e2.peaks[20..].iter().sum::<f32>() / 12.0;
        assert!(e1_tail > e1_head + 0.25);
        assert!(e2_head > e2_tail + 0.25);

        let k1 = build_waveform_cache_key(&iso_path, Some("sacd-iso://track/1"), None, None);
        let k2 = build_waveform_cache_key(&iso_path, Some("sacd-iso://track/2"), None, None);
        assert_ne!(k1.file_path, k2.file_path);
        assert!(k1.size_bytes > 0);
    }
}
