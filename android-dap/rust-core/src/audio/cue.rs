//! Multi-encoding Red Book `.cue` sheet parser & fuzzy lossless audio resolver.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use encoding_rs::{GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE};
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;

use crate::error::{AppError, AppResult};

/// Playable audio extensions ordered by lossless fidelity for Hi-Res CUE fuzzy filename fallback.
/// Excludes unsupported compressed formats (`.ape`, `.wv`, `.opus`) so playable siblings win.
pub const CUE_AUDIO_FALLBACK_EXTENSIONS: &[&str] = &[
    "flac", "wav", "aiff", "aif", "alac", "m4a", "dsf", "dff", "mp3", "ogg",
];

/// Compressed extensions unsupported by the pure-Rust bit-exact playback engine.
const UNSUPPORTED_CUE_EXTENSIONS: &[&str] = &["ape", "wv", "opus"];

#[derive(Debug, Clone)]
pub struct CueTrack {
    pub track_no: u32,
    pub disc_no: u32,
    pub title: String,
    pub performer: Option<String>,
    pub composer: Option<String>,
    pub declared_file: String,
    pub audio_file: PathBuf,
    pub index00_secs: Option<f64>,
    pub index01_secs: f64,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
    pub duration_secs: f64,
    /// Exact 75 Hz Red Book CD sector frame of INDEX 00 (pre-gap), if present.
    pub index00_frames_75: Option<u64>,
    /// Exact 75 Hz Red Book CD sector frame of INDEX 01 (track start).
    pub index01_frames_75: u64,
    /// Exact 75 Hz Red Book CD sector frame for playback start.
    pub start_frames_75: u64,
    /// Exact 75 Hz Red Book CD sector frame for playback end (`None` until resolved).
    pub end_frames_75: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct CueSheet {
    pub cue_path: PathBuf,
    pub album_title: Option<String>,
    pub album_performer: Option<String>,
    pub genre: Option<String>,
    pub date: Option<String>,
    pub catalog: Option<String>,
    pub composer: Option<String>,
    pub label: Option<String>,
    pub disc_no: u32,
    pub referenced_files: Vec<PathBuf>,
    pub tracks: Vec<CueTrack>,
}

/// Detect and decode raw `.cue` file bytes into UTF-8 text.
///
/// Detection order:
/// 1. UTF-8 BOM (`EF BB BF`)
/// 2. UTF-16 LE BOM (`FF FE`)
/// 3. UTF-16 BE BOM (`FE FF`)
/// 4. Strict valid UTF-8
/// 5. GB18030 / GBK vs Shift-JIS heuristic (defaulting to GB18030 for Chinese Hi-Res rips,
///    choosing Shift-JIS if GB18030 has decode errors or Shift-JIS cleanly decodes Kana).
pub fn decode_cue_bytes(bytes: &[u8]) -> String {
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(stripped).into_owned();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (decoded, _, _) = UTF_16LE.decode(stripped);
        return decoded.into_owned();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (decoded, _, _) = UTF_16BE.decode(stripped);
        return decoded.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    let (gb_text, _, gb_had_errors) = GB18030.decode(bytes);
    let (sjis_text, _, sjis_had_errors) = SHIFT_JIS.decode(bytes);

    if gb_had_errors && !sjis_had_errors {
        return sjis_text.into_owned();
    }
    if !gb_had_errors && sjis_had_errors {
        return gb_text.into_owned();
    }

    let sjis_kana = count_japanese_kana(&sjis_text);
    let gb_kana = count_japanese_kana(&gb_text);
    if !sjis_had_errors && sjis_kana >= 3 && sjis_kana > gb_kana * 2 {
        return sjis_text.into_owned();
    }

    gb_text.into_owned()
}

fn count_japanese_kana(s: &str) -> usize {
    s.chars()
        .filter(|&c| ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c))
        .count()
}

/// Parse a CUE timestamp `MM:SS:FF` (75 Red Book frames per second) into exact integer
/// 75 Hz CD sector frames. Supports minutes > 99 (e.g., `105:12:30`).
pub fn parse_cue_timestamp_frames(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split(':');
    let mm: u64 = parts.next()?.trim().parse().ok()?;
    let ss: u64 = parts.next()?.trim().parse().ok()?;
    let ff: u64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || ss >= 60 || ff >= 75 {
        return None;
    }
    mm.checked_mul(60)?
        .checked_add(ss)?
        .checked_mul(75)?
        .checked_add(ff)
}

/// Convert exact 75 Hz Red Book CD sector frames into floating-point seconds.
pub fn cue_frames_to_secs(frames_75: u64) -> f64 {
    (frames_75 as f64) / 75.0
}

/// Convert exact 75 Hz Red Book CD sector frames into a sample frame offset using
/// integer arithmetic (`(frames_75 as u128 * sample_rate as u128 / 75) as u64`)
/// to eliminate floating-point drift. For `44_100 Hz` this is exact (`frames_75 * 588`).
pub fn cue_frames_to_sample_offset(frames_75: u64, sample_rate: u32) -> u64 {
    if sample_rate == 0 {
        return 0;
    }
    let offset = (frames_75 as u128).saturating_mul(sample_rate as u128) / 75u128;
    offset.min(u64::MAX as u128) as u64
}

/// Parse a CUE timestamp `MM:SS:FF` (75 Red Book frames per second) into seconds.
/// Supports minutes > 99 (e.g., `105:12:30`).
pub fn parse_cue_timestamp(raw: &str) -> Option<f64> {
    parse_cue_timestamp_frames(raw).map(cue_frames_to_secs)
}

/// Parse a `.cue` file from disk using a caller-provided audio duration resolver
/// (returns total duration in seconds for a referenced audio file, used for the last track).
pub fn parse_cue_file_with_duration_resolver<F>(
    cue_path: &Path,
    mut resolve_duration: F,
) -> AppResult<CueSheet>
where
    F: FnMut(&Path) -> Option<f64>,
{
    let raw_bytes = fs::read(cue_path).map_err(|e| {
        AppError::Io(format!(
            "Failed to read CUE file '{}': {}",
            cue_path.display(),
            e
        ))
    })?;
    let content = decode_cue_bytes(&raw_bytes);
    let cue_dir = cue_path.parent().unwrap_or_else(|| Path::new("."));
    let mut sheet = parse_cue_str(&content, cue_path, cue_dir)?;

    let mut duration_cache: HashMap<PathBuf, Option<f64>> = HashMap::new();
    for file in &sheet.referenced_files {
        if !duration_cache.contains_key(file) {
            let dur = resolve_duration(file);
            duration_cache.insert(file.clone(), dur);
        }
    }

    finalize_track_timings(&mut sheet.tracks, &duration_cache);
    Ok(sheet)
}

/// Parse decoded `.cue` text into a `CueSheet` and resolve referenced audio files relative to `cue_dir`.
pub fn parse_cue_str(content: &str, cue_path: &Path, cue_dir: &Path) -> AppResult<CueSheet> {
    let mut album_title: Option<String> = None;
    let mut album_performer: Option<String> = None;
    let mut genre: Option<String> = None;
    let mut date: Option<String> = None;
    let mut catalog: Option<String> = None;
    let mut album_composer: Option<String> = None;
    let mut label: Option<String> = None;
    let mut disc_no: u32 = 1;

    let mut current_declared_file: Option<String> = None;
    let mut current_resolved_file: Option<PathBuf> = None;
    let mut referenced_files: Vec<PathBuf> = Vec::new();
    let mut referenced_set: HashSet<PathBuf> = HashSet::new();

    // Pre-scan distinct FILE basenames so multi-FILE EAC sheets never fall back
    // to another track's file when one referenced FILE is missing on disk.
    let mut distinct_declared_files: HashSet<String> = HashSet::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        let (kw, rest) = split_keyword(line);
        if kw.eq_ignore_ascii_case("FILE") {
            if let Some(declared) = parse_file_directive(rest) {
                let base = declared
                    .trim()
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&declared)
                    .trim()
                    .to_ascii_lowercase();
                if !base.is_empty() {
                    distinct_declared_files.insert(base);
                }
            }
        }
    }
    let is_multi_file = distinct_declared_files.len() > 1;

    #[derive(Debug)]
    struct PendingTrack {
        track_no: u32,
        title: Option<String>,
        performer: Option<String>,
        composer: Option<String>,
        declared_file: String,
        audio_file: PathBuf,
        index00_frames_75: Option<u64>,
        index01_frames_75: Option<u64>,
        /// For EAC noncompliant multi-FILE sheets where `TRACK N` + `INDEX 00` appear
        /// before the `FILE` directive that owns `TRACK N`'s `INDEX 01`.
        pregap_end_for_prev_file: Option<(PathBuf, u64)>,
    }

    let mut pending_tracks: Vec<PendingTrack> = Vec::new();
    let mut current_track: Option<PendingTrack> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        let (keyword, rest) = split_keyword(line);
        let kw_upper = keyword.to_ascii_uppercase();

        match kw_upper.as_str() {
            "REM" => {
                let (rem_key, rem_val) = split_keyword(rest);
                let val = unquote(rem_val);
                if val.is_empty() {
                    continue;
                }
                match rem_key.to_ascii_uppercase().as_str() {
                    "GENRE" => genre = Some(val),
                    "DATE" => date = Some(val),
                    "COMPOSER" => {
                        if let Some(track) = current_track.as_mut() {
                            track.composer = Some(val);
                        } else if album_composer.is_none() {
                            album_composer = Some(val);
                        }
                    }
                    "LABEL" | "PUBLISHER" | "ORGANIZATION" => {
                        if label.is_none() {
                            label = Some(val);
                        }
                    }
                    "CATALOG" | "CATALOGNUMBER" | "CATALOG_NO" => {
                        if catalog.is_none() {
                            catalog = Some(val);
                        }
                    }
                    "DISCNUMBER" | "DISC" => {
                        if let Ok(n) = val.parse::<u32>() {
                            if n > 0 {
                                disc_no = n;
                            }
                        }
                    }
                    _ => {}
                }
            }
            "CATALOG" => {
                let val = unquote(rest);
                if !val.is_empty() && catalog.is_none() {
                    catalog = Some(val);
                }
            }
            "SONGWRITER" => {
                let val = unquote(rest);
                if !val.is_empty() {
                    if let Some(track) = current_track.as_mut() {
                        if track.composer.is_none() {
                            track.composer = Some(val);
                        }
                    } else if album_composer.is_none() {
                        album_composer = Some(val);
                    }
                }
            }
            "PERFORMER" => {
                let val = unquote(rest);
                if !val.is_empty() {
                    if let Some(track) = current_track.as_mut() {
                        track.performer = Some(val);
                    } else if album_performer.is_none() {
                        album_performer = Some(val);
                    }
                }
            }
            "TITLE" => {
                let val = unquote(rest);
                if !val.is_empty() {
                    if let Some(track) = current_track.as_mut() {
                        track.title = Some(val);
                    } else if album_title.is_none() {
                        album_title = Some(val);
                    }
                }
            }
            "FILE" => {
                if let Some(declared) = parse_file_directive(rest) {
                    let resolved = resolve_cue_audio_file_internal(
                        cue_dir,
                        cue_path,
                        &declared,
                        !is_multi_file,
                    );
                    if !resolved.as_os_str().is_empty() && referenced_set.insert(resolved.clone()) {
                        referenced_files.push(resolved.clone());
                    }

                    // EAC noncompliant multi-FILE pattern:
                    //   FILE "01.wav" WAVE
                    //     TRACK 01 AUDIO ... INDEX 01 00:00:00
                    //     TRACK 02 AUDIO ... INDEX 00 03:45:12
                    //   FILE "02.wav" WAVE
                    //     INDEX 01 00:00:00
                    let reassign_pending = current_track
                        .as_ref()
                        .is_some_and(|t| t.index01_frames_75.is_none());

                    if reassign_pending {
                        if let Some(track) = current_track.as_mut() {
                            if let Some(i00_f) = track.index00_frames_75.take() {
                                if !track.audio_file.as_os_str().is_empty() {
                                    track.pregap_end_for_prev_file =
                                        Some((track.audio_file.clone(), i00_f));
                                }
                            }
                            track.declared_file = declared.clone();
                            track.audio_file = resolved.clone();
                        }
                    } else if let Some(finished) = current_track.take() {
                        pending_tracks.push(finished);
                    }

                    current_declared_file = Some(declared);
                    current_resolved_file = Some(resolved);
                } else if let Some(finished) = current_track.take() {
                    pending_tracks.push(finished);
                }
            }
            "TRACK" => {
                if let Some(finished) = current_track.take() {
                    pending_tracks.push(finished);
                }
                let mut parts = rest.split_whitespace();
                let num_str = parts.next().unwrap_or("");
                let mode_str = parts.next().unwrap_or("AUDIO");
                if !mode_str.eq_ignore_ascii_case("AUDIO") {
                    continue;
                }
                if let Ok(track_no) = num_str.parse::<u32>() {
                    let declared = current_declared_file.clone().unwrap_or_default();
                    let resolved = current_resolved_file.clone().unwrap_or_else(|| {
                        resolve_cue_audio_file_internal(
                            cue_dir,
                            cue_path,
                            &declared,
                            !is_multi_file,
                        )
                    });
                    if !resolved.as_os_str().is_empty() && referenced_set.insert(resolved.clone()) {
                        referenced_files.push(resolved.clone());
                    }
                    current_track = Some(PendingTrack {
                        track_no,
                        title: None,
                        performer: None,
                        composer: None,
                        declared_file: declared,
                        audio_file: resolved,
                        index00_frames_75: None,
                        index01_frames_75: None,
                        pregap_end_for_prev_file: None,
                    });
                }
            }
            "INDEX" => {
                if let Some(track) = current_track.as_mut() {
                    let mut parts = rest.split_whitespace();
                    let idx_num = parts.next().unwrap_or("");
                    let ts_str = parts.next().unwrap_or("");
                    if let Some(frames_75) = parse_cue_timestamp_frames(ts_str) {
                        match idx_num {
                            "00" | "0" => track.index00_frames_75 = Some(frames_75),
                            "01" | "1" => track.index01_frames_75 = Some(frames_75),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(finished) = current_track.take() {
        pending_tracks.push(finished);
    }

    if pending_tracks.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "CUE sheet '{}' contains no AUDIO tracks",
            cue_path.display()
        )));
    }

    let mut tracks: Vec<CueTrack> = Vec::with_capacity(pending_tracks.len());
    for pt in pending_tracks {
        if let Some((prev_file, end_f)) = pt.pregap_end_for_prev_file {
            if !prev_file.as_os_str().is_empty() {
                if let Some(prev_track) = tracks.iter_mut().rev().find(|t| t.audio_file == prev_file)
                {
                    if end_f > prev_track.start_frames_75 {
                        prev_track.end_frames_75 = Some(end_f);
                        prev_track.end_secs = Some(cue_frames_to_secs(end_f));
                        prev_track.duration_secs =
                            cue_frames_to_secs(end_f.saturating_sub(prev_track.start_frames_75));
                    }
                }
            }
        }
        let start_frames_75 = pt.index01_frames_75.or(pt.index00_frames_75).unwrap_or(0);
        let start_secs = cue_frames_to_secs(start_frames_75);
        let index00_secs = pt.index00_frames_75.map(cue_frames_to_secs);
        let title = pt
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("Track {:02}", pt.track_no));
        tracks.push(CueTrack {
            track_no: pt.track_no,
            disc_no,
            title,
            performer: pt.performer.or_else(|| album_performer.clone()),
            composer: pt.composer.or_else(|| album_composer.clone()),
            declared_file: pt.declared_file,
            audio_file: pt.audio_file,
            index00_secs,
            index01_secs: start_secs,
            start_secs,
            end_secs: None,
            duration_secs: 0.0,
            index00_frames_75: pt.index00_frames_75,
            index01_frames_75: start_frames_75,
            start_frames_75,
            end_frames_75: None,
        });
    }

    let empty_durations: HashMap<PathBuf, Option<f64>> = HashMap::new();
    finalize_track_timings(&mut tracks, &empty_durations);

    Ok(CueSheet {
        cue_path: cue_path.to_path_buf(),
        album_title,
        album_performer,
        genre,
        date,
        catalog,
        composer: album_composer,
        label,
        disc_no,
        referenced_files,
        tracks,
    })
}

/// Compute exact `start_secs`, `end_secs`, `duration_secs`, and 75 Hz sector frame boundaries
/// for every track in a `CueSheet`. Groups contiguous runs sharing the same `audio_file`
/// so multi-`FILE` EAC sheets never mix timestamps across separate audio files.
pub fn finalize_track_timings(
    tracks: &mut [CueTrack],
    file_durations: &HashMap<PathBuf, Option<f64>>,
) {
    let mut run_start = 0usize;
    while run_start < tracks.len() {
        let audio_file = tracks[run_start].audio_file.clone();
        let mut run_end = run_start + 1;
        while run_end < tracks.len() && tracks[run_end].audio_file == audio_file {
            run_end += 1;
        }

        if !audio_file.as_os_str().is_empty() {
            for idx in run_start..run_end {
                let start_f = tracks[idx].start_frames_75;
                if idx + 1 < run_end {
                    let next_boundary_f = tracks[idx + 1]
                        .index00_frames_75
                        .filter(|&i00| i00 >= start_f)
                        .unwrap_or(tracks[idx + 1].index01_frames_75);
                    let end_f = next_boundary_f.max(start_f);
                    tracks[idx].end_frames_75 = Some(end_f);
                    tracks[idx].end_secs = Some(cue_frames_to_secs(end_f));
                    tracks[idx].duration_secs = cue_frames_to_secs(end_f.saturating_sub(start_f));
                } else if let Some(pinned_end_f) = tracks[idx].end_frames_75 {
                    let clamped_end_f =
                        if let Some(Some(total_secs)) = file_durations.get(&audio_file) {
                            if total_secs.is_finite() && *total_secs >= 0.0 {
                                let max_f = (*total_secs * 75.0).round() as u64;
                                pinned_end_f.min(max_f).max(start_f)
                            } else {
                                pinned_end_f.max(start_f)
                            }
                        } else {
                            pinned_end_f.max(start_f)
                        };
                    tracks[idx].end_frames_75 = Some(clamped_end_f);
                    tracks[idx].end_secs = Some(cue_frames_to_secs(clamped_end_f));
                    tracks[idx].duration_secs =
                        cue_frames_to_secs(clamped_end_f.saturating_sub(start_f));
                } else if let Some(Some(total_secs)) = file_durations.get(&audio_file) {
                    if total_secs.is_finite() {
                        let start_secs = tracks[idx].start_secs;
                        let end_secs = (*total_secs).max(start_secs);
                        let end_f = ((end_secs * 75.0).round() as u64).max(start_f);
                        tracks[idx].end_frames_75 = Some(end_f);
                        tracks[idx].end_secs = Some(end_secs);
                        tracks[idx].duration_secs = (end_secs - start_secs).max(0.0);
                    }
                }
            }
        }

        run_start = run_end;
    }
}

/// Resolve the audio file referenced by a CUE `FILE "..."` directive with multi-step fuzzy fallback.
pub fn resolve_cue_audio_file(cue_dir: &Path, cue_path: &Path, declared_name: &str) -> PathBuf {
    resolve_cue_audio_file_internal(cue_dir, cue_path, declared_name, true)
}

fn resolve_cue_audio_file_internal(
    cue_dir: &Path,
    cue_path: &Path,
    declared_name: &str,
    allow_single_file_fallback: bool,
) -> PathBuf {
    let trimmed = declared_name.trim();
    let basename = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim();

    let declared_is_unsupported = Path::new(basename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            UNSUPPORTED_CUE_EXTENSIONS
                .iter()
                .any(|u| ext.eq_ignore_ascii_case(u))
        })
        .unwrap_or(false);

    // Fast direct path ONLY when declared extension is playable.
    // If the CUE declares an unsupported `.ape`/`.wv`/`.opus` file (common in converted rips where
    // `Album.flac` or `Album.wav` sits beside the old `.cue`), prefer a playable same-stem sibling first!
    if !declared_is_unsupported {
        if !trimmed.is_empty() {
            let direct = cue_dir.join(trimmed);
            if direct.is_file() {
                return direct;
            }
        }
        if !basename.is_empty() {
            let by_name = cue_dir.join(basename);
            if by_name.is_file() {
                return by_name;
            }
        }
    }

    let dir_files: Vec<PathBuf> = fs::read_dir(cue_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file())
        .collect();

    if !declared_is_unsupported && !basename.is_empty() {
        let lower_base = basename.to_ascii_lowercase();
        if let Some(found) = dir_files.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_ascii_lowercase() == lower_base)
                .unwrap_or(false)
        }) {
            return found.clone();
        }
    }

    if let Some(declared_stem) = Path::new(basename).file_stem().and_then(|s| s.to_str()) {
        if !declared_stem.is_empty() {
            if let Some(found) = find_by_stem_and_audio_ext(&dir_files, declared_stem) {
                return found;
            }
        }
    }

    // Only allow cue-stem and lone-candidate fallbacks for single-FILE sheets so a missing
    // track in a multi-FILE EAC album never binds to a different track's audio file.
    if allow_single_file_fallback {
        if let Some(cue_stem) = cue_path.file_stem().and_then(|s| s.to_str()) {
            if !cue_stem.is_empty() {
                if let Some(found) = find_by_stem_and_audio_ext(&dir_files, cue_stem) {
                    return found;
                }
            }
        }

        let audio_candidates: Vec<&PathBuf> = dir_files
            .iter()
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|ext| {
                        let lower = ext.to_ascii_lowercase();
                        CUE_AUDIO_FALLBACK_EXTENSIONS.contains(&lower.as_str())
                    })
                    .unwrap_or(false)
            })
            .collect();

        if audio_candidates.len() == 1 {
            return audio_candidates[0].clone();
        }
    }

    // No playable replacement exists: if the declared `.ape`/`.wv`/`.opus` file itself is on disk,
    // return it so the decoder surfaces the explicit unsupported-codec guidance message.
    if declared_is_unsupported {
        if !trimmed.is_empty() {
            let direct = cue_dir.join(trimmed);
            if direct.is_file() {
                return direct;
            }
        }
        if !basename.is_empty() {
            let by_name = cue_dir.join(basename);
            if by_name.is_file() {
                return by_name;
            }
            let lower_base = basename.to_ascii_lowercase();
            if let Some(found) = dir_files.iter().find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_ascii_lowercase() == lower_base)
                    .unwrap_or(false)
            }) {
                return found.clone();
            }
        }
    }

    if !basename.is_empty() {
        cue_dir.join(basename)
    } else if !trimmed.is_empty() {
        cue_dir.join(trimmed)
    } else {
        PathBuf::new()
    }
}

const FLAC_CUESHEET_HEADER_LEN: usize = 128 + 8 + 1 + 258; // 395 bytes
const FLAC_CUESHEET_TRACK_HEADER_LEN: usize = 8 + 1 + 12 + 1 + 13 + 1; // 36 bytes
const FLAC_CUESHEET_INDEX_LEN: usize = 8 + 1 + 3; // 12 bytes
const MAX_FLAC_CUESHEET_BLOCK_BYTES: usize = 16 * 1024 * 1024;
const MAX_FLAC_METADATA_BLOCKS: usize = 256;

/// Extract an embedded CUE sheet from a FLAC file.
///
/// 1. Pure-binary parses `METADATA_BLOCK_CUESHEET` (block type 5, RFC 9639 §8.7) using `STREAMINFO`
///    sample rate to format exact `MM:SS:FF` (75 Hz) timestamps.
/// 2. Falls back to reading a Vorbis Comment `CUESHEET` tag via `lofty` when block type 5 is absent
///    or contains no audio tracks.
pub fn extract_embedded_cuesheet_from_flac(path: &Path) -> Result<Option<String>, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed to open FLAC file '{}': {}", path.display(), e))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("Failed to stat FLAC file '{}': {}", path.display(), e))?
        .len();

    if file_size >= 4 {
        let mut prefix = [0u8; 10];
        let prefix_read = read_exact_or_eof_u8(&mut file, &mut prefix)
            .map_err(|e| format!("Failed to read FLAC header '{}': {}", path.display(), e))?;

        let mut flac_offset: Option<u64> = None;
        if prefix_read >= 4 && &prefix[0..4] == b"fLaC" {
            flac_offset = Some(0);
        } else if prefix_read == 10 && &prefix[0..3] == b"ID3" {
            if let Some(id3_len) = flac_id3v2_prefix_size(&prefix) {
                if id3_len.saturating_add(4) <= file_size {
                    file.seek(SeekFrom::Start(id3_len)).map_err(|e| {
                        format!(
                            "Failed to seek past ID3v2 in FLAC '{}': {}",
                            path.display(),
                            e
                        )
                    })?;
                    let mut magic = [0u8; 4];
                    if read_exact_or_eof_u8(&mut file, &mut magic).unwrap_or(0) == 4
                        && &magic == b"fLaC"
                    {
                        flac_offset = Some(id3_len);
                    }
                }
            }
        }

        if let Some(start) = flac_offset {
            let mut pos = start + 4;
            let mut sample_rate: u32 = 44_100;
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("audio.flac");

            for _ in 0..MAX_FLAC_METADATA_BLOCKS {
                if pos.saturating_add(4) > file_size {
                    break;
                }
                file.seek(SeekFrom::Start(pos)).map_err(|e| {
                    format!(
                        "Failed to seek FLAC metadata block in '{}': {}",
                        path.display(),
                        e
                    )
                })?;
                let mut hdr = [0u8; 4];
                if file.read_exact(&mut hdr).is_err() {
                    break;
                }
                let is_last = (hdr[0] & 0x80) != 0;
                let block_type = hdr[0] & 0x7F;
                if block_type == 127 {
                    break;
                }
                let block_len =
                    ((hdr[1] as u64) << 16) | ((hdr[2] as u64) << 8) | (hdr[3] as u64);
                let data_start = pos + 4;
                let block_end = data_start.saturating_add(block_len);
                if block_end > file_size {
                    break;
                }

                if block_type == 0 && block_len == 34 {
                    let mut si = [0u8; 34];
                    if file.read_exact(&mut si).is_ok() {
                        let packed = u64::from_be_bytes([
                            si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
                        ]);
                        let sr = ((packed >> 44) & 0xF_FFFF) as u32;
                        if sr > 0 {
                            sample_rate = sr;
                        }
                    }
                } else if block_type == 5
                    && (block_len as usize) >= FLAC_CUESHEET_HEADER_LEN + 1
                    && (block_len as usize) <= MAX_FLAC_CUESHEET_BLOCK_BYTES
                {
                    let mut block_data = vec![0u8; block_len as usize];
                    if file.read_exact(&mut block_data).is_ok() {
                        if let Some(cue_text) =
                            parse_flac_cuesheet_block(&block_data, file_name, sample_rate)
                        {
                            return Ok(Some(cue_text));
                        }
                    }
                }

                pos = block_end;
                if is_last {
                    break;
                }
            }
        }
    }

    extract_vorbis_cuesheet_via_lofty(path)
}

fn read_exact_or_eof_u8(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match file.read(&mut buf[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(read_total)
}

fn flac_id3v2_prefix_size(header10: &[u8; 10]) -> Option<u64> {
    if &header10[0..3] != b"ID3" {
        return None;
    }
    if (header10[6] | header10[7] | header10[8] | header10[9]) & 0x80 != 0 {
        return None;
    }
    let body = ((header10[6] as u64) << 21)
        | ((header10[7] as u64) << 14)
        | ((header10[8] as u64) << 7)
        | (header10[9] as u64);
    let footer = if (header10[5] & 0x10) != 0 { 10 } else { 0 };
    10u64.checked_add(body)?.checked_add(footer)
}

fn trim_ascii_nul_field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn sample_offset_to_cue_timestamp(sample_offset: u64, sample_rate: u32) -> String {
    let sr = if sample_rate > 0 { sample_rate } else { 44_100 };
    let frames_75 = ((sample_offset as u128).saturating_mul(75) / (sr as u128)) as u64;
    let ff = frames_75 % 75;
    let total_secs = frames_75 / 75;
    let ss = total_secs % 60;
    let mm = total_secs / 60;
    format!("{mm:02}:{ss:02}:{ff:02}")
}

fn parse_flac_cuesheet_block(data: &[u8], file_name: &str, sample_rate: u32) -> Option<String> {
    if data.len() < FLAC_CUESHEET_HEADER_LEN + 1 {
        return None;
    }
    let catalog = trim_ascii_nul_field(&data[0..128]);
    let is_cd = (data[136] & 0x80) != 0;
    let num_tracks = data[FLAC_CUESHEET_HEADER_LEN] as usize;
    let mut offset = FLAC_CUESHEET_HEADER_LEN + 1;
    let effective_sr = if sample_rate > 0 { sample_rate } else { 44_100 };

    let mut out = String::new();
    if !catalog.is_empty() {
        out.push_str(&format!("CATALOG {catalog}\n"));
    }
    out.push_str(&format!("FILE \"{file_name}\" WAVE\n"));

    let mut audio_track_count = 0usize;
    for _ in 0..num_tracks {
        if offset.checked_add(FLAC_CUESHEET_TRACK_HEADER_LEN)? > data.len() {
            return None;
        }
        let track_offset = u64::from_be_bytes(data[offset..offset + 8].try_into().ok()?);
        let track_no = data[offset + 8];
        let isrc = trim_ascii_nul_field(&data[offset + 9..offset + 21]);
        let flags = data[offset + 21];
        let is_audio = (flags & 0x80) == 0;
        let pre_emphasis = (flags & 0x40) != 0;
        let num_indices = data[offset + 35] as usize;
        offset += FLAC_CUESHEET_TRACK_HEADER_LEN;

        let indices_bytes = num_indices.checked_mul(FLAC_CUESHEET_INDEX_LEN)?;
        if offset.checked_add(indices_bytes)? > data.len() {
            return None;
        }

        let is_lead_out = (is_cd && track_no == 170) || (!is_cd && track_no == 255);
        if is_lead_out {
            offset += indices_bytes;
            continue;
        }

        let mode = if is_audio { "AUDIO" } else { "MODE1/2352" };
        out.push_str(&format!("  TRACK {track_no:02} {mode}\n"));
        if !isrc.is_empty() {
            out.push_str(&format!("    ISRC {isrc}\n"));
        }
        if pre_emphasis {
            out.push_str("    FLAGS PRE\n");
        }
        if is_audio {
            audio_track_count += 1;
        }

        if num_indices == 0 {
            let ts = sample_offset_to_cue_timestamp(track_offset, effective_sr);
            out.push_str(&format!("    INDEX 01 {ts}\n"));
        } else {
            for i in 0..num_indices {
                let idx_off = offset + i * FLAC_CUESHEET_INDEX_LEN;
                let rel_samples =
                    u64::from_be_bytes(data[idx_off..idx_off + 8].try_into().ok()?);
                let idx_num = data[idx_off + 8];
                let abs_samples = track_offset.saturating_add(rel_samples);
                let ts = sample_offset_to_cue_timestamp(abs_samples, effective_sr);
                out.push_str(&format!("    INDEX {idx_num:02} {ts}\n"));
            }
        }

        offset += indices_bytes;
    }

    if audio_track_count == 0 {
        None
    } else {
        Some(out)
    }
}

fn extract_vorbis_cuesheet_via_lofty(path: &Path) -> Result<Option<String>, String> {
    let tagged = Probe::open(path)
        .map_err(|e| format!("Failed to open FLAC '{}': {}", path.display(), e))?
        .guess_file_type()
        .map_err(|e| format!("Failed to guess file type for '{}': {}", path.display(), e))?
        .options(ParseOptions::new().read_properties(false))
        .read()
        .map_err(|e| format!("Failed to read tags from '{}': {}", path.display(), e))?;

    for tag in tagged.tags() {
        for item in tag.items() {
            let ItemKey::Unknown(key) = item.key() else {
                continue;
            };
            if key.eq_ignore_ascii_case("CUESHEET") {
                if let Some(text) = item.value().text() {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Ok(Some(trimmed.to_string()));
                    }
                }
            }
        }
    }
    Ok(None)
}

fn find_by_stem_and_audio_ext(dir_files: &[PathBuf], target_stem: &str) -> Option<PathBuf> {
    let target_lower = target_stem.to_ascii_lowercase();
    for ext in CUE_AUDIO_FALLBACK_EXTENSIONS {
        if let Some(found) = dir_files.iter().find(|p| {
            let stem_matches = p
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase() == target_lower)
                .unwrap_or(false);
            let ext_matches = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case(ext))
                .unwrap_or(false);
            stem_matches && ext_matches
        }) {
            return Some(found.clone());
        }
    }
    None
}

fn split_keyword(line: &str) -> (&str, &str) {
    let trimmed = line.trim();
    match trimmed.find(|c: char| c.is_whitespace()) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
        None => (trimmed, ""),
    }
}

fn unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn parse_file_directive(rest: &str) -> Option<String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after_open) = trimmed.strip_prefix('"') {
        if let Some(end_quote) = after_open.find('"') {
            return Some(after_open[..end_quote].to_string());
        }
        return Some(after_open.trim().to_string());
    }
    let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() >= 2 {
        if let Some(last_tok) = tokens.last() {
            let last = last_tok.to_ascii_uppercase();
            if matches!(last.as_str(), "WAVE" | "BINARY" | "MP3" | "AIFF" | "MOTOROLA") {
                tokens.pop();
            }
        }
    }
    let joined = tokens.join(" ");
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn cue_fallback_extensions_exclude_unsupported_ape_wv_opus_and_prefer_playable() {
        for unsupported in ["ape", "wv", "opus"] {
            assert!(
                !CUE_AUDIO_FALLBACK_EXTENSIONS.contains(&unsupported),
                "{unsupported} must not be in CUE_AUDIO_FALLBACK_EXTENSIONS"
            );
        }

        let tmp = TempDir::new().unwrap();
        let cue_path = tmp.path().join("CDImage.cue");
        let ape_path = tmp.path().join("CDImage.ape");
        let wav_path = tmp.path().join("CDImage.wav");
        fs::write(&ape_path, b"MAC ").unwrap();
        fs::write(&wav_path, b"RIFF").unwrap();

        // Even if CUE still declares "CDImage.ape", playable "CDImage.wav" sibling wins.
        let resolved = resolve_cue_audio_file(tmp.path(), &cue_path, "CDImage.ape");
        assert_eq!(resolved, wav_path);

        // If ONLY "CDImage.ape" exists, resolve to it so decoder returns explicit guidance error.
        fs::remove_file(&wav_path).unwrap();
        let only_ape = resolve_cue_audio_file(tmp.path(), &cue_path, "CDImage.ape");
        assert_eq!(only_ape, ape_path);
    }

    #[test]
    fn exact_75hz_integer_timestamp_math_has_zero_float_drift() {
        let f_zero = parse_cue_timestamp_frames("00:00:00").unwrap();
        assert_eq!(f_zero, 0);
        assert_eq!(cue_frames_to_sample_offset(f_zero, 44_100), 0);

        let f_one_frame = parse_cue_timestamp_frames("00:00:01").unwrap();
        assert_eq!(f_one_frame, 1);
        assert_eq!(cue_frames_to_sample_offset(f_one_frame, 44_100), 588);

        let f_one_sec = parse_cue_timestamp_frames("00:01:00").unwrap();
        assert_eq!(f_one_sec, 75);
        assert_eq!(cue_frames_to_sample_offset(f_one_sec, 44_100), 44_100);

        let f_long = parse_cue_timestamp_frames("105:12:30").unwrap();
        let expected_f = (105 * 60 + 12) * 75 + 30;
        assert_eq!(f_long, expected_f);
        assert_eq!(
            cue_frames_to_sample_offset(f_long, 44_100),
            expected_f * 588
        );
        assert_eq!(
            cue_frames_to_sample_offset(f_long, 48_000),
            expected_f * 640
        );
        assert_eq!(cue_frames_to_sample_offset(f_long, 0), 0);
    }

    #[test]
    fn multi_file_eac_noncompliant_boundaries_and_missing_file_safety() {
        let tmp = TempDir::new().unwrap();
        let f1 = tmp.path().join("01 - One.flac");
        let f2 = tmp.path().join("02 - Two.flac");
        fs::write(&f1, b"fLaC").unwrap();
        fs::write(&f2, b"fLaC").unwrap();
        let cue_path = tmp.path().join("Album.cue");

        let eac_cue = r#"PERFORMER "Artist"
TITLE "Multi"
FILE "01 - One.flac" WAVE
  TRACK 01 AUDIO
    TITLE "One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Two"
    INDEX 00 03:45:12
FILE "02 - Two.flac" WAVE
    INDEX 01 00:00:00
"#;
        let sheet = parse_cue_str(eac_cue, &cue_path, tmp.path()).unwrap();
        assert_eq!(sheet.tracks.len(), 2);
        assert_eq!(sheet.tracks[0].audio_file, f1);
        assert_eq!(sheet.tracks[0].end_frames_75, Some((3 * 60 + 45) * 75 + 12));
        assert_eq!(sheet.tracks[1].audio_file, f2);
        assert_eq!(sheet.tracks[1].start_frames_75, 0);
        assert_eq!(sheet.tracks[1].index00_frames_75, None);

        // Remove f1: Track 01 MUST NOT fall back to f2!
        fs::remove_file(&f1).unwrap();
        let sheet_missing = parse_cue_str(eac_cue, &cue_path, tmp.path()).unwrap();
        assert!(!sheet_missing.tracks[0].audio_file.is_file());
        assert_eq!(sheet_missing.tracks[0].audio_file, f1);
        assert_eq!(sheet_missing.tracks[1].audio_file, f2);
    }

    #[test]
    fn extract_embedded_cuesheet_from_flac_block_type_5() {
        let tmp = TempDir::new().unwrap();
        let flac_path = tmp.path().join("Master.flac");

        let mut flac = Vec::new();
        flac.extend_from_slice(b"fLaC");

        // Block 0: STREAMINFO (34 bytes), 44100 Hz, 2ch, 16-bit
        flac.push(0x00);
        flac.extend_from_slice(&34u32.to_be_bytes()[1..4]);
        let mut si = [0u8; 34];
        let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 441_000u64;
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        flac.extend_from_slice(&si);

        // Block 5: CUESHEET (is_last = true)
        let mut cs = Vec::new();
        let mut catalog = [0u8; 128];
        catalog[..13].copy_from_slice(b"0123456789012");
        cs.extend_from_slice(&catalog);
        cs.extend_from_slice(&88_200u64.to_be_bytes()); // lead-in
        cs.push(0x80); // is_cd = true
        cs.extend_from_slice(&[0u8; 258]); // reserved
        cs.push(3); // 2 audio tracks + lead-out 170

        // Track 1 @ 0
        cs.extend_from_slice(&0u64.to_be_bytes());
        cs.push(1);
        cs.extend_from_slice(&[0u8; 12]);
        cs.push(0x00); // audio
        cs.extend_from_slice(&[0u8; 13]);
        cs.push(1);
        cs.extend_from_slice(&0u64.to_be_bytes());
        cs.push(1);
        cs.extend_from_slice(&[0u8; 3]);

        // Track 2 @ 5 seconds (220,500 samples), INDEX 00 @ 5s, INDEX 01 @ +588 samples
        cs.extend_from_slice(&220_500u64.to_be_bytes());
        cs.push(2);
        cs.extend_from_slice(&[0u8; 12]);
        cs.push(0x00); // audio
        cs.extend_from_slice(&[0u8; 13]);
        cs.push(2);
        cs.extend_from_slice(&0u64.to_be_bytes());
        cs.push(0);
        cs.extend_from_slice(&[0u8; 3]);
        cs.extend_from_slice(&588u64.to_be_bytes());
        cs.push(1);
        cs.extend_from_slice(&[0u8; 3]);

        // Lead-out track 170 @ 10 seconds
        cs.extend_from_slice(&441_000u64.to_be_bytes());
        cs.push(170);
        cs.extend_from_slice(&[0u8; 12]);
        cs.push(0x00);
        cs.extend_from_slice(&[0u8; 13]);
        cs.push(0);

        flac.push(0x85); // is_last=1, type=5
        flac.extend_from_slice(&(cs.len() as u32).to_be_bytes()[1..4]);
        flac.extend_from_slice(&cs);
        fs::write(&flac_path, &flac).unwrap();

        let extracted = extract_embedded_cuesheet_from_flac(&flac_path)
            .unwrap()
            .expect("should extract embedded cuesheet");
        assert!(extracted.contains("CATALOG 0123456789012"));
        assert!(extracted.contains("TRACK 01 AUDIO"));
        assert!(extracted.contains("INDEX 01 00:00:00"));
        assert!(extracted.contains("TRACK 02 AUDIO"));
        assert!(extracted.contains("INDEX 00 00:05:00"));
        assert!(extracted.contains("INDEX 01 00:05:01"));
        assert!(!extracted.contains("TRACK 170"));

        let parsed = parse_cue_str(&extracted, &flac_path, tmp.path()).unwrap();
        assert_eq!(parsed.tracks.len(), 2);
        assert_eq!(parsed.tracks[1].index00_frames_75, Some(375));
        assert_eq!(parsed.tracks[1].index01_frames_75, 376);
    }
}
