use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use encoding_rs::{GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE};

use crate::error::{AppError, AppResult};

/// Common audio extensions ordered by likelihood for Hi-Res CUE fuzzy filename fallback.
pub const CUE_AUDIO_FALLBACK_EXTENSIONS: &[&str] = &[
    "flac", "ape", "wv", "wav", "aiff", "aif", "dsf", "dff", "m4a", "alac", "mp3", "opus", "ogg",
];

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
}

#[derive(Debug, Clone)]
pub struct CueSheet {
    pub cue_path: PathBuf,
    pub album_title: Option<String>,
    pub album_performer: Option<String>,
    pub genre: Option<String>,
    pub date: Option<String>,
    pub composer: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub release_year: Option<u32>,
    pub disc_no: u32,
    pub referenced_files: Vec<PathBuf>,
    pub tracks: Vec<CueTrack>,
}

/// Extract a valid 4-digit release year in `1900..=2100` from a date/year tag or CUE `REM DATE`/`REM YEAR`.
pub fn parse_valid_release_year(raw: &str) -> Option<u32> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '[' | ']'))
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    let bytes = trimmed.as_bytes();
    if bytes.len() >= 4
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && !matches!(bytes.get(4), Some(b) if b.is_ascii_digit())
    {
        if let Ok(year_str) = std::str::from_utf8(&bytes[0..4]) {
            if let Ok(year) = year_str.parse::<u32>() {
                if (1900..=2100).contains(&year) {
                    return Some(year);
                }
            }
        }
    }

    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i - start == 4 {
            if let Ok(year_str) = std::str::from_utf8(&bytes[start..i]) {
                if let Ok(year) = year_str.parse::<u32>() {
                    if (1900..=2100).contains(&year) {
                        return Some(year);
                    }
                }
            }
        }
    }

    None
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

    // Both decoded without hard errors (`GB18030` is a 2-byte superset that accepts Shift-JIS
    // `0x81..=0x9F` lead bytes without error). Distinguish genuine Shift-JIS from GBK/CP936 via
    // fullwidth vs halfwidth Kana and Shift-JIS `0x81..=0x9F` vs GB2312 `0xB0..=0xF7` byte pairs.
    let sjis_kana = count_japanese_kana(&sjis_text);
    let gb_kana = count_japanese_kana(&gb_text);
    let sjis_halfwidth_kana = count_halfwidth_katakana(&sjis_text);
    let (sjis_low_lead_pairs, gb2312_pairs) = scan_multibyte_lead_profile(bytes);

    if !sjis_had_errors && sjis_halfwidth_kana == 0 {
        if sjis_kana > gb_kana && (sjis_low_lead_pairs > 0 || sjis_kana >= 2) {
            return sjis_text.into_owned();
        }
        if sjis_low_lead_pairs > 0 && gb2312_pairs == 0 {
            return sjis_text.into_owned();
        }
    }
    if !sjis_had_errors && sjis_kana >= 3 && sjis_kana > gb_kana * 2 {
        return sjis_text.into_owned();
    }

    gb_text.into_owned()
}

fn count_japanese_kana(s: &str) -> usize {
    s.chars()
        .filter(|&c| {
            ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c)
        })
        .count()
}

fn count_halfwidth_katakana(s: &str) -> usize {
    s.chars()
        .filter(|&c| ('\u{FF65}'..='\u{FF9F}').contains(&c))
        .count()
}

fn scan_multibyte_lead_profile(bytes: &[u8]) -> (usize, usize) {
    let mut sjis_low_leads = 0usize;
    let mut gb2312_leads = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            i += 1;
            continue;
        }
        let Some(&b1) = bytes.get(i + 1) else {
            break;
        };
        if (0x81..=0x9F).contains(&b0) && ((0x40..=0x7E).contains(&b1) || (0x80..=0xFC).contains(&b1))
        {
            sjis_low_leads += 1;
        }
        if (0xB0..=0xF7).contains(&b0) && (0xA1..=0xFE).contains(&b1) {
            gb2312_leads += 1;
        }
        i += 2;
    }
    (sjis_low_leads, gb2312_leads)
}

/// Parse a CUE timestamp `MM:SS:FF` (75 frames per second) into seconds.
/// Supports minutes > 99 (e.g., `105:12:30`).
pub fn parse_cue_timestamp(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split(':');
    let mm: u64 = parts.next()?.trim().parse().ok()?;
    let ss: u64 = parts.next()?.trim().parse().ok()?;
    let ff: u64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || ss >= 60 || ff >= 75 {
        return None;
    }
    Some((mm as f64) * 60.0 + (ss as f64) + (ff as f64) / 75.0)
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
/// Track `end_secs` and `duration_secs` are populated for all non-final tracks per audio file;
/// call `finalize_track_timings` with file total durations to finalize the last track of each file.
pub fn parse_cue_str(content: &str, cue_path: &Path, cue_dir: &Path) -> AppResult<CueSheet> {
    let mut album_title: Option<String> = None;
    let mut album_performer: Option<String> = None;
    let mut genre: Option<String> = None;
    let mut date: Option<String> = None;
    let mut album_composer: Option<String> = None;
    let mut label: Option<String> = None;
    let mut catalog_no: Option<String> = None;
    let mut release_year: Option<u32> = None;
    let mut disc_no: u32 = 1;

    let mut current_declared_file: Option<String> = None;
    let mut current_resolved_file: Option<PathBuf> = None;
    let mut referenced_files: Vec<PathBuf> = Vec::new();
    let mut referenced_set: HashSet<PathBuf> = HashSet::new();

    #[derive(Debug)]
    struct PendingTrack {
        track_no: u32,
        title: Option<String>,
        performer: Option<String>,
        composer: Option<String>,
        declared_file: String,
        audio_file: PathBuf,
        index00_secs: Option<f64>,
        index01_secs: Option<f64>,
    }

    let mut pending_tracks: Vec<PendingTrack> = Vec::new();
    let mut current_track: Option<PendingTrack> = None;
    let mut in_non_audio_track = false;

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
                    "GENRE" => {
                        if current_track.is_none() || genre.is_none() {
                            genre = Some(val);
                        }
                    }
                    "DATE" | "YEAR" => {
                        if current_track.is_none() {
                            if date.is_none() || rem_key.eq_ignore_ascii_case("DATE") {
                                date = Some(val.clone());
                            }
                            if let Some(y) = parse_valid_release_year(&val) {
                                release_year = Some(y);
                            }
                        } else if release_year.is_none() {
                            if let Some(y) = parse_valid_release_year(&val) {
                                release_year = Some(y);
                            }
                        }
                    }
                    "DISCNUMBER" | "DISC" => {
                        let head = val.split('/').next().unwrap_or(&val).trim();
                        if let Ok(n) = head.parse::<u32>() {
                            if n > 0 {
                                disc_no = n;
                            }
                        }
                    }
                    "COMPOSER" => {
                        if !in_non_audio_track {
                            if let Some(track) = current_track.as_mut() {
                                track.composer = Some(val);
                            } else {
                                album_composer = Some(val);
                            }
                        }
                    }
                    "LABEL" | "PUBLISHER" | "ORGANIZATION" => {
                        if current_track.is_none() || label.is_none() {
                            label = Some(val);
                        }
                    }
                    "CATALOG" | "CATALOGNUMBER" | "CATALOGID" | "LABELNO" => {
                        if current_track.is_none() || catalog_no.is_none() {
                            catalog_no = Some(val);
                        }
                    }
                    _ => {}
                }
            }
            "CATALOG" => {
                if current_track.is_none() {
                    let val = unquote(rest);
                    if !val.is_empty() && catalog_no.is_none() {
                        catalog_no = Some(val);
                    }
                }
            }
            "SONGWRITER" => {
                if in_non_audio_track {
                    continue;
                }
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
                if in_non_audio_track {
                    continue;
                }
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
                if in_non_audio_track {
                    continue;
                }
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
                if let Some(finished) = current_track.take() {
                    pending_tracks.push(finished);
                }
                in_non_audio_track = false;
                if let Some(declared) = parse_file_directive(rest) {
                    let resolved = resolve_cue_audio_file(cue_dir, cue_path, &declared);
                    if referenced_set.insert(resolved.clone()) {
                        referenced_files.push(resolved.clone());
                    }
                    current_declared_file = Some(declared);
                    current_resolved_file = Some(resolved);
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
                    in_non_audio_track = true;
                    continue;
                }
                in_non_audio_track = false;
                if let Ok(track_no) = num_str.parse::<u32>() {
                    let declared = current_declared_file.clone().unwrap_or_default();
                    let resolved = current_resolved_file
                        .clone()
                        .unwrap_or_else(|| resolve_cue_audio_file(cue_dir, cue_path, &declared));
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
                        index00_secs: None,
                        index01_secs: None,
                    });
                }
            }
            "INDEX" => {
                if in_non_audio_track {
                    continue;
                }
                if let Some(track) = current_track.as_mut() {
                    let mut parts = rest.split_whitespace();
                    let idx_num = parts.next().unwrap_or("");
                    let ts_str = parts.next().unwrap_or("");
                    if let Some(secs) = parse_cue_timestamp(ts_str) {
                        match idx_num {
                            "00" | "0" => track.index00_secs = Some(secs),
                            "01" | "1" => track.index01_secs = Some(secs),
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
        return Err(AppError::Parse(format!(
            "CUE sheet '{}' contains no AUDIO tracks",
            cue_path.display()
        )));
    }

    let mut tracks: Vec<CueTrack> = pending_tracks
        .into_iter()
        .map(|pt| {
            let start_secs = pt.index01_secs.or(pt.index00_secs).unwrap_or(0.0);
            let title = pt
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("Track {:02}", pt.track_no));
            CueTrack {
                track_no: pt.track_no,
                disc_no,
                title,
                performer: pt.performer.or_else(|| album_performer.clone()),
                composer: pt.composer.or_else(|| album_composer.clone()),
                declared_file: pt.declared_file,
                audio_file: pt.audio_file,
                index00_secs: pt.index00_secs,
                index01_secs: start_secs,
                start_secs,
                end_secs: None,
                duration_secs: 0.0,
            }
        })
        .collect();

    // Pre-compute inter-track boundaries even before total audio file durations are known.
    let empty_durations: HashMap<PathBuf, Option<f64>> = HashMap::new();
    finalize_track_timings(&mut tracks, &empty_durations);

    Ok(CueSheet {
        cue_path: cue_path.to_path_buf(),
        album_title,
        album_performer,
        genre,
        date,
        composer: album_composer,
        label,
        catalog_no,
        release_year,
        disc_no,
        referenced_files,
        tracks,
    })
}

/// Compute exact `start_secs`, `end_secs`, and `duration_secs` for every track in a `CueSheet`.
/// Tracks sharing the same underlying audio file are timed sequentially; the last track of each
/// audio file uses `file_durations[audio_file]` when available.
pub fn finalize_track_timings(
    tracks: &mut [CueTrack],
    file_durations: &HashMap<PathBuf, Option<f64>>,
) {
    // Group track indices by referenced audio file so multi-FILE CUE sheets compute cleanly.
    let mut by_file: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (idx, track) in tracks.iter().enumerate() {
        by_file
            .entry(track.audio_file.clone())
            .or_default()
            .push(idx);
    }

    for (audio_file, indices) in by_file {
        let count = indices.len();
        for pos in 0..count {
            let cur_idx = indices[pos];
            let start = tracks[cur_idx].start_secs;
            if pos + 1 < count {
                let next_idx = indices[pos + 1];
                let next_boundary = tracks[next_idx]
                    .index00_secs
                    .filter(|&i00| i00 >= start)
                    .unwrap_or(tracks[next_idx].index01_secs);
                let end = next_boundary.max(start);
                tracks[cur_idx].end_secs = Some(end);
                tracks[cur_idx].duration_secs = (end - start).max(0.0);
            } else if let Some(Some(total_secs)) = file_durations.get(&audio_file) {
                let end = (*total_secs).max(start);
                tracks[cur_idx].end_secs = Some(end);
                tracks[cur_idx].duration_secs = (end - start).max(0.0);
            }
        }
    }
}

/// Resolve the audio file referenced by a CUE `FILE "..."` directive.
///
/// Fallback chain:
/// 1. Exact relative path `cue_dir / declared_name`
/// 2. Stripped basename in `cue_dir` (handles embedded Windows/Unix paths like `D:\Rip\CDImage.wav`,
///    plus case-insensitive filename match)
/// 3. Same file stem with common lossless/audio extensions (`.flac`, `.ape`, `.wav`, `.wv`, ...)
/// 4. Same stem as the `.cue` file itself with common audio extensions
/// 5. If `cue_dir` contains exactly one supported audio file, match that file
/// 6. Otherwise return `cue_dir / basename` as the unresolved path.
pub fn resolve_cue_audio_file(cue_dir: &Path, cue_path: &Path, declared_name: &str) -> PathBuf {
    let trimmed = declared_name.trim();
    if !trimmed.is_empty() {
        let direct = cue_dir.join(trimmed);
        if direct.is_file() {
            return direct;
        }
    }

    // Extract basename cleanly across both Windows '\' and Unix '/' separators.
    let basename = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim();

    if !basename.is_empty() && basename != trimmed {
        let by_name = cue_dir.join(basename);
        if by_name.is_file() {
            return by_name;
        }
    }

    // Enumerate files in cue_dir once for case-insensitive and fuzzy fallback checks.
    let dir_files: Vec<PathBuf> = fs::read_dir(cue_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let entry = e.ok()?;
            let is_file = entry
                .file_type()
                .ok()
                .is_some_and(|ft| ft.is_file() || (ft.is_symlink() && entry.path().is_file()));
            is_file.then(|| entry.path())
        })
        .collect();

    // Step 2b: case-insensitive exact filename match (Unicode-aware).
    if !basename.is_empty() {
        let lower_base = basename.to_lowercase();
        if let Some(found) = dir_files.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_lowercase() == lower_base)
                .unwrap_or(false)
        }) {
            return found.clone();
        }
    }

    // Step 3: same stem as declared audio file, swapping extension (e.g., CDImage.wav -> CDImage.flac/ape/wv/aiff/dsf/dff).
    if let Some(declared_stem) = Path::new(basename).file_stem().and_then(|s| s.to_str()) {
        if !declared_stem.is_empty() {
            if let Some(found) = find_by_stem_and_audio_ext(&dir_files, declared_stem) {
                return found;
            }
            // Step 3b: EAC double-extension stem (e.g. `CDImage.ape.wav` -> `CDImage.ape` / `CDImage.flac`).
            if let Some(inner_stem) = strip_secondary_audio_ext(declared_stem) {
                if let Some(found) = find_by_stem_and_audio_ext(&dir_files, inner_stem) {
                    return found;
                }
            }
        }
    }

    // Step 4: same stem as the `.cue` file itself (e.g., Album.cue or Album.wav.cue -> Album.flac).
    if let Some(cue_stem) = cue_path.file_stem().and_then(|s| s.to_str()) {
        if !cue_stem.is_empty() {
            if let Some(found) = find_by_stem_and_audio_ext(&dir_files, cue_stem) {
                return found;
            }
            if let Some(inner_cue_stem) = strip_secondary_audio_ext(cue_stem) {
                if let Some(found) = find_by_stem_and_audio_ext(&dir_files, inner_cue_stem) {
                    return found;
                }
            }
        }
    }

    // Step 5: single unambiguous audio file in directory heuristic.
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

    if !basename.is_empty() {
        cue_dir.join(basename)
    } else {
        cue_dir.join(trimmed)
    }
}

fn strip_secondary_audio_ext(stem: &str) -> Option<&str> {
    let p = Path::new(stem);
    let ext = p.extension()?.to_str()?;
    let lower = ext.to_ascii_lowercase();
    if CUE_AUDIO_FALLBACK_EXTENSIONS.contains(&lower.as_str()) {
        p.file_stem()?.to_str().filter(|s| !s.is_empty())
    } else {
        None
    }
}

fn find_by_stem_and_audio_ext(dir_files: &[PathBuf], target_stem: &str) -> Option<PathBuf> {
    let target_lower = target_stem.to_lowercase();
    for ext in CUE_AUDIO_FALLBACK_EXTENSIONS {
        if let Some(found) = dir_files.iter().find(|p| {
            let stem_matches = p
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_lowercase() == target_lower)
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

/// Unescape CUE string escape sequences (`\"` -> `"` and `""` -> `"`) while leaving
/// ordinary backslashes (such as Windows path separators `D:\Rip\CDImage.wav`) intact.
fn unescape_cue_quoted(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'"') {
            chars.next();
            out.push('"');
        } else if ch == '"' && chars.peek() == Some(&'"') {
            chars.next();
            out.push('"');
        } else {
            out.push(ch);
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        unescape_cue_quoted(&trimmed[1..trimmed.len() - 1])
            .trim()
            .to_string()
    } else {
        unescape_cue_quoted(trimmed)
    }
}

fn is_cue_file_format_token(token: &str) -> bool {
    matches!(
        token.to_ascii_uppercase().as_str(),
        "WAVE" | "BINARY" | "MP3" | "AIFF" | "MOTOROLA" | "FLAC" | "APE" | "WV" | "DSF" | "DFF"
    )
}

/// Extract filename from a `FILE` directive payload such as:
/// - `"CDImage.wav" WAVE`
/// - `"12\" Vinyl \"Master\".wav" WAVE`
/// - `CDImage.flac WAVE`
/// - `"Album - Disc 1.ape" BINARY`
fn parse_file_directive(rest: &str) -> Option<String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after_open) = trimmed.strip_prefix('"') {
        if let Some(end_quote) = after_open.rfind('"') {
            let raw_name = &after_open[..end_quote];
            let unescaped = unescape_cue_quoted(raw_name).trim().to_string();
            return (!unescaped.is_empty()).then_some(unescaped);
        }
        let unescaped = unescape_cue_quoted(after_open).trim().to_string();
        return (!unescaped.is_empty()).then_some(unescaped);
    }
    // Unquoted: last whitespace-separated token is usually WAVE/BINARY/MP3/AIFF/MOTOROLA/FLAC/APE/WV
    let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() >= 2 {
        if let Some(&last) = tokens.last() {
            if is_cue_file_format_token(last) {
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
    fn test_decode_cue_bytes_utf8_bom_gbk_and_shift_jis() {
        // 1. UTF-8 with BOM
        let utf8_text = "TITLE \"夜曲\"\nPERFORMER \"周杰伦\"\n";
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(utf8_text.as_bytes());
        assert_eq!(decode_cue_bytes(&utf8_bom), utf8_text);

        // 2. GBK (CP936) Chinese CUE
        let gbk_src = "PERFORMER \"蔡琴\"\nTITLE \"民歌蔡琴\"\nFILE \"CDImage.ape\" WAVE\n";
        let (gbk_bytes, _, _) = GB18030.encode(gbk_src);
        let gbk_decoded = decode_cue_bytes(&gbk_bytes);
        assert!(gbk_decoded.contains("蔡琴"));
        assert!(gbk_decoded.contains("民歌蔡琴"));

        // 3. Shift-JIS Japanese CUE — including short 1-kana ("春の海") and 0-kana Kanji ("久石譲")!
        let sjis_src = "PERFORMER \"久石譲\"\nTITLE \"春の海\"\nFILE \"CDImage.wav\" WAVE\n";
        let (sjis_bytes, _, _) = SHIFT_JIS.encode(sjis_src);
        let sjis_decoded = decode_cue_bytes(&sjis_bytes);
        assert!(
            sjis_decoded.contains("久石譲") && sjis_decoded.contains("春の海"),
            "Shift-JIS short Kana/Kanji title misdecoded as: {sjis_decoded}"
        );
    }

    #[test]
    fn test_cdda_75fps_sector_precision_index00_pregap_and_escaped_quotes() {
        let tmp = TempDir::new().unwrap();
        let flac_path = tmp.path().join("12_Inch_Master.flac");
        fs::write(&flac_path, b"dummy").unwrap();
        let cue_path = tmp.path().join("Album.cue");

        // 1 frame = 1/75s (= 588 stereo 44.1 kHz PCM frames).
        // Includes MODE1/2352 CD-Extra data track, escaped quotes `\"` & `""`, and INDEX 00 pre-gap.
        let cue_content = r#"REM GENRE "Classical"
REM DATE 1985
REM DISCNUMBER "2/3"
PERFORMER "Karajan & \"Berliner\" Philharmoniker"
TITLE "Symphony No. 9 ""Choral"""
FILE "D:\Rip\12_Inch_Master.wav" WAVE
  TRACK 01 AUDIO
    TITLE "I. Allegro \"ma non\" troppo"
    PERFORMER "Herbert \"von\" Karajan"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "II. Molto vivace"
    INDEX 00 00:10:37
    INDEX 01 00:12:74
  TRACK 03 MODE1/2352
    TITLE "CD-EXTRA DATA TRACK"
    INDEX 01 00:25:00
"#;

        let mut sheet = parse_cue_str(cue_content, &cue_path, tmp.path()).unwrap();
        let mut durs = HashMap::new();
        durs.insert(flac_path.clone(), Some(25.0));
        finalize_track_timings(&mut sheet.tracks, &durs);

        assert_eq!(sheet.disc_no, 2);
        assert_eq!(
            sheet.album_performer.as_deref(),
            Some("Karajan & \"Berliner\" Philharmoniker")
        );
        assert_eq!(
            sheet.album_title.as_deref(),
            Some("Symphony No. 9 \"Choral\"")
        );
        // Non-audio MODE1/2352 track must be skipped without polluting album_title
        assert_eq!(sheet.tracks.len(), 2);

        // Automatic extension fallback: `D:\Rip\12_Inch_Master.wav` -> `<tmp>/12_Inch_Master.flac`
        assert_eq!(sheet.tracks[0].audio_file, flac_path);
        assert_eq!(sheet.tracks[0].title, "I. Allegro \"ma non\" troppo");
        assert_eq!(
            sheet.tracks[0].performer.as_deref(),
            Some("Herbert \"von\" Karajan")
        );

        // Track 1 ends strictly at Track 2's INDEX 00 pre-gap (10 + 37/75 s), NOT INDEX 01!
        let expected_idx00 = 10.0 + 37.0 / 75.0;
        let expected_idx01 = 12.0 + 74.0 / 75.0;
        assert!((sheet.tracks[0].start_secs - 0.0).abs() < 1e-12);
        assert!((sheet.tracks[0].end_secs.unwrap() - expected_idx00).abs() < 1e-12);
        assert_eq!((sheet.tracks[0].end_secs.unwrap() * 44_100.0).round() as u64, (10 * 75 + 37) * 588);

        // Track 2 starts strictly at INDEX 01 (12 + 74/75 s) while recording INDEX 00.
        assert!((sheet.tracks[1].index00_secs.unwrap() - expected_idx00).abs() < 1e-12);
        assert!((sheet.tracks[1].start_secs - expected_idx01).abs() < 1e-12);
        assert!((sheet.tracks[1].end_secs.unwrap() - 25.0).abs() < 1e-12);
    }

    #[test]
    fn test_cue_extension_fallback_across_all_lossless_formats_and_single_image() {
        for actual_ext in ["flac", "ape", "wv", "wav", "aiff", "dsf", "dff"] {
            let tmp = TempDir::new().unwrap();
            let actual_audio = tmp.path().join(format!("CDImage.{actual_ext}"));
            fs::write(&actual_audio, b"lossless-image").unwrap();
            let cue_path = tmp.path().join("Album.cue");

            let resolved = resolve_cue_audio_file(tmp.path(), &cue_path, "CDImage.wav");
            assert_eq!(
                resolved, actual_audio,
                "failed extension fallback from CDImage.wav to CDImage.{actual_ext}"
            );
        }

        // Escaped quote inside FILE directive + unambiguous single-image fallback
        let tmp = TempDir::new().unwrap();
        let actual_single = tmp.path().join("ActualRipImage.wv");
        fs::write(&actual_single, b"wv-image").unwrap();
        let cue_path = tmp.path().join("DifferentName.cue");
        let parsed_file =
            parse_file_directive(r#""Nonexistent \"Quoted\" Name.ape" WAVE"#).unwrap();
        assert_eq!(parsed_file, "Nonexistent \"Quoted\" Name.ape");
        let resolved_single = resolve_cue_audio_file(tmp.path(), &cue_path, &parsed_file);
        assert_eq!(resolved_single, actual_single);
    }

    #[test]
    fn test_cue_classical_label_catalog_year_and_track_composer_parsing() {
        let tmp = TempDir::new().unwrap();
        let flac_path = tmp.path().join("Mahler5.flac");
        fs::write(&flac_path, b"dummy").unwrap();
        let cue_path = tmp.path().join("Mahler5.cue");

        let cue_content = r#"CATALOG 0028947755692
REM GENRE Classical
REM COMPOSER "Gustav Mahler"
REM LABEL "Deutsche Grammophon"
REM CATALOGNUMBER "DG 477 5569"
REM DATE 1973-02-10
PERFORMER "Herbert von Karajan / Berliner Philharmoniker"
TITLE "Symphony No. 5"
FILE "Mahler5.flac" WAVE
  TRACK 01 AUDIO
    TITLE "I. Trauermarsch"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Adagietto (Special Encore)"
    REM COMPOSER "Gustav Mahler (arr. Karajan)"
    INDEX 01 12:30:00
  TRACK 03 AUDIO
    TITLE "Bonus: Vocalise"
    SONGWRITER "Sergei Rachmaninoff"
    INDEX 01 22:00:00
"#;

        let sheet = parse_cue_str(cue_content, &cue_path, tmp.path()).unwrap();
        assert_eq!(sheet.composer.as_deref(), Some("Gustav Mahler"));
        assert_eq!(sheet.label.as_deref(), Some("Deutsche Grammophon"));
        assert_eq!(sheet.catalog_no.as_deref(), Some("DG 477 5569"));
        assert_eq!(sheet.release_year, Some(1973));
        assert_eq!(sheet.tracks.len(), 3);
        assert_eq!(sheet.tracks[0].composer.as_deref(), Some("Gustav Mahler"));
        assert_eq!(
            sheet.tracks[1].composer.as_deref(),
            Some("Gustav Mahler (arr. Karajan)")
        );
        assert_eq!(
            sheet.tracks[2].composer.as_deref(),
            Some("Sergei Rachmaninoff")
        );

        // Fallback to top-level CATALOG + REM PUBLISHER + REM YEAR when REM CATALOGNUMBER is absent
        let cue_fallback = r#"CATALOG "ECM 1064/65"
REM PUBLISHER "ECM Records"
REM YEAR 1975
PERFORMER "Keith Jarrett"
TITLE "The Koln Concert"
FILE "Mahler5.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Part I"
    INDEX 01 00:00:00
"#;
        let sheet2 = parse_cue_str(cue_fallback, &cue_path, tmp.path()).unwrap();
        assert_eq!(sheet2.label.as_deref(), Some("ECM Records"));
        assert_eq!(sheet2.catalog_no.as_deref(), Some("ECM 1064/65"));
        assert_eq!(sheet2.release_year, Some(1975));

        // Year bounds validation
        assert_eq!(parse_valid_release_year("1900"), Some(1900));
        assert_eq!(parse_valid_release_year("1959-08-17"), Some(1959));
        assert_eq!(parse_valid_release_year("2100"), Some(2100));
        assert_eq!(parse_valid_release_year("1899"), None);
        assert_eq!(parse_valid_release_year("2101"), None);
        assert_eq!(parse_valid_release_year("19850"), None);
    }
}
