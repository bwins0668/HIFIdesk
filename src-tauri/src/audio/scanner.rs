use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::Utc;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::{MimeType, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag, TagType};
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::{debug, warn};
use walkdir::WalkDir;

use crate::audio::cue::{
    decode_cue_bytes, finalize_track_timings, parse_cue_str, parse_valid_release_year, CueSheet,
};
use crate::audio::mpv::{dsd_tier_label, AudioService};
use crate::audio::parallel_scan::{parallel_probe_uncached_files, LibraryPruneResult};
use crate::dap::tags::{extract_audio_cover, write_audio_tags, AudioTagPatch};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AppSettings, LibraryDeleteResult, LibraryFolderBrowseResult, LibraryFolderNode,
    LibraryScanProgressEvent, LibraryScanSummary, LocalAlbum, LocalTrack, Playlist,
    UpdateLocalAlbumMetaRequest,
};
use crate::site::parser::decode_html_entities;

/// Supported local audio file extensions (lowercase, without leading dot).
pub const SUPPORTED_AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wav", "aiff", "aif", "dsf", "dff", "ape", "m4a", "alac", "mp3", "ogg", "opus", "wv",
];

const COVER_STEM_PRIORITY: &[&str] = &[
    "cover", "folder", "front", "album", "artwork", "booklet", "cd", "disc",
];
const COVER_SUBDIR_NAMES: &[&str] = &[
    "artwork", "scans", "scan", "booklet", "covers", "cover", "images", "img", "art",
];
const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const MIN_FALLBACK_IMAGE_BYTES: u64 = 5 * 1024;
pub const APPLEDOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];
const SCAN_DIR_RULE_EPOCH: i64 = 1;

#[derive(Debug, Clone)]
pub struct AudioFileMeta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub composer: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub release_year: Option<u32>,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub embedded_cover: Option<(Vec<u8>, &'static str)>,
}

#[inline]
fn sanitize_finite_nonneg_secs(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

#[inline]
fn sanitize_optional_finite_nonneg_secs(v: Option<f64>) -> Option<f64> {
    v.and_then(|x| {
        if x.is_finite() && x >= 0.0 {
            Some(if x == 0.0 { 0.0 } else { x })
        } else {
            None
        }
    })
}

#[inline]
fn sum_finite_track_durations(tracks: &[LocalTrack]) -> f64 {
    sanitize_finite_nonneg_secs(
        tracks
            .iter()
            .map(|t| sanitize_finite_nonneg_secs(t.duration_secs))
            .sum(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedProbeMeta {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    track_no: Option<u32>,
    disc_no: Option<u32>,
    #[serde(default)]
    composer: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    catalog_no: Option<String>,
    #[serde(default)]
    release_year: Option<u32>,
    format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    duration_secs: f64,
    bitrate_kbps: u32,
    #[serde(default)]
    has_embedded_cover: Option<bool>,
    #[serde(default)]
    classical_probed: bool,
}

impl CachedProbeMeta {
    fn from_audio_meta(meta: &AudioFileMeta, has_embedded_cover: Option<bool>) -> Self {
        Self {
            title: meta.title.clone(),
            artist: meta.artist.clone(),
            album: meta.album.clone(),
            track_no: meta.track_no,
            disc_no: meta.disc_no,
            composer: meta.composer.clone(),
            label: meta.label.clone(),
            catalog_no: meta.catalog_no.clone(),
            release_year: meta.release_year,
            format: meta.format.clone(),
            sample_rate: meta.sample_rate,
            bit_depth: meta.bit_depth,
            channels: meta.channels,
            duration_secs: sanitize_finite_nonneg_secs(meta.duration_secs),
            bitrate_kbps: meta.bitrate_kbps,
            has_embedded_cover,
            classical_probed: true,
        }
    }

    fn into_audio_meta(self) -> AudioFileMeta {
        AudioFileMeta {
            title: self.title,
            artist: self.artist,
            album: self.album,
            track_no: self.track_no,
            disc_no: self.disc_no,
            composer: self.composer,
            label: self.label,
            catalog_no: self.catalog_no,
            release_year: self.release_year,
            format: self.format,
            sample_rate: self.sample_rate,
            bit_depth: self.bit_depth,
            channels: self.channels,
            duration_secs: sanitize_finite_nonneg_secs(self.duration_secs),
            bitrate_kbps: self.bitrate_kbps,
            embedded_cover: None,
        }
    }
}

pub fn is_junk_directory_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__macosx" | ".spotlight-v100" | ".trashes" | ".fseventsd" | ".temporaryitems"
    )
}

pub fn is_junk_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.starts_with("._") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".ds_store" | "thumbs.db" | "desktop.ini" | "__macosx" | ".spotlight-v100" | ".trashes"
    )
}

pub fn has_appledouble_magic(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == APPLEDOUBLE_MAGIC
}

fn is_appledouble_sidecar_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.trim().starts_with("._"))
}

/// Fast size/prefix gate determining whether a discovered file could plausibly carry a
/// macOS AppleDouble (`00 05 16 07`) header and therefore warrants `has_appledouble_magic`.
///
/// Normal `.cue` sheets (`> 128 B`) and normal audio files (`> 4 KiB`) avoid `File::open`
/// entirely during Phase 1 discovery; renamed `> 128 B` AppleDouble `.cue` files are filtered
/// in-memory after `fs::read` in Phase 2 with zero extra syscalls.
pub(crate) fn may_have_appledouble_header(path: &Path, file_len: u64, is_cue: bool) -> bool {
    if is_appledouble_sidecar_path(path) {
        return true;
    }
    if file_len < 4 {
        return false;
    }
    if is_cue {
        file_len <= 128
    } else {
        file_len <= 4096
    }
}

fn parse_cue_file_skip_appledouble<F>(
    cue_path: &Path,
    mut resolve_duration: F,
) -> AppResult<Option<CueSheet>>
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
    if raw_bytes.len() >= 4 && raw_bytes[..4] == APPLEDOUBLE_MAGIC {
        debug!(
            "Skipping AppleDouble junk CUE file '{}'",
            cue_path.display()
        );
        return Ok(None);
    }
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
    Ok(Some(sheet))
}

pub fn is_ignorable_junk_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return true;
        }
    }
    has_appledouble_magic(path)
}

/// Binary header info extracted directly from `.dsf` (Sony DSF) or `.dff` (Philips DSDIFF).
#[derive(Debug, Clone, PartialEq)]
pub struct DsdHeaderInfo {
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub title: Option<String>,
    pub artist: Option<String>,
}

/// Parse a Sony `.dsf` binary header to extract DSD64/128/256/512 sample rate, channels, 1-bit depth, and duration.
pub fn parse_dsf_header(path: &Path) -> Option<DsdHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let mut header = [0u8; 80];
    f.read_exact(&mut header).ok()?;

    if &header[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes(header[4..12].try_into().ok()?);
    if dsd_chunk_size < 28 {
        return None;
    }

    let fmt_offset = dsd_chunk_size;
    let mut fmt = [0u8; 52];
    if fmt_offset == 28 {
        fmt.copy_from_slice(&header[28..80]);
    } else {
        f.seek(SeekFrom::Start(fmt_offset)).ok()?;
        f.read_exact(&mut fmt).ok()?;
    }

    if &fmt[0..4] != b"fmt " {
        return None;
    }
    let channels = u32::from_le_bytes(fmt[24..28].try_into().ok()?).max(1);
    let sample_rate = u32::from_le_bytes(fmt[28..32].try_into().ok()?);
    let bits_per_sample = u32::from_le_bytes(fmt[32..36].try_into().ok()?).max(1);
    let sample_count = u64::from_le_bytes(fmt[36..44].try_into().ok()?);

    if sample_rate == 0 {
        return None;
    }

    let duration_secs = sanitize_finite_nonneg_secs((sample_count as f64) / (sample_rate as f64));
    let bitrate_kbps = ((sample_rate as u64)
        .saturating_mul(bits_per_sample as u64)
        .saturating_mul(channels as u64)
        / 1000) as u32;

    Some(DsdHeaderInfo {
        format: dsd_tier_label(sample_rate).to_string(),
        sample_rate,
        bit_depth: bits_per_sample.min(u16::MAX as u32) as u16,
        channels: channels.min(u16::MAX as u32) as u16,
        duration_secs,
        bitrate_kbps,
        title: None,
        artist: None,
    })
}

/// Parse a Philips DSDIFF (`.dff`) binary container header for sample rate, channels, duration, and DIIN tags.
pub fn parse_dff_header(path: &Path) -> Option<DsdHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut top = [0u8; 16];
    f.read_exact(&mut top).ok()?;

    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return None;
    }

    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 2;
    let mut dsd_data_bytes: u64 = 0;
    let mut is_dst = false;
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;

    let mut pos: u64 = 16;
    while pos + 12 <= file_len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ck = [0u8; 12];
        if f.read_exact(&mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let size = u64::from_be_bytes(ck[4..12].try_into().ok()?);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(file_len);

        match id {
            b"PROP" => {
                if size >= 4 {
                    let mut ptype = [0u8; 4];
                    if f.read_exact(&mut ptype).is_ok() && &ptype == b"SND " {
                        let mut sub_pos = data_start + 4;
                        while sub_pos + 12 <= data_end {
                            f.seek(SeekFrom::Start(sub_pos)).ok()?;
                            let mut sub_ck = [0u8; 12];
                            if f.read_exact(&mut sub_ck).is_err() {
                                break;
                            }
                            let sub_id = &sub_ck[0..4];
                            let sub_sz = u64::from_be_bytes(sub_ck[4..12].try_into().ok()?);
                            let sub_data = sub_pos + 12;
                            match sub_id {
                                b"FS  " if sub_sz >= 4 => {
                                    let mut b = [0u8; 4];
                                    if f.read_exact(&mut b).is_ok() {
                                        sample_rate = u32::from_be_bytes(b);
                                    }
                                }
                                b"CHNL" if sub_sz >= 2 => {
                                    let mut b = [0u8; 2];
                                    if f.read_exact(&mut b).is_ok() {
                                        let ch = u16::from_be_bytes(b);
                                        if ch > 0 {
                                            channels = ch;
                                        }
                                    }
                                }
                                b"CMPR" if sub_sz >= 4 => {
                                    let mut b = [0u8; 4];
                                    if f.read_exact(&mut b).is_ok() && &b == b"DST " {
                                        is_dst = true;
                                    }
                                }
                                _ => {}
                            }
                            let padded = sub_sz + (sub_sz & 1);
                            sub_pos = sub_data.saturating_add(padded);
                        }
                    }
                }
            }
            b"DSD " => {
                dsd_data_bytes = size;
            }
            b"DIIN" => {
                let mut sub_pos = data_start;
                while sub_pos + 12 <= data_end {
                    f.seek(SeekFrom::Start(sub_pos)).ok()?;
                    let mut sub_ck = [0u8; 12];
                    if f.read_exact(&mut sub_ck).is_err() {
                        break;
                    }
                    let sub_id = &sub_ck[0..4];
                    let sub_sz = u64::from_be_bytes(sub_ck[4..12].try_into().ok()?);
                    let sub_data = sub_pos + 12;
                    if (sub_id == b"DIAR" || sub_id == b"DITI") && sub_sz >= 4 && sub_sz <= 1024 {
                        let mut len_buf = [0u8; 4];
                        if f.read_exact(&mut len_buf).is_ok() {
                            let str_len = (u32::from_be_bytes(len_buf) as u64).min(sub_sz - 4);
                            let mut text_buf = vec![0u8; str_len as usize];
                            if f.read_exact(&mut text_buf).is_ok() {
                                let text = String::from_utf8_lossy(&text_buf).trim().to_string();
                                if !text.is_empty() {
                                    if sub_id == b"DIAR" {
                                        artist = Some(text);
                                    } else {
                                        title = Some(text);
                                    }
                                }
                            }
                        }
                    }
                    let padded = sub_sz + (sub_sz & 1);
                    sub_pos = sub_data.saturating_add(padded);
                }
            }
            _ => {}
        }

        let padded = size + (size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    if sample_rate == 0 {
        return None;
    }

    let duration_secs = sanitize_finite_nonneg_secs(if !is_dst && dsd_data_bytes > 0 && channels > 0 {
        (dsd_data_bytes as f64 * 8.0) / (channels as f64 * sample_rate as f64)
    } else {
        0.0
    });

    let bitrate_kbps = ((sample_rate as u64).saturating_mul(channels as u64) / 1000) as u32;

    Some(DsdHeaderInfo {
        format: dsd_tier_label(sample_rate).to_string(),
        sample_rate,
        bit_depth: 1,
        channels,
        duration_secs,
        bitrate_kbps,
        title,
        artist,
    })
}

/// Binary header info extracted directly from `.aiff` / `.aif` (`FORM` `AIFF` / `AIFC`) containers.
#[derive(Debug, Clone, PartialEq)]
pub struct AiffHeaderInfo {
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub num_sample_frames: u32,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
}

/// Decode a big-endian 80-bit IEEE 754 extended-precision floating-point value
/// (Apple SANE `extended`, used for sample rates in AIFF/AIFC `COMM` chunks).
pub fn decode_ieee_extended_80(bytes: [u8; 10]) -> f64 {
    let sign = (bytes[0] & 0x80) != 0;
    let exponent = (((bytes[0] & 0x7F) as u16) << 8) | (bytes[1] as u16);
    let mantissa = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);

    if exponent == 0x7FFF {
        return if (mantissa & 0x7FFF_FFFF_FFFF_FFFF) == 0 {
            if sign {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        } else {
            f64::NAN
        };
    }

    if exponent == 0 || mantissa == 0 {
        return 0.0;
    }

    let unbiased_exp = (exponent as i32) - 16_383;
    let significand = (mantissa as f64) * 2.0_f64.powi(-63);
    let value = significand * 2.0_f64.powi(unbiased_exp);
    if sign {
        -value
    } else {
        value
    }
}

/// Parse a big-endian `.aiff` / `.aif` (`FORM` `AIFF` / `AIFC`) binary header
/// (`COMM` + `SSND` chunks, including odd-length chunks with 1-byte IFF word-alignment pad)
/// for channels, sample frames, bit depth, 80-bit extended sample rate, exact duration,
/// and lossless PCM bitrate.
pub fn parse_aiff_header(path: &Path) -> Option<AiffHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 12 {
        return None;
    }

    let mut top = [0u8; 12];
    f.read_exact(&mut top).ok()?;
    if &top[0..4] != b"FORM" || (&top[8..12] != b"AIFF" && &top[8..12] != b"AIFC") {
        return None;
    }

    let mut pos: u64 = 12;
    let mut comm_parsed: Option<(u16, u32, u16, f64)> = None;
    let mut ssnd_audio_bytes: Option<u64> = None;

    for _ in 0..128 {
        if pos.saturating_add(8) > file_len {
            break;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ck = [0u8; 8];
        if f.read_exact(&mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let size = u32::from_be_bytes([ck[4], ck[5], ck[6], ck[7]]) as u64;
        let data_start = pos + 8;

        if id == b"COMM" && size >= 18 && data_start.saturating_add(18) <= file_len {
            let mut comm = [0u8; 18];
            if f.read_exact(&mut comm).is_ok() {
                let channels = u16::from_be_bytes([comm[0], comm[1]]).max(1);
                let num_sample_frames =
                    u32::from_be_bytes([comm[2], comm[3], comm[4], comm[5]]);
                let mut bit_depth = u16::from_be_bytes([comm[6], comm[7]]);

                if size >= 22 && data_start.saturating_add(22) <= file_len {
                    let mut comp = [0u8; 4];
                    if f.read_exact(&mut comp).is_ok() {
                        let mapped = match &comp {
                            b"in16" | b"IN16" => 16,
                            b"in24" | b"IN24" => 24,
                            b"in32" | b"IN32" | b"fl32" | b"FL32" => 32,
                            b"fl64" | b"FL64" => 64,
                            _ => 0,
                        };
                        if bit_depth == 0 || matches!(&comp, b"fl32" | b"FL32" | b"fl64" | b"FL64")
                        {
                            if mapped > 0 {
                                bit_depth = mapped;
                            }
                        }
                    }
                }

                let sr_bytes = [
                    comm[8], comm[9], comm[10], comm[11], comm[12], comm[13], comm[14], comm[15],
                    comm[16], comm[17],
                ];
                let sample_rate_f64 = decode_ieee_extended_80(sr_bytes);
                if sample_rate_f64.is_finite()
                    && sample_rate_f64 > 0.0
                    && sample_rate_f64 <= (u32::MAX as f64)
                {
                    comm_parsed = Some((channels, num_sample_frames, bit_depth, sample_rate_f64));
                }
            }
        } else if id == b"SSND" && size >= 8 && data_start.saturating_add(8) <= file_len {
            let mut ssnd_hdr = [0u8; 8];
            if f.read_exact(&mut ssnd_hdr).is_ok() {
                let ssnd_off =
                    u32::from_be_bytes([ssnd_hdr[0], ssnd_hdr[1], ssnd_hdr[2], ssnd_hdr[3]]) as u64;
                let payload_bytes = size.saturating_sub(8u64.saturating_add(ssnd_off));
                ssnd_audio_bytes = Some(payload_bytes);
            }
        }

        if comm_parsed.is_some() && ssnd_audio_bytes.is_some() {
            break;
        }

        let padded = size.saturating_add(size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    let (channels, mut num_sample_frames, bit_depth, sample_rate_f64) = comm_parsed?;
    let sample_rate = sample_rate_f64.round() as u32;
    if sample_rate == 0 {
        return None;
    }
    if num_sample_frames == 0 {
        if let Some(audio_bytes) = ssnd_audio_bytes {
            let frame_bytes = (channels as u64).saturating_mul(((bit_depth / 8).max(1)) as u64);
            if frame_bytes > 0 {
                num_sample_frames = (audio_bytes / frame_bytes).min(u32::MAX as u64) as u32;
            }
        }
    }

    let duration_secs = sanitize_finite_nonneg_secs((num_sample_frames as f64) / sample_rate_f64);
    let bitrate_kbps = ((sample_rate as u64)
        .saturating_mul(bit_depth as u64)
        .saturating_mul(channels as u64)
        / 1000)
        .min(u32::MAX as u64) as u32;

    Some(AiffHeaderInfo {
        format: "AIFF".to_string(),
        sample_rate,
        bit_depth,
        channels,
        num_sample_frames,
        duration_secs,
        bitrate_kbps,
    })
}

/// Parsed WAV / EBU Tech 3306 RF64 (`>4GB` `ds64` chunk) header metadata.
#[derive(Debug, Clone)]
pub struct WavHeaderInfo {
    pub format: String,
    pub is_rf64: bool,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub total_frames: u64,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
}

/// Parse a little-endian RIFF `WAVE` or EBU Tech 3306 `RF64` (`>4GB` `ds64` chunk) binary header,
/// cleanly handling odd-length intermediate chunks (`JUNK`, `bext`, `LIST`, `iXML`, `fmt `) with
/// 1-byte RIFF word-alignment padding and `WAVE_FORMAT_EXTENSIBLE` (`0xFFFE`).
pub fn parse_wav_header(path: &Path) -> Option<WavHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 44 {
        return None;
    }

    let mut top = [0u8; 12];
    f.read_exact(&mut top).ok()?;
    let is_riff = &top[0..4] == b"RIFF";
    let is_rf64 = &top[0..4] == b"RF64";
    if (!is_riff && !is_rf64) || &top[8..12] != b"WAVE" {
        return None;
    }

    let mut pos: u64 = 12;
    let mut rf64_data_size: Option<u64> = None;
    let mut rf64_sample_count: Option<u64> = None;
    let mut fmt_info: Option<(u16, u32, u16, u16)> = None;
    let mut data_size_opt: Option<u64> = None;

    for _ in 0..128 {
        if pos.saturating_add(8) > file_len {
            break;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ck = [0u8; 8];
        if f.read_exact(&mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let raw_size = u32::from_le_bytes([ck[4], ck[5], ck[6], ck[7]]);
        let data_start = pos + 8;

        if is_rf64 && id == b"ds64" && raw_size >= 24 && data_start.saturating_add(24) <= file_len {
            let mut ds64 = [0u8; 24];
            if f.read_exact(&mut ds64).is_ok() {
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
                let sc = u64::from_le_bytes([
                    ds64[16], ds64[17], ds64[18], ds64[19], ds64[20], ds64[21], ds64[22], ds64[23],
                ]);
                if sc > 0 {
                    rf64_sample_count = Some(sc);
                }
            }
        } else if id == b"fmt " && raw_size >= 16 && data_start.saturating_add(16) <= file_len {
            let to_read = (raw_size as usize).min(40).min((file_len - data_start) as usize);
            let mut fmt_buf = [0u8; 40];
            if f.read_exact(&mut fmt_buf[..to_read]).is_ok() {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let mut bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);

                if format_tag == 0xFFFE && to_read >= 26 {
                    let valid_bits = u16::from_le_bytes([fmt_buf[18], fmt_buf[19]]);
                    if valid_bits > 0 && valid_bits <= bits_per_sample {
                        bits_per_sample = valid_bits;
                    }
                }

                let supported_tag = matches!(format_tag, 1 | 3 | 0xFFFE);
                if supported_tag && channels > 0 && sample_rate > 0 && bits_per_sample > 0 {
                    fmt_info = Some((channels, sample_rate, block_align, bits_per_sample));
                }
            }
        } else if id == b"data" {
            let effective_data_bytes = if is_rf64 && raw_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_len.saturating_sub(data_start))
            } else {
                (raw_size as u64).min(file_len.saturating_sub(data_start))
            };
            data_size_opt = Some(effective_data_bytes);
        }

        if fmt_info.is_some() && data_size_opt.is_some() {
            break;
        }

        let body_size = if is_rf64 && id == b"data" && raw_size == u32::MAX {
            rf64_data_size.unwrap_or_else(|| file_len.saturating_sub(data_start))
        } else {
            raw_size as u64
        };
        let padded = body_size.saturating_add(body_size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos || next_pos >= file_len {
            break;
        }
        pos = next_pos;
    }

    let (channels, sample_rate, raw_block_align, bits_per_sample) = fmt_info?;
    let data_bytes = data_size_opt?;
    let bytes_per_sample = ((bits_per_sample.div_ceil(8)).max(1)) as u64;
    let frame_bytes = if raw_block_align > 0 {
        raw_block_align as u64
    } else {
        (channels as u64).saturating_mul(bytes_per_sample)
    }
    .max(1);

    let frames_from_data = data_bytes / frame_bytes;
    let total_frames = match rf64_sample_count {
        Some(sc) if is_rf64 && frames_from_data == 0 => sc,
        Some(sc) if is_rf64 && sc <= frames_from_data => sc,
        _ => frames_from_data,
    };
    let duration_secs = sanitize_finite_nonneg_secs((total_frames as f64) / (sample_rate as f64));
    let bitrate_kbps = ((sample_rate as u64)
        .saturating_mul(frame_bytes * 8)
        / 1000)
        .min(u32::MAX as u64) as u32;

    Some(WavHeaderInfo {
        format: "WAV".to_string(),
        is_rf64,
        sample_rate,
        bit_depth: bits_per_sample,
        channels,
        total_frames,
        duration_secs,
        bitrate_kbps,
    })
}

fn clean_classical_tag_value(raw: &str) -> Option<String> {
    let cleaned = decode_html_entities(&crate::dap::tags::sanitize_tag_text(raw));
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_custom_tag_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    let stripped = upper
        .strip_prefix("TXXX:")
        .or_else(|| upper.strip_prefix("----:COM.APPLE.ITUNES:"))
        .unwrap_or(upper.as_str());
    stripped.trim().to_string()
}

fn extract_classical_from_lofty_tag(tag: &Tag, meta: &mut AudioFileMeta) {
    if meta.composer.is_none() {
        let mut composers: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for raw in tag.get_strings(&ItemKey::Composer) {
            if let Some(val) = clean_classical_tag_value(raw) {
                let key = val.to_lowercase();
                if seen.insert(key) {
                    composers.push(val);
                }
            }
        }
        if !composers.is_empty() {
            meta.composer = Some(composers.join("; "));
        }
    }

    if meta.label.is_none() {
        meta.label = tag
            .get_string(&ItemKey::Label)
            .and_then(clean_classical_tag_value)
            .or_else(|| {
                tag.get_string(&ItemKey::Publisher)
                    .and_then(clean_classical_tag_value)
            });
    }

    if meta.catalog_no.is_none() {
        meta.catalog_no = tag
            .get_string(&ItemKey::CatalogNumber)
            .and_then(clean_classical_tag_value);
    }

    if meta.release_year.is_none() {
        meta.release_year = tag
            .year()
            .filter(|&y| (1900..=2100).contains(&y))
            .or_else(|| {
                [
                    ItemKey::RecordingDate,
                    ItemKey::Year,
                    ItemKey::OriginalReleaseDate,
                    ItemKey::ReleaseDate,
                ]
                .iter()
                .find_map(|k| tag.get_string(k).and_then(parse_valid_release_year))
            });
    }

    if meta.composer.is_some()
        && meta.label.is_some()
        && meta.catalog_no.is_some()
        && meta.release_year.is_some()
    {
        return;
    }

    for item in tag.items() {
        let ItemKey::Unknown(raw_key) = item.key() else {
            continue;
        };
        let Some(raw_val) = item.value().text() else {
            continue;
        };

        let norm_key = {
            let k = normalize_custom_tag_key(raw_key);
            if k == "TXXX" && !item.description().trim().is_empty() {
                normalize_custom_tag_key(item.description())
            } else {
                k
            }
        };

        match norm_key.as_str() {
            "COMPOSER" | "TCOM" => {
                if meta.composer.is_none() {
                    meta.composer = clean_classical_tag_value(raw_val);
                }
            }
            "ORGANIZATION" | "LABEL" | "PUBLISHER" | "TPUB" | "RECORDLABEL" | "RECORD LABEL" => {
                if meta.label.is_none() {
                    meta.label = clean_classical_tag_value(raw_val);
                }
            }
            "CATALOGNUMBER" | "CATALOG" | "CATALOGID" | "LABELNO" | "CATALOG NO"
            | "CATALOG_NO" | "CATALOGNO" | "CATNO" => {
                if meta.catalog_no.is_none() {
                    meta.catalog_no = clean_classical_tag_value(raw_val);
                }
            }
            "DATE" | "YEAR" | "TYER" | "TDRC" | "ORIGINALYEAR" | "ORIGINALDATE"
            | "RELEASEDATE" => {
                if meta.release_year.is_none() {
                    meta.release_year = parse_valid_release_year(raw_val);
                }
            }
            _ => {}
        }
    }
}

/// Extract classical/label/catalog/year metadata from a Sony `.dsf` trailing ID3v2 chunk
/// (`TCOM`, `TPUB`, `TXXX:CATALOGNUMBER`, `TYER`/`TDRC`).
fn extract_dsf_trailing_id3_classical(path: &Path, meta: &mut AudioFileMeta) {
    const MAX_DSF_ID3_TRAILER_BYTES: u64 = 32 * 1024 * 1024;
    let Ok(mut f) = File::open(path) else {
        return;
    };
    let Ok(file_meta) = f.metadata() else {
        return;
    };
    let file_len = file_meta.len();
    if file_len < 28 {
        return;
    }

    let mut header = [0u8; 28];
    if f.read_exact(&mut header).is_err() || &header[0..4] != b"DSD " {
        return;
    }

    let Ok(ptr_bytes) = header[20..28].try_into() else {
        return;
    };
    let metadata_pointer = u64::from_le_bytes(ptr_bytes);
    if metadata_pointer < 28 || metadata_pointer >= file_len {
        return;
    }

    let trailer_len = file_len - metadata_pointer;
    if !(10..=MAX_DSF_ID3_TRAILER_BYTES).contains(&trailer_len) {
        return;
    }

    if f.seek(SeekFrom::Start(metadata_pointer)).is_err() {
        return;
    }
    let mut buf = vec![0u8; trailer_len as usize];
    if f.read_exact(&mut buf).is_err() || !buf.starts_with(b"ID3") {
        return;
    }

    let mut parse_buf = Vec::with_capacity(buf.len() + 128);
    parse_buf.extend_from_slice(&buf);
    parse_buf.resize(buf.len() + 128, 0u8);

    if let Ok(tagged) = Probe::with_file_type(Cursor::new(&parse_buf), FileType::Mpeg)
        .options(ParseOptions::new().read_properties(false).read_cover_art(false))
        .read()
    {
        if let Some(tag) = tagged
            .tag(TagType::Id3v2)
            .or_else(|| tagged.primary_tag())
            .or_else(|| tagged.first_tag())
        {
            extract_classical_from_lofty_tag(tag, meta);
        }
    }
}

/// Probe an audio file using `lofty`, with custom binary header fallback for `.dsf` / `.dff` / `.aiff` / `.aif`.
pub fn probe_audio_file(path: &Path, extract_cover: bool) -> AudioFileMeta {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let mut meta = AudioFileMeta {
        title: None,
        artist: None,
        album: None,
        track_no: None,
        disc_no: None,
        composer: None,
        label: None,
        catalog_no: None,
        release_year: None,
        format: ext.to_ascii_uppercase(),
        sample_rate: 0,
        bit_depth: 0,
        channels: 2,
        duration_secs: 0.0,
        bitrate_kbps: 0,
        embedded_cover: None,
    };

    if ext == "dsf" {
        if let Some(dsd) = parse_dsf_header(path) {
            meta.format = dsd.format;
            meta.sample_rate = dsd.sample_rate;
            meta.bit_depth = dsd.bit_depth;
            meta.channels = dsd.channels;
            meta.duration_secs = sanitize_finite_nonneg_secs(dsd.duration_secs);
            meta.bitrate_kbps = dsd.bitrate_kbps;
        }
        if let Some(id3) = crate::dap::tags::read_dsf_id3_tags(path, extract_cover) {
            meta.title = id3.title;
            meta.artist = id3.artist;
            meta.album = id3.album;
            meta.track_no = id3.track_no;
            meta.disc_no = id3.disc_no;
            meta.embedded_cover = id3.embedded_cover;
        }
        extract_dsf_trailing_id3_classical(path, &mut meta);
    } else if ext == "dff" {
        if let Some(dsd) = parse_dff_header(path) {
            meta.format = dsd.format;
            meta.sample_rate = dsd.sample_rate;
            meta.bit_depth = dsd.bit_depth;
            meta.channels = dsd.channels;
            meta.duration_secs = sanitize_finite_nonneg_secs(dsd.duration_secs);
            meta.bitrate_kbps = dsd.bitrate_kbps;
            meta.title = dsd.title;
            meta.artist = dsd.artist;
        }
    }

    let mut lofty_set_channels = false;
    if let Ok(probe) = Probe::open(path) {
        if let Ok(tagged) = probe.read() {
            let props = tagged.properties();
            let dur = sanitize_finite_nonneg_secs(props.duration().as_secs_f64());
            if meta.duration_secs <= 0.0 && dur > 0.0 {
                meta.duration_secs = dur;
            }
            if meta.sample_rate == 0 {
                meta.sample_rate = props.sample_rate().unwrap_or(0);
            }
            if meta.bit_depth == 0 {
                meta.bit_depth = props.bit_depth().map(u16::from).unwrap_or(0);
            }
            if let Some(ch) = props.channels() {
                if ch > 0 {
                    meta.channels = u16::from(ch);
                    lofty_set_channels = true;
                }
            }
            if meta.bitrate_kbps == 0 {
                meta.bitrate_kbps = props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0);
            }

            if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
                if meta.title.is_none() {
                    meta.title = tag
                        .title()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if meta.artist.is_none() {
                    meta.artist = tag
                        .artist()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if meta.album.is_none() {
                    meta.album = tag
                        .album()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if meta.track_no.is_none() {
                    meta.track_no = tag.track();
                }
                if meta.disc_no.is_none() {
                    meta.disc_no = tag.disk();
                }
                if extract_cover && meta.embedded_cover.is_none() {
                    if let Some(pic) = tag
                        .get_picture_type(PictureType::CoverFront)
                        .or_else(|| tag.pictures().first())
                    {
                        if !pic.data().is_empty() {
                            let data = pic.data().to_vec();
                            let pic_ext = if data.len() >= 12
                                && &data[0..4] == b"RIFF"
                                && &data[8..12] == b"WEBP"
                            {
                                "webp"
                            } else if data.len() >= 4 && data[0..4] == [0x89, 0x50, 0x4E, 0x47] {
                                "png"
                            } else if data.len() >= 3 && data[0..3] == [0xFF, 0xD8, 0xFF] {
                                "jpg"
                            } else {
                                match pic.mime_type() {
                                    Some(MimeType::Png) => "png",
                                    Some(MimeType::Unknown(s))
                                        if s.to_ascii_lowercase().contains("webp") =>
                                    {
                                        "webp"
                                    }
                                    _ => "jpg",
                                }
                            };
                            meta.embedded_cover = Some((data, pic_ext));
                        }
                    }
                }
                extract_classical_from_lofty_tag(tag, &mut meta);
            }

            if meta.composer.is_none()
                || meta.label.is_none()
                || meta.catalog_no.is_none()
                || meta.release_year.is_none()
            {
                for extra_tag in tagged.tags() {
                    extract_classical_from_lofty_tag(extra_tag, &mut meta);
                    if meta.composer.is_some()
                        && meta.label.is_some()
                        && meta.catalog_no.is_some()
                        && meta.release_year.is_some()
                    {
                        break;
                    }
                }
            }
        }
    }

    if (ext == "wav" || ext == "wave")
        && (meta.sample_rate == 0
            || meta.bit_depth == 0
            || meta.duration_secs <= 0.0
            || meta.bitrate_kbps == 0
            || !lofty_set_channels)
    {
        if let Some(wav) = parse_wav_header(path) {
            if wav.is_rf64 || meta.sample_rate == 0 {
                meta.sample_rate = wav.sample_rate;
            }
            if wav.is_rf64 || meta.bit_depth == 0 {
                meta.bit_depth = wav.bit_depth;
            }
            if (wav.is_rf64 || !lofty_set_channels) && wav.channels > 0 {
                meta.channels = wav.channels;
            }
            let wav_dur = sanitize_finite_nonneg_secs(wav.duration_secs);
            if wav.is_rf64 || (meta.duration_secs <= 0.0 && wav_dur > 0.0) {
                meta.duration_secs = wav_dur;
            }
            if wav.is_rf64 || meta.bitrate_kbps == 0 {
                meta.bitrate_kbps = wav.bitrate_kbps;
            }
            meta.format = "WAV".to_string();
        }
    }

    if (ext == "aiff" || ext == "aif")
        && (meta.sample_rate == 0
            || meta.bit_depth == 0
            || meta.duration_secs <= 0.0
            || meta.bitrate_kbps == 0
            || !lofty_set_channels)
    {
        if let Some(aiff) = parse_aiff_header(path) {
            if meta.sample_rate == 0 {
                meta.sample_rate = aiff.sample_rate;
            }
            if meta.bit_depth == 0 {
                meta.bit_depth = aiff.bit_depth;
            }
            if !lofty_set_channels && aiff.channels > 0 {
                meta.channels = aiff.channels;
            }
            let aiff_dur = sanitize_finite_nonneg_secs(aiff.duration_secs);
            if meta.duration_secs <= 0.0 && aiff_dur > 0.0 {
                meta.duration_secs = aiff_dur;
            }
            if meta.bitrate_kbps == 0 {
                meta.bitrate_kbps = aiff.bitrate_kbps;
            }
            if meta.format.is_empty() || !meta.format.eq_ignore_ascii_case("aiff") {
                meta.format = aiff.format;
            }
        }
    }

    meta.title = meta
        .title
        .map(|s| decode_html_entities(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.artist = meta
        .artist
        .map(|s| decode_html_entities(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.album = meta
        .album
        .map(|s| decode_html_entities(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.composer = meta
        .composer
        .map(|s| decode_html_entities(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.label = meta
        .label
        .map(|s| decode_html_entities(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.catalog_no = meta
        .catalog_no
        .map(|s| decode_html_entities(&s).trim().to_string())
        .filter(|s| !s.is_empty());

    if ext == "alac" {
        meta.format = "ALAC".to_string();
    } else if ext == "aiff" || ext == "aif" {
        meta.format = "AIFF".to_string();
    } else if meta.format.is_empty() {
        meta.format = "AUDIO".to_string();
    }

    meta.duration_secs = sanitize_finite_nonneg_secs(meta.duration_secs);
    meta
}

pub fn is_supported_audio_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return false;
        }
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    if lower == "iso" {
        return crate::audio::sacd_iso::is_sacd_iso_file(path);
    }
    SUPPORTED_AUDIO_EXTENSIONS.contains(&lower.as_str())
}

pub fn is_cue_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return false;
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("cue"))
        .unwrap_or(false)
}

// ============================================================================
// `LibraryService`: Local Scanner, CUE Deduplication, Cover Art & SQLite CRUD
// ============================================================================

#[derive(Clone)]
pub struct LibraryService {
    db: Database,
    covers_dir: PathBuf,
    app_handle: Arc<RwLock<Option<AppHandle>>>,
    cancel_flag: Arc<AtomicBool>,
    scanning_flag: Arc<AtomicBool>,
    last_scan_loaded_probe_rows: Arc<AtomicUsize>,
    last_scan_skipped_dirs: Arc<AtomicUsize>,
}

struct ScanProgressGuard<'a> {
    service: &'a LibraryService,
    enabled: bool,
    finished: bool,
}

impl<'a> ScanProgressGuard<'a> {
    fn new(service: &'a LibraryService, enabled: bool) -> Self {
        if enabled {
            service.cancel_flag.store(false, Ordering::SeqCst);
            service.scanning_flag.store(true, Ordering::SeqCst);
        }
        Self {
            service,
            enabled,
            finished: false,
        }
    }
}

impl Drop for ScanProgressGuard<'_> {
    fn drop(&mut self) {
        if self.enabled {
            self.service.scanning_flag.store(false, Ordering::SeqCst);
            if !self.finished {
                self.service.emit_scan_progress(&LibraryScanProgressEvent {
                    running: false,
                    stage: "completed".to_string(),
                    progress: 100.0,
                    eta_seconds: Some(0),
                    ..Default::default()
                });
            }
        }
    }
}

impl LibraryService {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            covers_dir: default_covers_dir(),
            app_handle: Arc::new(RwLock::new(None)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            scanning_flag: Arc::new(AtomicBool::new(false)),
            last_scan_loaded_probe_rows: Arc::new(AtomicUsize::new(0)),
            last_scan_skipped_dirs: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn with_covers_dir(db: Database, covers_dir: PathBuf) -> Self {
        Self {
            db,
            covers_dir,
            app_handle: Arc::new(RwLock::new(None)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            scanning_flag: Arc::new(AtomicBool::new(false)),
            last_scan_loaded_probe_rows: Arc::new(AtomicUsize::new(0)),
            last_scan_skipped_dirs: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn cancel_scan(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning_flag.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn last_scan_loaded_probe_rows(&self) -> usize {
        self.last_scan_loaded_probe_rows.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn last_scan_skipped_dirs(&self) -> usize {
        self.last_scan_skipped_dirs.load(Ordering::Relaxed)
    }

    /// Prune local albums whose folders no longer exist on disk and tracks whose
    /// audio files or `.cue` sheets were deleted externally, cleaning up cached cover art as needed.
    pub fn prune_missing_entries(&self) -> AppResult<LibraryPruneResult> {
        let albums = self.db.list_local_albums(None, None, false)?;
        let mut result = LibraryPruneResult::default();
        let mut removed_album_ids: Vec<String> = Vec::new();

        for album in albums {
            if !Path::new(&album.folder_path).is_dir() {
                self.cleanup_album_cover_cache(&album.id, album.cover_path.as_deref());
                self.db.delete_local_album(&album.id)?;
                removed_album_ids.push(album.id);
                result.removed_albums = result.removed_albums.saturating_add(1);
                result.removed_tracks = result.removed_tracks.saturating_add(album.track_count);
                continue;
            }

            let tracks = self.db.get_album_tracks(&album.id)?;
            if tracks.is_empty() {
                self.cleanup_album_cover_cache(&album.id, album.cover_path.as_deref());
                self.db.delete_local_album(&album.id)?;
                removed_album_ids.push(album.id);
                result.removed_albums = result.removed_albums.saturating_add(1);
                continue;
            }

            for track in tracks {
                let cue_missing = track.cue_path.as_deref().is_some_and(|raw_cp| {
                    let cp = raw_cp.trim();
                    !cp.is_empty() && !cp.starts_with("sacd-iso://") && !Path::new(cp).is_file()
                });
                if !Path::new(&track.file_path).is_file() || cue_missing {
                    if let Some((_, album_removed)) = self.db.delete_local_track(&track.id)? {
                        result.removed_tracks = result.removed_tracks.saturating_add(1);
                        if album_removed {
                            self.cleanup_album_cover_cache(&album.id, album.cover_path.as_deref());
                            removed_album_ids.push(album.id.clone());
                            result.removed_albums = result.removed_albums.saturating_add(1);
                        }
                    }
                }
            }
        }

        if !removed_album_ids.is_empty() {
            let _ = self.db.delete_scan_dir_cache_by_album_ids(&removed_album_ids);
        }

        Ok(result)
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        if let Ok(mut slot) = self.app_handle.write() {
            *slot = Some(handle);
        }
    }

    fn emit_scan_progress(&self, ev: &LibraryScanProgressEvent) {
        if let Ok(guard) = self.app_handle.read() {
            if let Some(app) = guard.as_ref() {
                let _ = app.emit("library:scan-progress", ev);
            }
        }
    }

    /// Scan `default_download_dir` plus all `extra_library_dirs` configured in settings.
    /// Uses SQLite incremental probe caching `(size_bytes, modified_at)` so unchanged tracks
    /// skip `lofty` probing entirely on subsequent scans, and streams real-time progress events.
    pub fn scan_all(&self) -> AppResult<LibraryScanSummary> {
        let settings = self.db.get_settings().unwrap_or_default();
        let mut raw_roots: Vec<PathBuf> = Vec::new();
        if !settings.default_download_dir.trim().is_empty() {
            raw_roots.push(PathBuf::from(settings.default_download_dir.trim()));
        }
        for dir in &settings.extra_library_dirs {
            if !dir.trim().is_empty() {
                raw_roots.push(PathBuf::from(dir.trim()));
            }
        }

        let mut seen = HashSet::new();
        let mut roots = Vec::new();
        for root in raw_roots {
            let norm = normalize_path_key(&root);
            if seen.insert(norm) && root.exists() {
                roots.push(root);
            }
        }

        let scanned_dirs = roots.len() as u32;
        if !roots.is_empty() {
            let (_, cancelled) = self.scan_roots_with_progress(&roots, true, true)?;
            if !cancelled && !self.cancel_flag.load(Ordering::Relaxed) {
                let _ = self.prune_missing_entries();
            }
        }

        let (albums_count, tracks_count) = self.db.count_library()?;
        Ok(LibraryScanSummary {
            albums_count,
            tracks_count,
            scanned_dirs,
        })
    }

    /// Register a new extra local music directory in settings and scan it immediately with live progress.
    pub fn add_library_folder(&self, folder: &str) -> AppResult<LibraryScanSummary> {
        let path = PathBuf::from(folder.trim());
        if !path.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "Directory does not exist: {}",
                folder
            )));
        }
        let mut settings = self.db.get_settings().unwrap_or_default();
        let norm_new = normalize_path_key(&path);
        let already_present = settings
            .extra_library_dirs
            .iter()
            .any(|d| normalize_path_key(Path::new(d)) == norm_new)
            || normalize_path_key(Path::new(&settings.default_download_dir)) == norm_new;

        if !already_present {
            settings
                .extra_library_dirs
                .push(path.to_string_lossy().into_owned());
            self.db.save_settings(&settings)?;
        }

        let (scanned, _) = self.scan_roots_with_progress(&[path], true, true)?;
        let tracks_count: u32 = scanned.iter().map(|a| a.track_count).sum();
        Ok(LibraryScanSummary {
            albums_count: scanned.len() as u32,
            tracks_count,
            scanned_dirs: 1,
        })
    }

    /// Incrementally scan a single album folder (or parent folder containing album subfolders).
    /// Called automatically by `PipelineManager` right after archive extraction!
    pub fn scan_album_folder(&self, folder: &Path) -> AppResult<Vec<LocalAlbum>> {
        if !folder.exists() {
            return Err(AppError::NotFound(format!(
                "Folder does not exist: {}",
                folder.display()
            )));
        }
        let (scanned, _) = self.scan_roots_with_progress(&[folder.to_path_buf()], false, false)?;
        Ok(scanned)
    }

    fn flush_probe_cache_upserts(&self, pending: HashMap<String, (u64, i64, String)>) {
        if pending.is_empty() {
            return;
        }
        let batch: Vec<(String, u64, i64, String)> = pending
            .into_iter()
            .map(|(k, (size_bytes, modified_at, meta_json))| (k, size_bytes, modified_at, meta_json))
            .collect();
        if let Err(err) = self.db.upsert_local_probe_cache_batch(&batch) {
            warn!("Failed persisting local audio probe cache batch: {}", err);
        }
    }

    fn flush_dir_cache_upserts(&self, pending: Vec<(String, String, String, i64)>) {
        if pending.is_empty() {
            return;
        }
        if let Err(err) = self.db.upsert_scan_dir_cache_batch(&pending) {
            warn!(
                "Failed persisting scan directory fingerprint cache batch: {}",
                err
            );
        }
    }

    fn scan_roots_with_progress(
        &self,
        roots: &[PathBuf],
        emit_events: bool,
        allow_dir_short_circuit: bool,
    ) -> AppResult<(Vec<LocalAlbum>, bool)> {
        const PREPROBE_BATCH_TARGET: usize = 40;
        const PREPROBE_LOOKAHEAD_DIRS: usize = 32;
        const PREPROBE_MIN_PARALLEL: usize = 8;
        const PREPROBE_WORKERS: usize = 4;

        let mut progress_guard = ScanProgressGuard::new(self, emit_events);
        self.last_scan_loaded_probe_rows.store(0, Ordering::Relaxed);
        self.last_scan_skipped_dirs.store(0, Ordering::Relaxed);

        let mut pending_cache_upserts: HashMap<String, (u64, i64, String)> = HashMap::new();
        let mut pending_dir_cache_upserts: Vec<(String, String, String, i64)> = Vec::new();
        let mut stale_dir_cache_album_ids: Vec<String> = Vec::new();

        if emit_events {
            let first_label = roots
                .first()
                .and_then(|p| p.file_name().or_else(|| Some(p.as_os_str())))
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.emit_scan_progress(&LibraryScanProgressEvent {
                running: true,
                stage: "discovering".to_string(),
                dirs_done: 0,
                dirs_total: 0,
                files_done: 0,
                files_total: 0,
                albums_indexed: 0,
                tracks_indexed: 0,
                progress: 0.0,
                eta_seconds: None,
                current_dir: first_label,
            });
        }

        // Phase 1: Discover all candidate album folders, CUE sheets, audio files, SACD ISO images,
        // and cover artwork metadata in one pass without redundant `stat()` or random `File::open`.
        let mut dir_entries: BTreeMap<PathBuf, (Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>)> =
            BTreeMap::new();
        let mut file_meta_sigs: HashMap<PathBuf, FileMetaSig> = HashMap::new();
        let mut walked_dirs: HashSet<PathBuf> = HashSet::new();
        let mut dir_cover_images: HashMap<PathBuf, Vec<CoverSigEntry>> = HashMap::new();
        let mut cover_subdirs_of: HashMap<PathBuf, Vec<(String, PathBuf)>> = HashMap::new();
        let mut nested_cover_subdirs_of: HashMap<PathBuf, Vec<(String, PathBuf)>> = HashMap::new();
        let mut root_canon_prefixes: Vec<(&Path, String)> = Vec::with_capacity(roots.len());
        let mut discovered_files: u32 = 0;
        let mut last_discover_emit = Instant::now() - Duration::from_millis(200);
        let mut cancelled = false;

        'discover: for root in roots {
            if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                cancelled = true;
                break 'discover;
            }
            if !root.exists() {
                continue;
            }
            root_canon_prefixes.push((root.as_path(), normalize_path_key(root)));
            for entry in WalkDir::new(root)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if e.depth() == 0 {
                        return true;
                    }
                    let Some(name) = e.file_name().to_str() else {
                        return true;
                    };
                    if e.file_type().is_dir() {
                        !is_junk_directory_name(name)
                    } else {
                        !is_junk_filename(name)
                    }
                })
                .flatten()
            {
                if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'discover;
                }
                let file_type = entry.file_type();
                let path = entry.path();
                if file_type.is_dir() {
                    walked_dirs.insert(path.to_path_buf());
                    if entry.depth() > 0 {
                        if let (Some(parent), Some(dir_name)) =
                            (path.parent(), path.file_name().and_then(|n| n.to_str()))
                        {
                            if COVER_SUBDIR_NAMES
                                .iter()
                                .any(|cand| cand.eq_ignore_ascii_case(dir_name))
                            {
                                cover_subdirs_of
                                    .entry(parent.to_path_buf())
                                    .or_default()
                                    .push((dir_name.to_ascii_lowercase(), path.to_path_buf()));
                            }
                            if parent
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|pname| {
                                    COVER_SUBDIR_NAMES
                                        .iter()
                                        .any(|cand| cand.eq_ignore_ascii_case(pname))
                                })
                            {
                                nested_cover_subdirs_of
                                    .entry(parent.to_path_buf())
                                    .or_default()
                                    .push((dir_name.to_ascii_lowercase(), path.to_path_buf()));
                            }
                        }
                    }
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                let Some(parent) = path.parent() else {
                    continue;
                };

                // Classify relevant file categories purely in memory FIRST so irrelevant sidecars
                // (.lrc, .log, .txt, .pdf, .m3u8, .accurip, etc.) incur ZERO metadata() syscalls.
                let is_cue = is_cue_file(path);
                let is_iso_ext = !is_cue
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"));
                let is_audio = !is_cue && !is_iso_ext && is_supported_audio_file(path);
                let is_cover_img =
                    !is_cue && !is_iso_ext && !is_audio && is_cover_image_ext(path);
                if !(is_cue || is_iso_ext || is_audio || is_cover_img) {
                    continue;
                }
                let is_sacd_iso = is_iso_ext
                    && !is_appledouble_sidecar_path(path)
                    && crate::audio::sacd_iso::is_sacd_iso_file(path);
                if is_iso_ext && !is_sacd_iso {
                    continue;
                }

                if is_cue {
                    let meta_sig = entry
                        .metadata()
                        .ok()
                        .map(|m| file_meta_sig_from_metadata(&m));
                    let check_magic = meta_sig
                        .map(|s| may_have_appledouble_header(path, s.size_bytes, true))
                        .unwrap_or(true);
                    if check_magic && has_appledouble_magic(path) {
                        debug!("Skipping AppleDouble junk CUE file '{}'", path.display());
                        continue;
                    }
                    if let Some(sig) = meta_sig.or_else(|| file_meta_sig(path)) {
                        file_meta_sigs.insert(path.to_path_buf(), sig);
                    }
                    dir_entries
                        .entry(parent.to_path_buf())
                        .or_default()
                        .0
                        .push(path.to_path_buf());
                    discovered_files = discovered_files.saturating_add(1);
                } else if is_sacd_iso {
                    if let Some(sig) = entry
                        .metadata()
                        .ok()
                        .map(|m| file_meta_sig_from_metadata(&m))
                        .or_else(|| file_meta_sig(path))
                    {
                        file_meta_sigs.insert(path.to_path_buf(), sig);
                    }
                    dir_entries
                        .entry(parent.to_path_buf())
                        .or_default()
                        .2
                        .push(path.to_path_buf());
                    discovered_files = discovered_files.saturating_add(1);
                } else if is_audio {
                    let meta_sig = entry
                        .metadata()
                        .ok()
                        .map(|m| file_meta_sig_from_metadata(&m));
                    let check_magic = meta_sig
                        .map(|s| may_have_appledouble_header(path, s.size_bytes, false))
                        .unwrap_or(false);
                    if check_magic && has_appledouble_magic(path) {
                        debug!("Skipping AppleDouble junk audio file '{}'", path.display());
                        continue;
                    }
                    if let Some(sig) = meta_sig.or_else(|| file_meta_sig(path)) {
                        file_meta_sigs.insert(path.to_path_buf(), sig);
                    }
                    dir_entries
                        .entry(parent.to_path_buf())
                        .or_default()
                        .1
                        .push(path.to_path_buf());
                    discovered_files = discovered_files.saturating_add(1);
                } else if is_cover_img {
                    if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
                        if !is_junk_filename(fname) {
                            if let Some(sig) = entry
                                .metadata()
                                .ok()
                                .map(|m| file_meta_sig_from_metadata(&m))
                                .or_else(|| file_meta_sig(path))
                            {
                                dir_cover_images
                                    .entry(parent.to_path_buf())
                                    .or_default()
                                    .push((fname.to_ascii_lowercase(), sig));
                            }
                        }
                    }
                }

                if emit_events && last_discover_emit.elapsed() >= Duration::from_millis(100) {
                    let cur_label = parent
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_string();
                    self.emit_scan_progress(&LibraryScanProgressEvent {
                        running: true,
                        stage: "discovering".to_string(),
                        dirs_done: 0,
                        dirs_total: dir_entries.len() as u32,
                        files_done: 0,
                        files_total: discovered_files,
                        albums_indexed: 0,
                        tracks_indexed: 0,
                        progress: 0.0,
                        eta_seconds: None,
                        current_dir: cur_label,
                    });
                    last_discover_emit = Instant::now();
                }
            }
        }

        if cancelled {
            self.flush_probe_cache_upserts(pending_cache_upserts);
            self.flush_dir_cache_upserts(pending_dir_cache_upserts);
            if emit_events {
                self.emit_scan_progress(&LibraryScanProgressEvent {
                    running: false,
                    stage: "cancelled".to_string(),
                    dirs_done: 0,
                    dirs_total: dir_entries.len() as u32,
                    files_done: 0,
                    files_total: discovered_files,
                    albums_indexed: 0,
                    tracks_indexed: 0,
                    progress: 0.0,
                    eta_seconds: Some(0),
                    current_dir: String::new(),
                });
                progress_guard.finished = true;
            }
            return Ok((Vec::new(), true));
        }

        // Phase 2: Index discovered album directories using directory-level fingerprint
        // short-circuiting, lazy on-demand `local_file_probe_cache` loading, and parallel
        // pre-probing for dirty/new directories only.
        let mut ordered_dirs: Vec<(PathBuf, Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>)> =
            dir_entries
                .into_iter()
                .map(|(album_dir, (mut cue_files, mut audio_files, mut sacd_iso_files))| {
                    cue_files.sort();
                    cue_files.dedup();
                    audio_files.sort();
                    audio_files.dedup();
                    sacd_iso_files.sort();
                    sacd_iso_files.dedup();
                    (album_dir, cue_files, audio_files, sacd_iso_files)
                })
                .collect();

        root_canon_prefixes.sort_by(|a, b| {
            b.0.components()
                .count()
                .cmp(&a.0.components().count())
                .then_with(|| b.0.as_os_str().len().cmp(&a.0.as_os_str().len()))
        });

        let dir_keys: Vec<String> = ordered_dirs
            .iter()
            .map(|(album_dir, _, _, _)| resolve_walked_path_key(album_dir, &root_canon_prefixes))
            .collect();

        // Pre-collect globally CUE-claimed backing image files across all discovered directories
        // so a single-file album image is NEVER indexed a second time alongside its split virtual
        // CUE tracks (even when `.cue` and its backing image sit in different scanned folders).
        // Also filters renamed >128 B AppleDouble `.cue` files in-memory with zero extra syscalls
        // and records CUE-referenced backing paths (including cross-directory backing signatures).
        let mut global_cue_claimed_keys: HashSet<String> = HashSet::new();
        let mut claimed_parent_dir_keys: HashSet<String> = HashSet::new();
        let mut cue_referenced_paths_by_dir: Vec<Vec<PathBuf>> =
            vec![Vec::new(); ordered_dirs.len()];
        let mut cue_external_backing_by_dir: Vec<Vec<(String, FileMetaSig)>> =
            vec![Vec::new(); ordered_dirs.len()];

        for (dir_idx, (cue_dir, cue_files, _, _)) in ordered_dirs.iter_mut().enumerate() {
            let cue_dir_key = &dir_keys[dir_idx];
            let mut valid_cues: Vec<PathBuf> = Vec::with_capacity(cue_files.len());
            let mut dir_seen_refs: HashSet<String> = HashSet::new();

            for cue_path in cue_files.iter() {
                if let Ok(raw_bytes) = fs::read(cue_path) {
                    if raw_bytes.len() >= 4 && raw_bytes[..4] == APPLEDOUBLE_MAGIC {
                        debug!(
                            "Skipping renamed AppleDouble junk CUE file '{}'",
                            cue_path.display()
                        );
                        continue;
                    }
                    valid_cues.push(cue_path.clone());
                    let text = decode_cue_bytes(&raw_bytes);
                    if let Ok(sheet) = parse_cue_str(&text, cue_path, cue_dir) {
                        let any_exists = sheet.tracks.iter().any(|t| {
                            file_meta_sigs.contains_key(&t.audio_file) || t.audio_file.is_file()
                        });
                        if any_exists {
                            let all_refs = sheet
                                .referenced_files
                                .iter()
                                .chain(sheet.tracks.iter().map(|t| &t.audio_file));
                            for f in all_refs {
                                let known_walked = file_meta_sigs.contains_key(f);
                                if !known_walked && !f.is_file() {
                                    continue;
                                }
                                let norm_key = if known_walked {
                                    resolve_walked_path_key(f, &root_canon_prefixes)
                                } else {
                                    normalize_path_key(f)
                                };
                                global_cue_claimed_keys.insert(norm_key.clone());
                                let parent_key_opt = f.parent().map(|parent| {
                                    if known_walked {
                                        resolve_walked_path_key(parent, &root_canon_prefixes)
                                    } else {
                                        normalize_path_key(parent)
                                    }
                                });
                                if let Some(ref parent_key) = parent_key_opt {
                                    claimed_parent_dir_keys.insert(parent_key.clone());
                                }
                                if !known_walked {
                                    if let Ok(canon_f) = fs::canonicalize(f) {
                                        if let Some(canon_parent) = canon_f.parent() {
                                            claimed_parent_dir_keys
                                                .insert(normalize_path_key(canon_parent));
                                        }
                                    }
                                }
                                if dir_seen_refs.insert(norm_key.clone()) {
                                    cue_referenced_paths_by_dir[dir_idx].push(f.clone());
                                    let is_external =
                                        parent_key_opt.as_deref() != Some(cue_dir_key.as_str());
                                    if is_external {
                                        let sig = file_meta_sigs
                                            .get(f)
                                            .copied()
                                            .or_else(|| file_meta_sig(f))
                                            .unwrap_or_default();
                                        cue_external_backing_by_dir[dir_idx].push((norm_key, sig));
                                    }
                                }
                            }
                        }
                    }
                } else {
                    valid_cues.push(cue_path.clone());
                }
            }
            *cue_files = valid_cues;
        }

        let (existing_albums_by_dir, dir_cache_map) = if allow_dir_short_circuit {
            let ordered_canon_keys: HashSet<&str> = dir_keys.iter().map(String::as_str).collect();
            let ordered_lex_keys: HashSet<String> = ordered_dirs
                .iter()
                .map(|(d, _, _, _)| lexical_normalize_path_key(d))
                .collect();
            let existing: HashMap<String, LocalAlbum> = self
                .db
                .list_local_albums(None, None, false)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|alb| {
                    let p = Path::new(&alb.folder_path);
                    let lex = lexical_normalize_path_key(p);
                    if ordered_canon_keys.contains(lex.as_str()) {
                        Some((lex, alb))
                    } else if ordered_lex_keys.contains(&lex) || lex.contains('~') {
                        Some((normalize_path_key(p), alb))
                    } else {
                        None
                    }
                })
                .collect();
            let cache = self.db.load_scan_dir_cache_map().unwrap_or_default();
            (existing, cache)
        } else {
            (HashMap::new(), HashMap::new())
        };

        let (covers_dir_lex_key, covers_dir_canon_key, covers_dir_files): (
            String,
            String,
            HashSet<String>,
        ) = if allow_dir_short_circuit && !existing_albums_by_dir.is_empty() {
            let mut files = HashSet::new();
            if let Ok(rd) = fs::read_dir(&self.covers_dir) {
                for entry in rd.flatten() {
                    if entry.file_type().ok().is_some_and(|ft| ft.is_file()) {
                        let file_name = entry.file_name();
                        if let Some(name) = file_name.to_str() {
                            if cfg!(target_os = "windows") {
                                files.insert(name.to_ascii_lowercase());
                            } else {
                                files.insert(name.to_string());
                            }
                        }
                    }
                }
            }
            if files.is_empty() {
                (String::new(), String::new(), files)
            } else {
                (
                    lexical_normalize_path_key(&self.covers_dir),
                    normalize_path_key(&self.covers_dir),
                    files,
                )
            }
        } else {
            (String::new(), String::new(), HashSet::new())
        };

        let mut fingerprints: Vec<String> = Vec::with_capacity(ordered_dirs.len());
        let mut unchanged_albums: Vec<Option<LocalAlbum>> = Vec::with_capacity(ordered_dirs.len());
        let mut dirty_indices: Vec<usize> = Vec::new();

        for (dir_idx, (album_dir, cue_files, audio_files, sacd_iso_files)) in
            ordered_dirs.iter().enumerate()
        {
            let dir_key = &dir_keys[dir_idx];
            let cover_sigs = collect_cover_signatures_for_album(
                album_dir,
                Some(&walked_dirs),
                &dir_cover_images,
                &cover_subdirs_of,
                &nested_cover_subdirs_of,
            );
            let dir_has_claimed_audio = claimed_parent_dir_keys.contains(dir_key);
            let fp = compute_scan_dir_fingerprint(
                cue_files,
                audio_files,
                sacd_iso_files,
                &file_meta_sigs,
                dir_has_claimed_audio,
                &global_cue_claimed_keys,
                &cue_external_backing_by_dir[dir_idx],
                &cover_sigs,
                &root_canon_prefixes,
            );

            let unchanged = if allow_dir_short_circuit {
                dir_cache_map
                    .get(dir_key)
                    .and_then(|(cached_album_id, cached_fp, cached_epoch)| {
                        if *cached_epoch != SCAN_DIR_RULE_EPOCH || cached_fp != &fp {
                            return None;
                        }
                        let existing_alb = existing_albums_by_dir.get(dir_key)?;
                        if existing_alb.id != *cached_album_id || existing_alb.track_count == 0 {
                            return None;
                        }
                        if let Some(cp) = existing_alb
                            .cover_path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let cp_path = Path::new(cp);
                            let cover_exists_fast = cp_path
                                .parent()
                                .zip(cp_path.file_name().and_then(|n| n.to_str()))
                                .is_some_and(|(cp_parent, cp_fname)| {
                                    if dir_cover_images.get(cp_parent).is_some_and(|entries| {
                                        entries.iter().any(|(fname_lower, _)| {
                                            fname_lower.eq_ignore_ascii_case(cp_fname)
                                        })
                                    }) {
                                        return true;
                                    }
                                    if !covers_dir_files.is_empty() {
                                        let in_covers_dir = cp_parent == self.covers_dir.as_path()
                                            || {
                                                let lex = lexical_normalize_path_key(cp_parent);
                                                lex == covers_dir_lex_key
                                                    || lex == covers_dir_canon_key
                                            };
                                        if in_covers_dir {
                                            let fname_key = if cfg!(target_os = "windows") {
                                                cp_fname.to_ascii_lowercase()
                                            } else {
                                                cp_fname.to_string()
                                            };
                                            if covers_dir_files.contains(&fname_key) {
                                                return true;
                                            }
                                        }
                                    }
                                    if lexical_normalize_path_key(cp_parent) == *dir_key
                                        && dir_cover_images.get(album_dir).is_some_and(|entries| {
                                            entries.iter().any(|(fname_lower, _)| {
                                                fname_lower.eq_ignore_ascii_case(cp_fname)
                                            })
                                        })
                                    {
                                        return true;
                                    }
                                    false
                                });
                            if !cover_exists_fast && !cp_path.is_file() {
                                return None;
                            }
                        }
                        Some(existing_alb.clone())
                    })
            } else {
                None
            };

            if unchanged.is_none() {
                dirty_indices.push(dir_idx);
            }
            fingerprints.push(fp);
            unchanged_albums.push(unchanged);
        }

        let skipped_dirs = ordered_dirs.len().saturating_sub(dirty_indices.len());
        let mut dirty_path_set: HashSet<String> = HashSet::new();
        let mut dirty_paths: Vec<String> = Vec::new();
        for &dir_idx in &dirty_indices {
            let (_, _, audio_files, _) = &ordered_dirs[dir_idx];
            for audio_path in audio_files {
                let key = resolve_walked_path_key(audio_path, &root_canon_prefixes);
                if dirty_path_set.insert(key.clone()) {
                    dirty_paths.push(key);
                }
            }
            for cue_backing in &cue_referenced_paths_by_dir[dir_idx] {
                let key = if file_meta_sigs.contains_key(cue_backing) {
                    resolve_walked_path_key(cue_backing, &root_canon_prefixes)
                } else {
                    normalize_path_key(cue_backing)
                };
                if dirty_path_set.insert(key.clone()) {
                    dirty_paths.push(key);
                }
            }
        }

        let mut persistent_cache: HashMap<String, (u64, i64, String)> = if dirty_paths.is_empty() {
            HashMap::new()
        } else {
            self.db
                .load_local_probe_cache_for_paths(&dirty_paths)
                .unwrap_or_default()
        };
        let loaded_probe_rows = persistent_cache.len();
        self.last_scan_loaded_probe_rows
            .store(loaded_probe_rows, Ordering::Relaxed);
        self.last_scan_skipped_dirs
            .store(skipped_dirs, Ordering::Relaxed);

        let total_dirs = ordered_dirs.len() as u32;
        let total_files: u32 = ordered_dirs
            .iter()
            .map(|(_, cues, audios, isos)| (cues.len() + audios.len() + isos.len()) as u32)
            .sum();

        let mut indexed_albums = Vec::new();
        let mut dirs_done: u32 = 0;
        let mut files_done: u32 = 0;
        let mut albums_indexed: u32 = 0;
        let mut tracks_indexed: u32 = 0;
        let index_started = Instant::now();
        let mut last_index_emit = Instant::now() - Duration::from_millis(200);
        let mut dirty_preprobe_cursor: usize = 0;
        let mut preprobed_until_dir_idx: usize = 0;
        let no_cancel = AtomicBool::new(false);
        let effective_cancel: &AtomicBool = if emit_events {
            self.cancel_flag.as_ref()
        } else {
            &no_cancel
        };

        if emit_events && total_dirs > 0 {
            self.emit_scan_progress(&LibraryScanProgressEvent {
                running: true,
                stage: "indexing".to_string(),
                dirs_done: 0,
                dirs_total: total_dirs,
                files_done: 0,
                files_total: total_files,
                albums_indexed: 0,
                tracks_indexed: 0,
                progress: 0.0,
                eta_seconds: None,
                current_dir: String::new(),
            });
        }

        for dir_idx in 0..ordered_dirs.len() {
            if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }

            let (album_dir, cue_files, audio_files, sacd_iso_files) = &ordered_dirs[dir_idx];
            let dir_file_count =
                (cue_files.len() + audio_files.len() + sacd_iso_files.len()) as u32;
            let dir_label = album_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();

            if let Some(existing_alb) = unchanged_albums[dir_idx].take() {
                albums_indexed = albums_indexed.saturating_add(1);
                tracks_indexed = tracks_indexed.saturating_add(existing_alb.track_count);
                indexed_albums.push(existing_alb);
            } else {
                while dirty_preprobe_cursor < dirty_indices.len()
                    && dirty_indices[dirty_preprobe_cursor] < dir_idx
                {
                    dirty_preprobe_cursor += 1;
                }

                // Collect uncached audio files across upcoming dirty/new directories in batches
                // of 40 and pre-probe them in parallel so directory indexing hits the warm cache.
                if dir_idx >= preprobed_until_dir_idx {
                    let mut uncached_entries: Vec<(PathBuf, String, u64, i64)> = Vec::new();
                    let mut seen_batch_keys: HashSet<String> = HashSet::new();
                    let mut looked_dirty_dirs: usize = 0;

                    while dirty_preprobe_cursor < dirty_indices.len()
                        && uncached_entries.len() < PREPROBE_BATCH_TARGET
                        && looked_dirty_dirs < PREPROBE_LOOKAHEAD_DIRS
                    {
                        if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                            cancelled = true;
                            break;
                        }
                        let lookahead_dir_idx = dirty_indices[dirty_preprobe_cursor];
                        let (_, _, candidate_audios, _) = &ordered_dirs[lookahead_dir_idx];
                        for audio_path in candidate_audios {
                            let sig_opt = file_meta_sigs
                                .get(audio_path)
                                .map(|s| (s.size_bytes, s.modified_at))
                                .or_else(|| file_size_and_mtime(audio_path));
                            if let Some((size_bytes, modified_at)) = sig_opt {
                                let norm_key =
                                    resolve_walked_path_key(audio_path, &root_canon_prefixes);
                                let is_cached = persistent_cache.get(&norm_key).is_some_and(
                                    |(c_size, c_mtime, c_json)| {
                                        *c_size == size_bytes
                                            && *c_mtime == modified_at
                                            && serde_json::from_str::<CachedProbeMeta>(c_json)
                                                .map(|m| m.classical_probed)
                                                .unwrap_or(false)
                                    },
                                );
                                if !is_cached && seen_batch_keys.insert(norm_key.clone()) {
                                    uncached_entries.push((
                                        audio_path.clone(),
                                        norm_key,
                                        size_bytes,
                                        modified_at,
                                    ));
                                }
                            }
                        }
                        dirty_preprobe_cursor += 1;
                        looked_dirty_dirs += 1;
                    }
                    preprobed_until_dir_idx = dirty_indices
                        .get(dirty_preprobe_cursor)
                        .copied()
                        .unwrap_or(ordered_dirs.len());

                    if cancelled {
                        break;
                    }

                    if uncached_entries.len() >= PREPROBE_MIN_PARALLEL {
                        for chunk in uncached_entries.chunks(PREPROBE_BATCH_TARGET) {
                            if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                                cancelled = true;
                                break;
                            }
                            let chunk_paths: Vec<PathBuf> =
                                chunk.iter().map(|(p, _, _, _)| p.clone()).collect();
                            let mut probed_map = parallel_probe_uncached_files(
                                &chunk_paths,
                                effective_cancel,
                                PREPROBE_WORKERS,
                            );
                            for (path, norm_key, size_bytes, modified_at) in chunk {
                                if let Some(probed) = probed_map.remove(path) {
                                    let dto = CachedProbeMeta::from_audio_meta(&probed, None);
                                    if let Ok(json) = serde_json::to_string(&dto) {
                                        let entry = (*size_bytes, *modified_at, json);
                                        persistent_cache.insert(norm_key.clone(), entry.clone());
                                        pending_cache_upserts.insert(norm_key.clone(), entry);
                                    }
                                }
                            }
                            if pending_cache_upserts.len() >= 250 {
                                let to_flush = std::mem::take(&mut pending_cache_upserts);
                                self.flush_probe_cache_upserts(to_flush);
                            }
                        }
                        if cancelled || (emit_events && self.cancel_flag.load(Ordering::Relaxed)) {
                            cancelled = true;
                            break;
                        }
                    }
                }

                match self.index_single_directory_with_cache(
                    album_dir,
                    &dir_keys[dir_idx],
                    cue_files,
                    audio_files,
                    sacd_iso_files,
                    &file_meta_sigs,
                    &global_cue_claimed_keys,
                    &root_canon_prefixes,
                    &mut persistent_cache,
                    &mut pending_cache_upserts,
                ) {
                    Ok(Some(album)) => {
                        let final_fp = if album.cover_path.as_deref().is_some_and(|cp| {
                            Path::new(cp).parent().is_some_and(|p| {
                                p == album_dir.as_path()
                                    || resolve_walked_path_key(p, &root_canon_prefixes)
                                        == dir_keys[dir_idx]
                            })
                        }) {
                            let refreshed_covers = collect_cover_signatures_for_album(
                                album_dir,
                                None,
                                &dir_cover_images,
                                &cover_subdirs_of,
                                &nested_cover_subdirs_of,
                            );
                            compute_scan_dir_fingerprint(
                                cue_files,
                                audio_files,
                                sacd_iso_files,
                                &file_meta_sigs,
                                claimed_parent_dir_keys.contains(&dir_keys[dir_idx]),
                                &global_cue_claimed_keys,
                                &cue_external_backing_by_dir[dir_idx],
                                &refreshed_covers,
                                &root_canon_prefixes,
                            )
                        } else {
                            fingerprints[dir_idx].clone()
                        };
                        pending_dir_cache_upserts.push((
                            dir_keys[dir_idx].clone(),
                            album.id.clone(),
                            final_fp,
                            SCAN_DIR_RULE_EPOCH,
                        ));
                        albums_indexed = albums_indexed.saturating_add(1);
                        tracks_indexed = tracks_indexed.saturating_add(album.track_count);
                        indexed_albums.push(album);
                    }
                    Ok(None) => {
                        if let Some((cached_album_id, _, _)) = dir_cache_map.get(&dir_keys[dir_idx])
                        {
                            stale_dir_cache_album_ids.push(cached_album_id.clone());
                        }
                    }
                    Err(err) => {
                        warn!("Failed indexing directory '{}': {}", album_dir.display(), err);
                    }
                }
            }

            dirs_done = dirs_done.saturating_add(1);
            files_done = files_done.saturating_add(dir_file_count);

            // Periodically flush cache batches during huge library scans so progress survives crashes.
            if pending_cache_upserts.len() >= 250 {
                let to_flush = std::mem::take(&mut pending_cache_upserts);
                self.flush_probe_cache_upserts(to_flush);
            }
            if pending_dir_cache_upserts.len() >= 100 {
                let to_flush = std::mem::take(&mut pending_dir_cache_upserts);
                self.flush_dir_cache_upserts(to_flush);
            }

            if emit_events
                && (dirs_done == total_dirs
                    || last_index_emit.elapsed() >= Duration::from_millis(80))
            {
                let progress = if total_files > 0 {
                    ((files_done as f64 / total_files as f64) * 100.0).clamp(0.0, 100.0)
                } else {
                    100.0
                };
                let elapsed = index_started.elapsed().as_secs_f64();
                let eta_seconds = if files_done >= total_files {
                    Some(0)
                } else if files_done >= 3 && elapsed >= 0.5 {
                    let rate = (files_done as f64) / elapsed;
                    if rate > 0.01 {
                        Some((((total_files - files_done) as f64) / rate).ceil() as u64)
                    } else {
                        None
                    }
                } else {
                    None
                };

                self.emit_scan_progress(&LibraryScanProgressEvent {
                    running: true,
                    stage: "indexing".to_string(),
                    dirs_done,
                    dirs_total: total_dirs,
                    files_done,
                    files_total: total_files,
                    albums_indexed,
                    tracks_indexed,
                    progress,
                    eta_seconds,
                    current_dir: dir_label,
                });
                last_index_emit = Instant::now();
            }
        }

        self.flush_probe_cache_upserts(pending_cache_upserts);
        self.flush_dir_cache_upserts(pending_dir_cache_upserts);
        if !stale_dir_cache_album_ids.is_empty() {
            let _ = self
                .db
                .delete_scan_dir_cache_by_album_ids(&stale_dir_cache_album_ids);
        }

        debug!(
            "Local library scan completed: total_dirs={}, skipped_dirs={}, loaded_probe_rows={}, cancelled={}",
            total_dirs,
            self.last_scan_skipped_dirs.load(Ordering::Relaxed),
            self.last_scan_loaded_probe_rows.load(Ordering::Relaxed),
            cancelled
        );

        if emit_events {
            let final_progress = if cancelled {
                if total_files > 0 {
                    ((files_done as f64 / total_files as f64) * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                }
            } else {
                100.0
            };
            self.emit_scan_progress(&LibraryScanProgressEvent {
                running: false,
                stage: if cancelled {
                    "cancelled".to_string()
                } else {
                    "completed".to_string()
                },
                dirs_done,
                dirs_total: total_dirs,
                files_done,
                files_total: total_files,
                albums_indexed,
                tracks_indexed,
                progress: final_progress,
                eta_seconds: Some(0),
                current_dir: String::new(),
            });
            progress_guard.finished = true;
        }

        Ok((indexed_albums, cancelled))
    }

    #[allow(clippy::too_many_arguments)]
    fn index_single_directory_with_cache(
        &self,
        album_dir: &Path,
        album_dir_key: &str,
        cue_files: &[PathBuf],
        audio_files: &[PathBuf],
        sacd_iso_files: &[PathBuf],
        file_meta_sigs: &HashMap<PathBuf, FileMetaSig>,
        global_cue_claimed_keys: &HashSet<String>,
        root_canon_prefixes: &[(&Path, String)],
        persistent_cache: &mut HashMap<String, (u64, i64, String)>,
        pending_cache_upserts: &mut HashMap<String, (u64, i64, String)>,
    ) -> AppResult<Option<LocalAlbum>> {
        let folder_str = album_dir.to_string_lossy().into_owned();
        let existing_album = self.db.get_local_album_by_folder(&folder_str)?;
        let album_id = existing_album
            .as_ref()
            .map(|a| a.id.clone())
            .unwrap_or_else(|| stable_md5_id(album_dir_key));

        // Check disk cover & existing valid cover upfront so incremental rescans do not reopen
        // cached tracks solely to check for embedded artwork.
        let disk_cover = find_folder_cover(album_dir).or_else(|| {
            if is_disc_subfolder(album_dir) {
                album_dir.parent().and_then(find_folder_cover)
            } else {
                None
            }
        });
        let existing_valid_cover = if disk_cover.is_none() {
            existing_album
                .as_ref()
                .and_then(|a| a.cover_path.as_deref())
                .filter(|p| !p.trim().is_empty() && Path::new(p).is_file())
                .map(PathBuf::from)
        } else {
            None
        };
        let need_embedded_cover = disk_cover.is_none() && existing_valid_cover.is_none();

        let mut probe_cache: HashMap<PathBuf, AudioFileMeta> = HashMap::new();
        let mut get_meta = |p: &Path, want_cover: bool| -> AudioFileMeta {
            if let Some(cached) = probe_cache.get(p) {
                if !want_cover || cached.embedded_cover.is_some() {
                    return cached.clone();
                }
            }

            let known_sig = file_meta_sigs
                .get(p)
                .map(|s| (s.size_bytes, s.modified_at));
            let norm_key = if known_sig.is_some() {
                resolve_walked_path_key(p, root_canon_prefixes)
            } else {
                normalize_path_key(p)
            };
            let file_sig = known_sig.or_else(|| file_size_and_mtime(p));

            if let Some((size_bytes, modified_at)) = file_sig {
                if let Some((c_size, c_mtime, c_json)) = persistent_cache.get(&norm_key) {
                    if *c_size == size_bytes && *c_mtime == modified_at {
                        if let Ok(parsed) = serde_json::from_str::<CachedProbeMeta>(c_json) {
                            let can_reuse = parsed.classical_probed
                                && (!want_cover || parsed.has_embedded_cover == Some(false));
                            if can_reuse {
                                let meta = parsed.into_audio_meta();
                                probe_cache.insert(p.to_path_buf(), meta.clone());
                                return meta;
                            }
                        }
                    }
                }
            }

            let probed = probe_audio_file(p, want_cover);
            if let Some((size_bytes, modified_at)) = file_sig {
                let has_cover_flag = if want_cover {
                    Some(probed.embedded_cover.is_some())
                } else {
                    None
                };
                let dto = CachedProbeMeta::from_audio_meta(&probed, has_cover_flag);
                if let Ok(json) = serde_json::to_string(&dto) {
                    let entry = (size_bytes, modified_at, json);
                    persistent_cache.insert(norm_key.clone(), entry.clone());
                    pending_cache_upserts.insert(norm_key, entry);
                }
            }
            probe_cache.insert(p.to_path_buf(), probed.clone());
            probed
        };

        // Step 1: Parse `.cue` sheets, deduplicate redundant `.cue` files claiming the exact same
        // backing image(s), and collect all claimed underlying monolithic audio files.
        let mut candidate_sheets: Vec<(Vec<String>, usize, CueSheet)> = Vec::new();
        let mut cue_claimed_keys: HashSet<String> = global_cue_claimed_keys.clone();

        for cue_path in cue_files {
            let parsed = parse_cue_file_skip_appledouble(cue_path, |audio_path| {
                if file_meta_sigs.contains_key(audio_path) || audio_path.is_file() {
                    let meta = get_meta(audio_path, false);
                    let dur = sanitize_finite_nonneg_secs(meta.duration_secs);
                    if dur > 0.0 {
                        Some(dur)
                    } else {
                        None
                    }
                } else {
                    None
                }
            });

            match parsed {
                Ok(Some(sheet)) => {
                    let has_existing = sheet.tracks.iter().any(|t| {
                        file_meta_sigs.contains_key(&t.audio_file) || t.audio_file.is_file()
                    });
                    if has_existing {
                        let mut backing_vec: Vec<String> = Vec::new();
                        for f in &sheet.referenced_files {
                            let known = file_meta_sigs.contains_key(f);
                            if known || f.is_file() {
                                let k = if known {
                                    resolve_walked_path_key(f, root_canon_prefixes)
                                } else {
                                    normalize_path_key(f)
                                };
                                cue_claimed_keys.insert(k.clone());
                                if !backing_vec.contains(&k) {
                                    backing_vec.push(k);
                                }
                            }
                        }
                        for t in &sheet.tracks {
                            let known = file_meta_sigs.contains_key(&t.audio_file);
                            if known || t.audio_file.is_file() {
                                let k = if known {
                                    resolve_walked_path_key(&t.audio_file, root_canon_prefixes)
                                } else {
                                    normalize_path_key(&t.audio_file)
                                };
                                cue_claimed_keys.insert(k.clone());
                                if !backing_vec.contains(&k) {
                                    backing_vec.push(k);
                                }
                            }
                        }
                        backing_vec.sort();

                        // Prefer `.cue` files whose declared filename directly matches the actual
                        // backing audio file on disk (e.g. `CDImage.flac.cue` over stale `CDImage.wav.cue`).
                        let direct_match_score = sheet
                            .tracks
                            .iter()
                            .filter(|t| {
                                let decl_base = t
                                    .declared_file
                                    .rsplit(['/', '\\'])
                                    .next()
                                    .unwrap_or(&t.declared_file);
                                t.audio_file
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .map(|actual| actual.eq_ignore_ascii_case(decl_base))
                                    .unwrap_or(false)
                            })
                            .count();

                        if let Some((_, existing_score, existing_sheet)) = candidate_sheets
                            .iter_mut()
                            .find(|(keys, _, _)| *keys == backing_vec)
                        {
                            if direct_match_score > *existing_score {
                                *existing_score = direct_match_score;
                                *existing_sheet = sheet;
                            }
                        } else {
                            candidate_sheets.push((backing_vec, direct_match_score, sheet));
                        }
                    } else {
                        debug!(
                            "Skipping CUE '{}' because none of its referenced audio files exist",
                            cue_path.display()
                        );
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    warn!("Failed to parse CUE '{}': {}", cue_path.display(), err);
                }
            }
        }

        let parsed_sheets: Vec<CueSheet> = candidate_sheets
            .into_iter()
            .map(|(_, _, sheet)| sheet)
            .collect();

        // Step 2: Emit split `LocalTrack`s from `.cue` sheets.
        let mut tracks: Vec<LocalTrack> = Vec::new();
        let mut inferred_album_title: Option<String> = None;
        let mut inferred_artist: Option<String> = None;
        let mut inferred_composer: Option<String> = None;
        let mut inferred_label: Option<String> = None;
        let mut inferred_catalog_no: Option<String> = None;
        let mut inferred_release_year: Option<u32> = None;
        let mut embedded_cover_candidate: Option<(Vec<u8>, &'static str)> = None;

        for (sheet_idx, sheet) in parsed_sheets.iter().enumerate() {
            if inferred_album_title.is_none() {
                inferred_album_title = sheet
                    .album_title
                    .as_deref()
                    .map(|s| decode_html_entities(s).trim().to_string())
                    .filter(|s| !s.is_empty());
            }
            if inferred_artist.is_none() {
                inferred_artist = sheet
                    .album_performer
                    .as_deref()
                    .map(|s| decode_html_entities(s).trim().to_string())
                    .filter(|s| !s.is_empty());
            }
            if inferred_composer.is_none() {
                inferred_composer = sheet
                    .composer
                    .as_deref()
                    .and_then(clean_classical_tag_value);
            }
            if inferred_label.is_none() {
                inferred_label = sheet.label.as_deref().and_then(clean_classical_tag_value);
            }
            if inferred_catalog_no.is_none() {
                inferred_catalog_no = sheet
                    .catalog_no
                    .as_deref()
                    .and_then(clean_classical_tag_value);
            }
            if inferred_release_year.is_none() {
                inferred_release_year = sheet.release_year;
            }

            let cue_path_str = sheet.cue_path.to_string_lossy().into_owned();
            let disc_no = if sheet.disc_no > 1 {
                sheet.disc_no
            } else if parsed_sheets.len() > 1 {
                (sheet_idx + 1) as u32
            } else {
                1
            };

            let cue_norm_key = resolve_walked_path_key(&sheet.cue_path, root_canon_prefixes);
            for ct in &sheet.tracks {
                let ct_known = file_meta_sigs.contains_key(&ct.audio_file);
                if !ct_known && !ct.audio_file.is_file() {
                    continue;
                }
                let want_cover = need_embedded_cover && embedded_cover_candidate.is_none();
                let audio_meta = get_meta(&ct.audio_file, want_cover);
                if embedded_cover_candidate.is_none() {
                    embedded_cover_candidate = audio_meta.embedded_cover.clone();
                }
                if inferred_album_title.is_none() {
                    inferred_album_title = audio_meta.album.clone();
                }
                if inferred_artist.is_none() {
                    inferred_artist = audio_meta.artist.clone();
                }
                if inferred_composer.is_none() {
                    inferred_composer = audio_meta.composer.clone();
                }
                if inferred_label.is_none() {
                    inferred_label = audio_meta.label.clone();
                }
                if inferred_catalog_no.is_none() {
                    inferred_catalog_no = audio_meta.catalog_no.clone();
                }
                if inferred_release_year.is_none() {
                    inferred_release_year = audio_meta.release_year;
                }

                let ct_audio_key = if ct_known {
                    resolve_walked_path_key(&ct.audio_file, root_canon_prefixes)
                } else {
                    normalize_path_key(&ct.audio_file)
                };
                let track_id = stable_md5_id(&format!(
                    "{}|{}|{}|{}",
                    ct_audio_key, cue_norm_key, disc_no, ct.track_no
                ));

                let track_title = decode_html_entities(&ct.title).trim().to_string();
                let track_artist = ct
                    .performer
                    .as_deref()
                    .map(|s| decode_html_entities(s).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        sheet
                            .album_performer
                            .as_deref()
                            .map(|s| decode_html_entities(s).trim().to_string())
                            .filter(|s| !s.is_empty())
                    })
                    .or_else(|| audio_meta.artist.clone())
                    .unwrap_or_else(|| "Unknown Artist".to_string());
                let track_composer = ct
                    .composer
                    .as_deref()
                    .and_then(clean_classical_tag_value)
                    .or_else(|| {
                        sheet
                            .composer
                            .as_deref()
                            .and_then(clean_classical_tag_value)
                    })
                    .or_else(|| audio_meta.composer.clone())
                    .unwrap_or_default();

                tracks.push(LocalTrack {
                    id: track_id,
                    album_id: album_id.clone(),
                    disc_no,
                    track_no: ct.track_no,
                    title: if track_title.is_empty() {
                        ct.title.clone()
                    } else {
                        track_title
                    },
                    artist: track_artist,
                    file_path: ct.audio_file.to_string_lossy().into_owned(),
                    cue_path: Some(cue_path_str.clone()),
                    cover_path: None,
                    cover_thumb_path: None,
                    start_secs: sanitize_finite_nonneg_secs(ct.start_secs),
                    end_secs: sanitize_optional_finite_nonneg_secs(ct.end_secs),
                    duration_secs: sanitize_finite_nonneg_secs(ct.duration_secs),
                    format: audio_meta.format,
                    sample_rate: audio_meta.sample_rate,
                    bit_depth: audio_meta.bit_depth,
                    channels: audio_meta.channels,
                    bitrate_kbps: audio_meta.bitrate_kbps,
                    is_favorite: false,
                    composer: track_composer,
                });
            }
        }

        // Step 3: Index non-CUE-claimed standalone audio files (deduplicating monolithic CUE images).
        let mut fallback_track_counter: u32 = tracks.len() as u32;
        for audio_path in audio_files {
            let audio_norm_key = resolve_walked_path_key(audio_path, root_canon_prefixes);
            if cue_claimed_keys.contains(&audio_norm_key) {
                debug!(
                    "Deduplicating monolithic CUE audio target '{}'",
                    audio_path.display()
                );
                continue;
            }
            fallback_track_counter += 1;
            let want_cover = need_embedded_cover && embedded_cover_candidate.is_none();
            let audio_meta = get_meta(audio_path, want_cover);
            if embedded_cover_candidate.is_none() {
                embedded_cover_candidate = audio_meta.embedded_cover.clone();
            }
            if inferred_album_title.is_none() {
                inferred_album_title = audio_meta.album.clone();
            }
            if inferred_artist.is_none() {
                inferred_artist = audio_meta.artist.clone();
            }
            if inferred_composer.is_none() {
                inferred_composer = audio_meta.composer.clone();
            }
            if inferred_label.is_none() {
                inferred_label = audio_meta.label.clone();
            }
            if inferred_catalog_no.is_none() {
                inferred_catalog_no = audio_meta.catalog_no.clone();
            }
            if inferred_release_year.is_none() {
                inferred_release_year = audio_meta.release_year;
            }

            let (fname_track_no, fname_title) = parse_filename_track_info(audio_path);
            let track_no = audio_meta
                .track_no
                .or(fname_track_no)
                .unwrap_or(fallback_track_counter);
            let disc_no = audio_meta.disc_no.unwrap_or(1);
            let title = audio_meta.title.unwrap_or(fname_title);
            let artist = audio_meta
                .artist
                .or_else(|| inferred_artist.clone())
                .unwrap_or_else(|| "Unknown Artist".to_string());
            let track_composer = audio_meta.composer.unwrap_or_default();

            let track_id = stable_md5_id(&format!("{}||0", audio_norm_key));

            tracks.push(LocalTrack {
                id: track_id,
                album_id: album_id.clone(),
                disc_no,
                track_no,
                title,
                artist,
                file_path: audio_path.to_string_lossy().into_owned(),
                cue_path: None,
                cover_path: None,
                cover_thumb_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: sanitize_finite_nonneg_secs(audio_meta.duration_secs),
                format: audio_meta.format,
                sample_rate: audio_meta.sample_rate,
                bit_depth: audio_meta.bit_depth,
                channels: audio_meta.channels,
                bitrate_kbps: audio_meta.bitrate_kbps,
                is_favorite: false,
                composer: track_composer,
            });
        }

        // Step 3b: Index valid Scarlett Book SACD `.iso` disc images (ignoring non-SACD `.iso` files).
        for (iso_idx, iso_path) in sacd_iso_files.iter().enumerate() {
            if !crate::audio::sacd_iso::is_sacd_iso_file(iso_path) {
                continue;
            }
            match crate::audio::sacd_iso::inspect_sacd_iso(iso_path) {
                Ok(info) => {
                    let iso_album_title = decode_html_entities(&info.album_title).trim().to_string();
                    if inferred_album_title.is_none() && !iso_album_title.is_empty() {
                        inferred_album_title = Some(iso_album_title);
                    }
                    let iso_artist = decode_html_entities(&info.artist).trim().to_string();
                    if inferred_artist.is_none() && !iso_artist.is_empty() {
                        inferred_artist = Some(iso_artist.clone());
                    }
                    let iso_path_str = iso_path.to_string_lossy().into_owned();
                    let iso_norm_key = resolve_walked_path_key(iso_path, root_canon_prefixes);
                    let disc_no = if sacd_iso_files.len() > 1 {
                        (iso_idx + 1) as u32
                    } else {
                        1
                    };
                    let track_format = if info.is_dst_compressed {
                        "SACD DST".to_string()
                    } else {
                        "DSD64".to_string()
                    };
                    let fallback_artist = if !iso_artist.is_empty() {
                        iso_artist
                    } else {
                        inferred_artist
                            .clone()
                            .unwrap_or_else(|| "Unknown Artist".to_string())
                    };

                    for t in info.tracks {
                        let track_uri = crate::audio::sacd_iso::format_sacd_track_uri(t.track_no);
                        let track_id = stable_md5_id(&format!(
                            "{}|{}|{}",
                            iso_norm_key, disc_no, track_uri
                        ));
                        let title = decode_html_entities(&t.title).trim().to_string();
                        let artist = decode_html_entities(&t.artist).trim().to_string();
                        tracks.push(LocalTrack {
                            id: track_id,
                            album_id: album_id.clone(),
                            disc_no,
                            track_no: t.track_no,
                            title: if title.is_empty() {
                                format!("Track {:02}", t.track_no)
                            } else {
                                title
                            },
                            artist: if artist.is_empty() {
                                fallback_artist.clone()
                            } else {
                                artist
                            },
                            file_path: iso_path_str.clone(),
                            cue_path: Some(track_uri),
                            cover_path: None,
                            start_secs: 0.0,
                            end_secs: None,
                            duration_secs: sanitize_finite_nonneg_secs(t.duration_secs),
                            format: track_format.clone(),
                            sample_rate: info.sample_rate,
                            bit_depth: 1,
                            channels: 2,
                            bitrate_kbps: 5645,
                            is_favorite: false,
                            ..Default::default()
                        });
                    }
                }
                Err(err) => {
                    debug!(
                        "Ignoring non-playable or invalid SACD ISO '{}': {}",
                        iso_path.display(),
                        err
                    );
                }
            }
        }

        if tracks.is_empty() {
            return Ok(None);
        }

        tracks.sort_by(|a, b| {
            a.disc_no
                .cmp(&b.disc_no)
                .then_with(|| a.track_no.cmp(&b.track_no))
                .then_with(|| a.title.cmp(&b.title))
        });

        // Step 4: Resolve album metadata, format badge, and best cover art.
        let (dir_artist, dir_title) = parse_folder_album_info(album_dir);
        let album_title = inferred_album_title.unwrap_or(dir_title);
        let album_artist = inferred_artist
            .or(dir_artist)
            .unwrap_or_else(|| "Unknown Artist".to_string());

        let rep_sample_rate = tracks.iter().map(|t| t.sample_rate).max().unwrap_or(0);
        let rep_bit_depth = tracks.iter().map(|t| t.bit_depth).max().unwrap_or(0);
        let rep_format = tracks
            .first()
            .map(|t| t.format.as_str())
            .unwrap_or("AUDIO");
        let format_badge = build_album_format_badge(rep_format, rep_sample_rate, rep_bit_depth);
        let total_duration_secs = sum_finite_track_durations(&tracks);

        // If no disk/existing cover exists and probe_audio_file didn't yield an embedded picture yet,
        // inspect distinct track files via `extract_audio_cover` as a final embedded fallback —
        // skipping files whose incremental probe cache already verified no embedded cover exists.
        if need_embedded_cover && embedded_cover_candidate.is_none() {
            let mut checked_paths = HashSet::new();
            for track in &tracks {
                if crate::audio::sacd_iso::parse_sacd_track_uri(track.cue_path.as_deref())
                    .is_some()
                {
                    continue;
                }
                let p = Path::new(&track.file_path);
                let known_sig = file_meta_sigs
                    .get(p)
                    .map(|s| (s.size_bytes, s.modified_at));
                let norm_key = if known_sig.is_some() {
                    resolve_walked_path_key(p, root_canon_prefixes)
                } else {
                    normalize_path_key(p)
                };
                if !checked_paths.insert(norm_key.clone()) {
                    continue;
                }
                let size_mtime = known_sig.or_else(|| file_size_and_mtime(p));
                let already_known_no_cover = size_mtime
                    .and_then(|(sz, mt)| {
                        persistent_cache.get(&norm_key).and_then(|(csz, cmt, json)| {
                            if *csz == sz && *cmt == mt {
                                serde_json::from_str::<CachedProbeMeta>(json)
                                    .ok()
                                    .map(|m| m.has_embedded_cover == Some(false))
                            } else {
                                None
                            }
                        })
                    })
                    .unwrap_or(false);
                if already_known_no_cover {
                    continue;
                }
                match extract_audio_cover(p) {
                    Ok(Some(extracted)) => {
                        embedded_cover_candidate = Some(extracted);
                        break;
                    }
                    Ok(None) => {
                        if let Some((sz, mt)) = size_mtime {
                            if let Some((csz, cmt, json)) = persistent_cache.get(&norm_key).cloned()
                            {
                                if csz == sz && cmt == mt {
                                    if let Ok(mut parsed) =
                                        serde_json::from_str::<CachedProbeMeta>(&json)
                                    {
                                        if parsed.has_embedded_cover != Some(false) {
                                            parsed.has_embedded_cover = Some(false);
                                            if let Ok(updated_json) = serde_json::to_string(&parsed)
                                            {
                                                let entry = (sz, mt, updated_json);
                                                persistent_cache
                                                    .insert(norm_key.clone(), entry.clone());
                                                pending_cache_upserts.insert(norm_key, entry);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
        }

        let cover_path = self.resolve_album_cover(
            album_dir,
            &album_id,
            disk_cover.or(existing_valid_cover),
            embedded_cover_candidate,
        );
        let cover_thumb_path =
            crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(cover_path.as_deref());
        let cover_updated_at = cover_path
            .as_deref()
            .map(|p| file_mtime_secs(Path::new(p)))
            .unwrap_or(0);
        for track in &mut tracks {
            track.cover_path = cover_path.clone();
            track.cover_thumb_path = cover_thumb_path.clone();
        }

        let is_favorite = existing_album.as_ref().map(|a| a.is_favorite).unwrap_or(false);
        let added_at = existing_album
            .as_ref()
            .map(|a| a.added_at)
            .unwrap_or_else(|| Utc::now().timestamp());

        let aggregated_composer = aggregate_track_composers(&tracks)
            .or(inferred_composer)
            .or_else(|| {
                existing_album
                    .as_ref()
                    .map(|a| a.composer.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let album_label = inferred_label
            .or_else(|| {
                existing_album
                    .as_ref()
                    .map(|a| a.label.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let album_catalog_no = inferred_catalog_no
            .or_else(|| {
                existing_album
                    .as_ref()
                    .map(|a| a.catalog_no.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let album_release_year = inferred_release_year
            .or_else(|| {
                existing_album
                    .as_ref()
                    .map(|a| a.release_year)
                    .filter(|&y| y > 0)
            })
            .unwrap_or(0);

        let album = LocalAlbum {
            id: album_id.clone(),
            title: album_title,
            artist: album_artist,
            format_badge,
            sample_rate: rep_sample_rate,
            bit_depth: rep_bit_depth,
            cover_path,
            cover_thumb_path,
            cover_updated_at,
            folder_path: folder_str,
            track_count: tracks.len() as u32,
            total_duration_secs,
            is_favorite,
            added_at,
            composer: aggregated_composer,
            label: album_label,
            catalog_no: album_catalog_no,
            release_year: album_release_year,
            official_dr: existing_album.as_ref().map(|a| a.official_dr).unwrap_or(0),
        };

        self.db.upsert_local_album(&album)?;
        self.db.replace_album_tracks(&album_id, &tracks)?;
        Ok(Some(album))
    }

    fn resolve_album_cover(
        &self,
        album_dir: &Path,
        album_id: &str,
        disk_cover: Option<PathBuf>,
        embedded_cover: Option<(Vec<u8>, &'static str)>,
    ) -> Option<String> {
        if let Some(local_img) = disk_cover {
            return Some(local_img.to_string_lossy().into_owned());
        }

        if let Some((bytes, ext)) = embedded_cover {
            let normalized_ext = match ext {
                "png" => "png",
                "webp" => "webp",
                _ => "jpg",
            };
            // Step 4: Prefer writing `<folder>/cover.<ext>`, falling back to app cover cache if read-only.
            let folder_dest = album_dir.join(format!("cover.{normalized_ext}"));
            if write_file_atomic(&folder_dest, &bytes).is_ok() {
                return Some(folder_dest.to_string_lossy().into_owned());
            }

            if fs::create_dir_all(&self.covers_dir).is_ok() {
                let cache_dest = self.covers_dir.join(format!("{album_id}.{normalized_ext}"));
                if write_file_atomic(&cache_dest, &bytes).is_ok() {
                    return Some(cache_dest.to_string_lossy().into_owned());
                }
            }
        }

        None
    }

    /// Update a local album's title/artist, optionally rename its folder on disk (rebasing all
    /// track/CUE/cover paths cleanly without allowing collisions), and optionally update embedded
    /// album/artist tags on each track file via `crate::dap::tags`.
    pub fn update_album_meta(&self, req: UpdateLocalAlbumMetaRequest) -> AppResult<LocalAlbum> {
        let title = decode_html_entities(req.title.trim()).trim().to_string();
        let artist = decode_html_entities(req.artist.trim()).trim().to_string();
        if title.is_empty() {
            return Err(AppError::InvalidInput("专辑名称不能为空".to_string()));
        }
        if artist.is_empty() {
            return Err(AppError::InvalidInput("艺人名称不能为空".to_string()));
        }

        let album = self
            .db
            .get_local_album(&req.album_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {}", req.album_id)))?;
        let tracks = self.db.get_album_tracks(&req.album_id)?;

        let old_folder = PathBuf::from(&album.folder_path);
        let mut did_rename: Option<(PathBuf, PathBuf)> = None;
        let mut new_folder_path: Option<String> = None;
        let mut new_cover_path: Option<String> = None;
        let mut track_path_updates: Vec<(String, String, Option<String>)> = Vec::new();

        if req.rename_folder {
            if !old_folder.is_dir() {
                return Err(AppError::NotFound(format!(
                    "专辑目录不存在，无法重命名: {}",
                    old_folder.display()
                )));
            }

            let settings = self.db.get_settings().unwrap_or_default();
            let other_album_folders: Vec<PathBuf> = self
                .db
                .list_all_album_folders()?
                .into_iter()
                .filter(|(id, _)| id != &album.id)
                .map(|(_, folder)| PathBuf::from(folder))
                .collect();
            if is_protected_directory(&old_folder, &settings, &other_album_folders) {
                return Err(AppError::SecurityViolation(
                    "当前专辑位于曲库根目录或受保护目录，不允许直接重命名文件夹".to_string(),
                ));
            }

            let parent = old_folder.parent().ok_or_else(|| {
                AppError::InvalidInput(format!("无法确定专辑父目录: {}", old_folder.display()))
            })?;

            let raw_name = req
                .new_folder_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| decode_html_entities(s))
                .unwrap_or_else(|| format!("{artist} - {title}"));
            let safe_name = crate::pipeline::extractor::sanitize_windows_filename(&raw_name);
            let target_folder = parent.join(&safe_name);

            let same_dir_ci =
                normalize_path_key(&old_folder) == normalize_path_key(&target_folder);
            let exact_same = old_folder.as_os_str() == target_folder.as_os_str();

            if !same_dir_ci && target_folder.exists() {
                return Err(AppError::InvalidInput(format!(
                    "目标文件夹已存在，拒绝覆盖重命名: {}",
                    target_folder.display()
                )));
            }

            if !exact_same {
                rename_dir_retry(&old_folder, &target_folder)?;
                did_rename = Some((old_folder.clone(), target_folder.clone()));
                new_folder_path = Some(target_folder.to_string_lossy().into_owned());

                for t in &tracks {
                    let rebased_file = rebase_path_prefix(&t.file_path, &old_folder, &target_folder);
                    let rebased_cue = t.cue_path.as_deref().map(|cp| {
                        if crate::audio::sacd_iso::parse_sacd_track_uri(Some(cp)).is_some() {
                            cp.to_string()
                        } else {
                            rebase_path_prefix(cp, &old_folder, &target_folder)
                        }
                    });
                    track_path_updates.push((t.id.clone(), rebased_file, rebased_cue));
                }

                if let Some(ref cp) = album.cover_path {
                    let rebased_cover = rebase_path_prefix(cp, &old_folder, &target_folder);
                    new_cover_path = Some(rebased_cover);
                }
            }
        }

        if req.update_embedded_tags {
            let mut patch = AudioTagPatch::default();
            patch.artist = Some(artist.clone());
            patch.album = Some(title.clone());

            let effective_paths: Vec<String> = if !track_path_updates.is_empty() {
                track_path_updates.iter().map(|(_, fp, _)| fp.clone()).collect()
            } else {
                tracks.iter().map(|t| t.file_path.clone()).collect()
            };

            let mut seen_files = HashSet::new();
            for fp in effective_paths {
                let p = Path::new(&fp);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                {
                    continue;
                }
                if !p.is_file() || !seen_files.insert(normalize_path_key(p)) {
                    continue;
                }
                if let Err(err) = write_audio_tags(p, &patch) {
                    warn!("Non-fatal failure updating embedded tags for {}: {err}", p.display());
                }
            }
        }

        let updated = match self.db.update_local_album_meta_and_folder(
            &album.id,
            &title,
            &artist,
            new_folder_path.as_deref(),
            new_cover_path.as_deref(),
            &track_path_updates,
        ) {
            Ok(updated) => updated,
            Err(err) => {
                if let Some((ref old_dir, ref new_dir)) = did_rename {
                    let _ = rename_dir_retry(new_dir, old_dir);
                }
                return Err(err);
            }
        };

        if req.composer.is_some()
            || req.label.is_some()
            || req.catalog_no.is_some()
            || req.release_year.is_some()
        {
            let clean_composer = req
                .composer
                .as_deref()
                .map(|s| decode_html_entities(s).trim().to_string());
            let clean_label = req
                .label
                .as_deref()
                .map(|s| decode_html_entities(s).trim().to_string());
            let clean_catalog_no = req
                .catalog_no
                .as_deref()
                .map(|s| decode_html_entities(s).trim().to_string());
            return self.db.update_local_album_classical_fields_opt(
                &album.id,
                clean_composer.as_deref(),
                clean_label.as_deref(),
                clean_catalog_no.as_deref(),
                req.release_year,
            );
        }

        Ok(updated)
    }

    // ========================================================================
    // Library Query, Favorites & Playlist CRUD APIs
    // ========================================================================

    /// List local albums with a combined `filter` (`"all"`, `"favorites"`, `"hires"`, `"flac"`,
    /// `"wav"`, `"dsd"`, ...) and optional search `query`.
    pub fn list_albums(
        &self,
        filter: Option<&str>,
        query: Option<&str>,
    ) -> AppResult<Vec<LocalAlbum>> {
        let norm = filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let (fmt_filter, fav_only) = match norm.as_deref() {
            Some("favorites") | Some("favorite") => (None, true),
            Some(other) => (Some(other), false),
            None => (None, false),
        };
        self.list_albums_filtered(fmt_filter, query, fav_only)
    }

    /// List local albums with separate `format_filter`, `query`, and `favorites_only` flags
    /// (matches `library_list_albums` IPC command directly).
    pub fn list_albums_filtered(
        &self,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
    ) -> AppResult<Vec<LocalAlbum>> {
        let norm_fmt = format_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");

        if matches!(norm_fmt.as_deref(), Some("hires") | Some("hi-res")) {
            let all = self.db.list_local_albums(None, query, favorites_only)?;
            return Ok(all
                .into_iter()
                .filter(|a| {
                    let b = a.format_badge.to_ascii_uppercase();
                    b.contains("DSD") || a.sample_rate >= 88_200 || a.bit_depth >= 24
                })
                .collect());
        }

        self.db
            .list_local_albums(norm_fmt.as_deref(), query, favorites_only)
    }

    pub fn get_album_tracks(&self, album_id: &str) -> AppResult<Vec<LocalTrack>> {
        self.db.get_album_tracks(album_id)
    }

    pub fn get_track(&self, track_id: &str) -> AppResult<Option<LocalTrack>> {
        self.db.get_local_track(track_id)
    }

    pub fn list_favorite_tracks(&self) -> AppResult<Vec<LocalTrack>> {
        self.db.list_favorite_tracks()
    }

    pub fn toggle_album_favorite(&self, album_id: &str) -> AppResult<bool> {
        self.db.toggle_album_favorite(album_id)
    }

    pub fn toggle_track_favorite(&self, track_id: &str) -> AppResult<bool> {
        self.db.toggle_track_favorite(track_id)
    }

    pub fn list_playlists(&self) -> AppResult<Vec<Playlist>> {
        self.db.list_playlists()
    }

    pub fn create_playlist(&self, name: &str) -> AppResult<Playlist> {
        self.db.create_playlist(name)
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> AppResult<()> {
        self.db.delete_playlist(playlist_id)
    }

    pub fn add_to_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        self.db.add_to_playlist(playlist_id, track_id)
    }

    pub fn remove_from_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        self.db.remove_from_playlist(playlist_id, track_id)
    }

    pub fn get_playlist_tracks(&self, playlist_id: &str) -> AppResult<Vec<LocalTrack>> {
        self.db.get_playlist_tracks(playlist_id)
    }

    // ========================================================================
    // Physical Folder Browsing & Recursive Folder Playback
    // ========================================================================

    /// Browse physical music library folders starting from configured library roots
    /// (`folder_path` is `None`/empty) or drilling into a specific directory (`Some(dir)`).
    pub fn browse_folders(&self, folder_path: Option<&str>) -> AppResult<LibraryFolderBrowseResult> {
        let settings = self.db.get_settings().unwrap_or_default();
        let albums = self.db.list_local_albums(None, None, false)?;
        let all_tracks = self.db.list_all_local_tracks(None, None)?;

        let mut canon_cache: HashMap<String, PathBuf> = HashMap::new();
        let mut album_cover_by_key: HashMap<String, String> = HashMap::new();
        let mut album_entries: Vec<(String, PathBuf, Option<String>)> =
            Vec::with_capacity(albums.len());

        for alb in &albums {
            let trimmed = alb.folder_path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canon = cached_canonical_display(Path::new(trimmed), &mut canon_cache);
            let key = normalize_path_key(&canon);
            let valid_cover = alb
                .cover_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref cov) = valid_cover {
                album_cover_by_key.entry(key.clone()).or_insert_with(|| cov.clone());
            }
            album_entries.push((key, canon, valid_cover));
        }

        let mut track_entries: Vec<(PathBuf, &LocalTrack)> = Vec::with_capacity(all_tracks.len());
        for track in &all_tracks {
            if let Some(parent) = Path::new(&track.file_path).parent() {
                let canon_parent = cached_canonical_display(parent, &mut canon_cache);
                track_entries.push((canon_parent, track));
            }
        }

        let root_entries = gather_library_roots(
            &settings,
            &album_entries,
            &track_entries,
            &mut canon_cache,
        );
        let roots: Vec<String> = root_entries.iter().map(|(_, _, disp)| disp.clone()).collect();
        let root_keys: Vec<String> = root_entries.iter().map(|(k, _, _)| k.clone()).collect();

        let requested = folder_path.map(str::trim).filter(|s| !s.is_empty());

        // Case A: Top-level library roots overview
        let Some(dir_str) = requested else {
            let mut folders = Vec::with_capacity(root_entries.len());
            for (root_key, root_canon, root_display) in &root_entries {
                let mut direct_track_count: u32 = 0;
                let mut total_track_count: u32 = 0;
                let mut child_subfolders: HashSet<String> = HashSet::new();
                let mut format_counts: HashMap<String, u32> = HashMap::new();
                let mut max_sr: u32 = 0;
                let mut max_bd: u16 = 0;
                let mut cover_path: Option<String> = album_cover_by_key.get(root_key).cloned();

                for (track_parent, track) in &track_entries {
                    let Some(rel) = relative_segments_between(root_canon, track_parent) else {
                        continue;
                    };
                    total_track_count = total_track_count.saturating_add(1);
                    if rel.is_empty() {
                        direct_track_count = direct_track_count.saturating_add(1);
                    } else if let Some(first_seg) = rel.first() {
                        child_subfolders.insert(folder_segment_key(first_seg));
                    }
                    tally_track_format(track, &mut format_counts, &mut max_sr, &mut max_bd);
                    if cover_path.is_none() {
                        cover_path = track
                            .cover_path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                    }
                }

                if cover_path.is_none() {
                    cover_path = find_descendant_album_cover(root_key, &album_entries);
                }

                // Merge immediate unindexed subdirectories on disk containing audio
                if root_canon.is_dir() {
                    if let Ok(rd) = fs::read_dir(root_canon) {
                        for entry in rd.flatten() {
                            let Ok(ft) = entry.file_type() else {
                                continue;
                            };
                            if !ft.is_dir() || ft.is_symlink() {
                                continue;
                            }
                            let sub_path = entry.path();
                            let Some(sub_name) = sub_path.file_name().and_then(|n| n.to_str())
                            else {
                                continue;
                            };
                            if is_junk_directory_name(sub_name) {
                                continue;
                            }
                            let sub_seg_key = folder_segment_key(sub_name);
                            if child_subfolders.contains(&sub_seg_key) {
                                continue;
                            }
                            if let Some(disk_stats) = inspect_unindexed_disk_folder(&sub_path) {
                                child_subfolders.insert(sub_seg_key);
                                total_track_count =
                                    total_track_count.saturating_add(disk_stats.total_track_count);
                                for (fmt, cnt) in disk_stats.formats {
                                    *format_counts.entry(fmt).or_insert(0) += cnt;
                                }
                                if cover_path.is_none() {
                                    cover_path = disk_stats.cover_path;
                                }
                            }
                        }
                    }

                    if direct_track_count == 0 {
                        let (unindexed_direct, unindexed_fmts) =
                            count_direct_audio_files(root_canon);
                        if unindexed_direct > 0 {
                            direct_track_count = unindexed_direct;
                            total_track_count = total_track_count.saturating_add(unindexed_direct);
                            for (fmt, cnt) in unindexed_fmts {
                                *format_counts.entry(fmt).or_insert(0) += cnt;
                            }
                        }
                    }

                    if cover_path.is_none() {
                        cover_path =
                            find_folder_cover(root_canon).map(|p| normalize_display_path(&p));
                    }
                }

                let cover_thumb_path =
                    crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(
                        cover_path.as_deref(),
                    );
                folders.push(LibraryFolderNode {
                    path: root_display.clone(),
                    name: folder_display_name(root_canon),
                    parent_path: None,
                    is_root: true,
                    subfolder_count: child_subfolders.len() as u32,
                    direct_track_count,
                    total_track_count,
                    format_summary: summarize_folder_formats(&format_counts, max_sr, max_bd),
                    cover_path,
                    cover_thumb_path,
                });
            }

            return Ok(LibraryFolderBrowseResult {
                current_path: None,
                parent_path: None,
                roots,
                folders,
                tracks: Vec::new(),
            });
        };

        // Case B: Drill-down into a specific directory
        let current_canon = cached_canonical_display(Path::new(dir_str), &mut canon_cache);
        let current_key = normalize_path_key(&current_canon);
        let current_display = normalize_display_path(&current_canon);

        let is_at_root = root_keys.iter().any(|rk| rk == &current_key);
        let parent_path = if is_at_root {
            None
        } else {
            current_canon.parent().and_then(|parent| {
                let parent_key = normalize_path_key(parent);
                if root_keys
                    .iter()
                    .any(|rk| is_same_or_ancestor_key(rk, &parent_key))
                {
                    Some(normalize_display_path(parent))
                } else {
                    None
                }
            })
        };

        let mut direct_tracks: Vec<LocalTrack> = Vec::new();
        let mut child_accumulators: HashMap<String, ChildFolderAccumulator> = HashMap::new();

        for (track_parent, track) in &track_entries {
            let Some(rel) = relative_segments_between(&current_canon, track_parent) else {
                continue;
            };
            if rel.is_empty() {
                direct_tracks.push((**track).clone());
                continue;
            }
            let child_name = &rel[0];
            let child_seg_key = folder_segment_key(child_name);
            let child_path = current_canon.join(child_name);
            let child_norm_key = normalize_path_key(&child_path);

            let acc = child_accumulators
                .entry(child_seg_key)
                .or_insert_with(|| ChildFolderAccumulator {
                    path: normalize_display_path(&child_path),
                    canon_path: child_path.clone(),
                    name: child_name.clone(),
                    subfolders: HashSet::new(),
                    direct_track_count: 0,
                    total_track_count: 0,
                    formats: HashMap::new(),
                    max_sample_rate: 0,
                    max_bit_depth: 0,
                    cover_path: album_cover_by_key.get(&child_norm_key).cloned(),
                });

            acc.total_track_count = acc.total_track_count.saturating_add(1);
            if rel.len() == 1 {
                acc.direct_track_count = acc.direct_track_count.saturating_add(1);
            } else if let Some(grandchild) = rel.get(1) {
                acc.subfolders.insert(folder_segment_key(grandchild));
            }
            tally_track_format(
                track,
                &mut acc.formats,
                &mut acc.max_sample_rate,
                &mut acc.max_bit_depth,
            );
            if acc.cover_path.is_none() {
                acc.cover_path = track
                    .cover_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        }

        // Combine actual filesystem subdirectories containing audio (including unindexed folders)
        if current_canon.is_dir() {
            if let Ok(rd) = fs::read_dir(&current_canon) {
                for entry in rd.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if !ft.is_dir() || ft.is_symlink() {
                        continue;
                    }
                    let sub_path = entry.path();
                    let Some(sub_name) = sub_path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if is_junk_directory_name(sub_name) {
                        continue;
                    }
                    let sub_seg_key = folder_segment_key(sub_name);
                    if let Some(existing) = child_accumulators.get_mut(&sub_seg_key) {
                        // Also count any unindexed immediate audio child subfolders inside an indexed directory
                        if let Ok(sub_rd) = fs::read_dir(&sub_path) {
                            for grand_entry in sub_rd.flatten() {
                                let Ok(gft) = grand_entry.file_type() else {
                                    continue;
                                };
                                if !gft.is_dir() || gft.is_symlink() {
                                    continue;
                                }
                                let gpath = grand_entry.path();
                                let Some(gname) = gpath.file_name().and_then(|n| n.to_str()) else {
                                    continue;
                                };
                                if is_junk_directory_name(gname) {
                                    continue;
                                }
                                let gkey = folder_segment_key(gname);
                                if existing.subfolders.contains(&gkey) {
                                    continue;
                                }
                                if let Some(gstats) = inspect_unindexed_disk_folder(&gpath) {
                                    existing.subfolders.insert(gkey);
                                    existing.total_track_count = existing
                                        .total_track_count
                                        .saturating_add(gstats.total_track_count);
                                    for (fmt, cnt) in gstats.formats {
                                        *existing.formats.entry(fmt).or_insert(0) += cnt;
                                    }
                                    if existing.cover_path.is_none() {
                                        existing.cover_path = gstats.cover_path;
                                    }
                                }
                            }
                        }
                    } else if let Some(disk_stats) = inspect_unindexed_disk_folder(&sub_path) {
                        let sub_canon = cached_canonical_display(&sub_path, &mut canon_cache);
                        child_accumulators.insert(
                            sub_seg_key,
                            ChildFolderAccumulator {
                                path: normalize_display_path(&sub_canon),
                                canon_path: sub_canon,
                                name: sub_name.to_string(),
                                subfolders: disk_stats.subfolders,
                                direct_track_count: disk_stats.direct_track_count,
                                total_track_count: disk_stats.total_track_count,
                                formats: disk_stats.formats,
                                max_sample_rate: 0,
                                max_bit_depth: 0,
                                cover_path: disk_stats.cover_path,
                            },
                        );
                    }
                }
            }

            if direct_tracks.is_empty() {
                direct_tracks = probe_direct_audio_tracks_in_dir(&current_canon);
            }
        }

        let mut folders: Vec<LibraryFolderNode> = child_accumulators
            .into_values()
            .map(|mut acc| {
                if acc.cover_path.is_none() {
                    let ckey = normalize_path_key(&acc.canon_path);
                    acc.cover_path = find_descendant_album_cover(&ckey, &album_entries).or_else(
                        || {
                            if acc.canon_path.is_dir() {
                                find_folder_cover(&acc.canon_path)
                                    .map(|p| normalize_display_path(&p))
                            } else {
                                None
                            }
                        },
                    );
                }
                let cover_thumb_path =
                    crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(
                        acc.cover_path.as_deref(),
                    );
                LibraryFolderNode {
                    path: acc.path,
                    name: acc.name,
                    parent_path: Some(current_display.clone()),
                    is_root: false,
                    subfolder_count: acc.subfolders.len() as u32,
                    direct_track_count: acc.direct_track_count,
                    total_track_count: acc.total_track_count,
                    format_summary: summarize_folder_formats(
                        &acc.formats,
                        acc.max_sample_rate,
                        acc.max_bit_depth,
                    ),
                    cover_path: acc.cover_path,
                    cover_thumb_path,
                }
            })
            .collect();

        folders.sort_by(|a, b| {
            natural_folder_cmp(&a.name, &b.name).then_with(|| a.path.cmp(&b.path))
        });

        direct_tracks.sort_by(|a, b| {
            a.disc_no
                .cmp(&b.disc_no)
                .then_with(|| a.track_no.cmp(&b.track_no))
                .then_with(|| {
                    lexical_normalize_path_key(Path::new(&a.file_path))
                        .cmp(&lexical_normalize_path_key(Path::new(&b.file_path)))
                })
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(LibraryFolderBrowseResult {
            current_path: Some(current_display),
            parent_path,
            roots,
            folders,
            tracks: direct_tracks,
        })
    }

    /// Collect all playable tracks recursively under `folder_path` from the local SQLite index
    /// (case-insensitive normalized Windows prefix match), falling back to probing audio files
    /// directly via `probe_audio_file` if the directory has not yet been indexed.
    pub fn collect_folder_playable_tracks(&self, folder_path: &str) -> AppResult<Vec<LocalTrack>> {
        let trimmed = folder_path.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("目录路径不能为空".to_string()));
        }

        let target_path = Path::new(trimmed);
        let target_key = normalize_path_key(target_path);

        let all_tracks = self.db.list_all_local_tracks(None, None)?;
        let mut parent_key_cache: HashMap<String, String> = HashMap::new();
        let mut matched: Vec<LocalTrack> = Vec::new();

        for track in all_tracks {
            let Some(parent) = Path::new(&track.file_path).parent() else {
                continue;
            };
            let raw_parent = parent.to_string_lossy().into_owned();
            let parent_key = parent_key_cache
                .entry(raw_parent)
                .or_insert_with(|| normalize_path_key(parent));
            if is_same_or_ancestor_key(&target_key, parent_key.as_str()) {
                matched.push(track);
            }
        }

        if matched.is_empty() {
            if !target_path.is_dir() {
                return Err(AppError::NotFound(format!("目录不存在: {trimmed}")));
            }
            matched = probe_recursive_audio_tracks_in_dir(target_path);
        }

        matched.sort_by(|a, b| {
            let fa = lexical_normalize_path_key(
                Path::new(&a.file_path)
                    .parent()
                    .unwrap_or_else(|| Path::new("")),
            );
            let fb = lexical_normalize_path_key(
                Path::new(&b.file_path)
                    .parent()
                    .unwrap_or_else(|| Path::new("")),
            );
            fa.cmp(&fb)
                .then_with(|| a.disc_no.cmp(&b.disc_no))
                .then_with(|| a.track_no.cmp(&b.track_no))
                .then_with(|| {
                    lexical_normalize_path_key(Path::new(&a.file_path))
                        .cmp(&lexical_normalize_path_key(Path::new(&b.file_path)))
                })
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(matched)
    }

    // ========================================================================
    // Safe Permanent Library Deletion (Albums & Tracks)
    // ========================================================================

    fn cleanup_album_cover_cache(&self, album_id: &str, cover_path: Option<&str>) {
        if self.covers_dir.is_dir() {
            let prefix = format!("{album_id}.");
            if let Ok(entries) = fs::read_dir(&self.covers_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if !p.is_file() {
                        continue;
                    }
                    let matches_id = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with(&prefix))
                        .unwrap_or(false)
                        || p.file_stem()
                            .and_then(|s| s.to_str())
                            .map(|s| s == album_id)
                            .unwrap_or(false);
                    if matches_id {
                        let _ = remove_file_retry(&p);
                    }
                }
            }
        }

        if let Some(cp) = cover_path.map(str::trim).filter(|s| !s.is_empty()) {
            let cp_path = Path::new(cp);
            if cp_path.is_file() {
                let covers_key = normalize_path_key(&self.covers_dir);
                let cp_key = normalize_path_key(cp_path);
                if cp_key != covers_key && is_same_or_ancestor_key(&covers_key, &cp_key) {
                    let _ = remove_file_retry(cp_path);
                }
            }
        }
    }

    /// Permanently delete an album from the local library (and optionally from disk).
    /// Releases active `libmpv` handles first and guards protected/shared directories
    /// so `remove_dir_all` can never wipe root or sibling album directories.
    pub fn delete_album(
        &self,
        album_id: &str,
        delete_files: bool,
        audio: Option<&AudioService>,
    ) -> AppResult<LibraryDeleteResult> {
        let album = self
            .db
            .get_local_album(album_id)?
            .ok_or_else(|| AppError::NotFound(format!("Local album '{album_id}' not found")))?;
        let tracks = self.db.get_album_tracks(album_id)?;

        let settings = self.db.get_settings().unwrap_or_default();
        let other_album_folders: Vec<PathBuf> = self
            .db
            .list_all_album_folders()?
            .into_iter()
            .filter(|(id, _)| id != album_id)
            .map(|(_, folder)| PathBuf::from(folder))
            .collect();

        let album_dir = Path::new(&album.folder_path);
        let protected_dir = is_protected_directory(album_dir, &settings, &other_album_folders);

        let mut target_paths: Vec<PathBuf> = Vec::with_capacity(tracks.len() + 1);
        if !protected_dir {
            target_paths.push(album_dir.to_path_buf());
        }
        for track in &tracks {
            if !track.file_path.trim().is_empty() {
                target_paths.push(PathBuf::from(&track.file_path));
            }
            if let Some(cue) = track.cue_path.as_deref().filter(|s| {
                !s.trim().is_empty()
                    && crate::audio::sacd_iso::parse_sacd_track_uri(Some(s)).is_none()
            }) {
                target_paths.push(PathBuf::from(cue));
            }
        }

        if let Some(aud) = audio {
            aud.release_for_library_delete(Some(album_id), None, &target_paths);
        }

        let mut files_deleted: u32 = 0;
        let mut folder_removed = false;

        if delete_files {
            if !protected_dir {
                if album_dir.is_dir() {
                    let counted: u32 = WalkDir::new(album_dir)
                        .follow_links(false)
                        .into_iter()
                        .flatten()
                        .filter(|e| e.file_type().is_file())
                        .count()
                        .min(u32::MAX as usize) as u32;
                    remove_dir_all_retry(album_dir)?;
                    folder_removed = true;
                    files_deleted = counted.max(1);

                    if is_disc_subfolder(album_dir) {
                        if let Some(parent) = album_dir.parent() {
                            if parent.is_dir()
                                && !is_protected_directory(parent, &settings, &other_album_folders)
                                && is_dir_empty(parent)
                            {
                                let _ = fs::remove_dir(parent);
                            }
                        }
                    }
                }
            } else {
                // Protected/shared directory — NEVER `remove_dir_all`, delete ONLY this album's files.
                let mut seen_keys: HashSet<String> = HashSet::new();
                let mut files_to_delete: Vec<PathBuf> = Vec::new();
                for track in &tracks {
                    if !track.file_path.trim().is_empty() {
                        let p = PathBuf::from(&track.file_path);
                        let key = normalize_path_key(&p);
                        if seen_keys.insert(key) {
                            files_to_delete.push(p);
                        }
                    }
                    if let Some(cue) = track.cue_path.as_deref().filter(|s| {
                        !s.trim().is_empty()
                            && crate::audio::sacd_iso::parse_sacd_track_uri(Some(s)).is_none()
                    }) {
                        let p = PathBuf::from(cue);
                        let key = normalize_path_key(&p);
                        if seen_keys.insert(key) {
                            files_to_delete.push(p);
                        }
                    }
                }

                for file_path in files_to_delete {
                    if remove_file_retry(&file_path)? {
                        files_deleted = files_deleted.saturating_add(1);
                    }
                }
            }
        }

        self.cleanup_album_cover_cache(album_id, album.cover_path.as_deref());
        self.db.delete_local_album(album_id)?;

        Ok(LibraryDeleteResult {
            deleted_album_id: Some(album_id.to_string()),
            deleted_track_id: None,
            album_removed: true,
            files_deleted,
            folder_removed,
            shared_cue_preserved: false,
        })
    }

    /// Permanently delete a single track from the local library (and optionally its disk file).
    /// Automatically preserves monolithic CUE audio targets when sibling virtual tracks remain.
    pub fn delete_track(
        &self,
        track_id: &str,
        delete_files: bool,
        audio: Option<&AudioService>,
    ) -> AppResult<LibraryDeleteResult> {
        let track = self
            .db
            .get_local_track(track_id)?
            .ok_or_else(|| AppError::NotFound(format!("Local track '{track_id}' not found")))?;
        let album_opt = self.db.get_local_album(&track.album_id)?;
        let siblings = self.db.get_album_tracks(&track.album_id)?;

        let track_file_key = normalize_path_key(Path::new(&track.file_path));
        let file_shared_by_siblings = siblings.iter().any(|s| {
            s.id != track.id && normalize_path_key(Path::new(&s.file_path)) == track_file_key
        });

        let cue_shared_by_siblings = track.cue_path.as_deref().is_some_and(|cp| {
            let cue_key = normalize_path_key(Path::new(cp));
            siblings.iter().any(|s| {
                s.id != track.id
                    && s.cue_path
                        .as_deref()
                        .is_some_and(|scp| normalize_path_key(Path::new(scp)) == cue_key)
            })
        });

        if let Some(aud) = audio {
            let target_paths = if delete_files && !file_shared_by_siblings {
                vec![PathBuf::from(&track.file_path)]
            } else {
                Vec::new()
            };
            aud.release_for_library_delete(None, Some(track_id), &target_paths);
        }

        let mut files_deleted: u32 = 0;
        let mut folder_removed = false;
        let mut shared_cue_preserved = false;

        if delete_files {
            if file_shared_by_siblings {
                shared_cue_preserved = true;
            } else {
                if remove_file_retry(Path::new(&track.file_path))? {
                    files_deleted = files_deleted.saturating_add(1);
                }
                if let Some(cp) = track.cue_path.as_deref().filter(|s| {
                    !s.trim().is_empty()
                        && crate::audio::sacd_iso::parse_sacd_track_uri(Some(s)).is_none()
                }) {
                    if !cue_shared_by_siblings && remove_file_retry(Path::new(cp))? {
                        files_deleted = files_deleted.saturating_add(1);
                    }
                }
            }
        }

        let album_removed = self
            .db
            .delete_local_track(track_id)?
            .map(|(_, removed)| removed)
            .unwrap_or(false);

        if album_removed {
            self.cleanup_album_cover_cache(
                &track.album_id,
                album_opt.as_ref().and_then(|a| a.cover_path.as_deref()),
            );

            if delete_files {
                if let Some(album) = album_opt.as_ref() {
                    let settings = self.db.get_settings().unwrap_or_default();
                    let other_album_folders: Vec<PathBuf> = self
                        .db
                        .list_all_album_folders()?
                        .into_iter()
                        .filter(|(id, _)| id != &album.id)
                        .map(|(_, folder)| PathBuf::from(folder))
                        .collect();
                    let album_dir = Path::new(&album.folder_path);
                    if album_dir.is_dir()
                        && !is_protected_directory(album_dir, &settings, &other_album_folders)
                        && !dir_contains_supported_audio(album_dir)
                    {
                        remove_dir_all_retry(album_dir)?;
                        folder_removed = true;

                        if is_disc_subfolder(album_dir) {
                            if let Some(parent) = album_dir.parent() {
                                if parent.is_dir()
                                    && !is_protected_directory(
                                        parent,
                                        &settings,
                                        &other_album_folders,
                                    )
                                    && is_dir_empty(parent)
                                {
                                    let _ = fs::remove_dir(parent);
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(LibraryDeleteResult {
            deleted_album_id: if album_removed {
                Some(track.album_id)
            } else {
                None
            },
            deleted_track_id: Some(track_id.to_string()),
            album_removed,
            files_deleted,
            folder_removed,
            shared_cue_preserved,
        })
    }
}

// ============================================================================
// Folder Browsing Helpers
// ============================================================================

struct ChildFolderAccumulator {
    path: String,
    canon_path: PathBuf,
    name: String,
    subfolders: HashSet<String>,
    direct_track_count: u32,
    total_track_count: u32,
    formats: HashMap<String, u32>,
    max_sample_rate: u32,
    max_bit_depth: u16,
    cover_path: Option<String>,
}

struct UnindexedFolderStats {
    subfolders: HashSet<String>,
    direct_track_count: u32,
    total_track_count: u32,
    formats: HashMap<String, u32>,
    cover_path: Option<String>,
}

fn strip_verbatim_pathbuf(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest
            .as_bytes()
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"UNC\\"))
        {
            if let Some(unc_tail) = rest.get(4..) {
                return PathBuf::from(format!(r"\\{unc_tail}"));
            }
        }
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn normalize_display_path(path: &Path) -> String {
    let cleaned = strip_verbatim_pathbuf(path);
    let raw = cleaned.to_string_lossy();
    if raw.len() > 3 && (raw.ends_with('\\') || raw.ends_with('/')) {
        raw.trim_end_matches(['\\', '/']).to_string()
    } else {
        raw.into_owned()
    }
}

fn cached_canonical_display(path: &Path, cache: &mut HashMap<String, PathBuf>) -> PathBuf {
    let raw_key = path.to_string_lossy().into_owned();
    if let Some(hit) = cache.get(&raw_key) {
        return hit.clone();
    }
    let resolved = fs::canonicalize(path)
        .map(|p| strip_verbatim_pathbuf(&p))
        .unwrap_or_else(|_| strip_verbatim_pathbuf(path));
    cache.insert(raw_key, resolved.clone());
    resolved
}

fn folder_segment_key(seg: &str) -> String {
    if cfg!(target_os = "windows") {
        seg.to_lowercase()
    } else {
        seg.to_string()
    }
}

fn folder_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| normalize_display_path(path))
}

fn split_normalized_components(path: &Path) -> (Option<String>, bool, Vec<String>) {
    use std::path::Component;

    let cleaned = strip_verbatim_pathbuf(path);
    let mut prefix: Option<String> = None;
    let mut has_root = false;
    let mut normals: Vec<String> = Vec::new();

    for comp in cleaned.components() {
        match comp {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy().into_owned();
                prefix = Some(if cfg!(target_os = "windows") {
                    s.to_ascii_lowercase()
                } else {
                    s
                });
            }
            Component::RootDir => {
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                normals.pop();
            }
            Component::Normal(seg) => {
                normals.push(seg.to_string_lossy().into_owned());
            }
        }
    }

    (prefix, has_root, normals)
}

/// If `descendant` equals or lies inside `ancestor`, returns the remaining original-cased
/// relative path segments (`Vec::new()` when equal). Returns `None` otherwise.
fn relative_segments_between(ancestor: &Path, descendant: &Path) -> Option<Vec<String>> {
    let (anc_prefix, anc_root, anc_normals) = split_normalized_components(ancestor);
    let (desc_prefix, desc_root, desc_normals) = split_normalized_components(descendant);

    if anc_prefix != desc_prefix || anc_root != desc_root || desc_normals.len() < anc_normals.len()
    {
        return None;
    }

    for (a, d) in anc_normals.iter().zip(desc_normals.iter()) {
        let same = if cfg!(target_os = "windows") {
            folder_segment_key(a) == folder_segment_key(d)
        } else {
            a == d
        };
        if !same {
            return None;
        }
    }

    Some(desc_normals[anc_normals.len()..].to_vec())
}

fn is_shallow_system_root(path: &Path) -> bool {
    let (_, _, normals) = split_normalized_components(path);
    normals.len() <= 1
}

fn gather_library_roots(
    settings: &AppSettings,
    album_entries: &[(String, PathBuf, Option<String>)],
    track_entries: &[(PathBuf, &LocalTrack)],
    canon_cache: &mut HashMap<String, PathBuf>,
) -> Vec<(String, PathBuf, String)> {
    let mut roots: Vec<(String, PathBuf, String)> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    let mut configured_raw: Vec<&str> = Vec::new();
    if !settings.default_download_dir.trim().is_empty() {
        configured_raw.push(settings.default_download_dir.trim());
    }
    for extra in &settings.extra_library_dirs {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            configured_raw.push(trimmed);
        }
    }

    let has_indexed_under = |root_key: &str, root_canon: &Path| -> bool {
        album_entries
            .iter()
            .any(|(ak, _, _)| is_same_or_ancestor_key(root_key, ak))
            || track_entries
                .iter()
                .any(|(tp, _)| relative_segments_between(root_canon, tp).is_some())
    };

    for raw in configured_raw {
        let canon = cached_canonical_display(Path::new(raw), canon_cache);
        let key = normalize_path_key(&canon);
        if key.is_empty() || seen_keys.contains(&key) {
            continue;
        }
        if canon.is_dir() || has_indexed_under(&key, &canon) {
            seen_keys.insert(key.clone());
            let disp = normalize_display_path(&canon);
            roots.push((key, canon, disp));
        }
    }

    // Add top parent directories of any indexed albums not yet covered by configured roots
    let mut uncovered_candidates: Vec<(String, PathBuf)> = Vec::new();
    for (alb_key, alb_canon, _) in album_entries {
        if roots
            .iter()
            .any(|(rk, _, _)| is_same_or_ancestor_key(rk, alb_key))
        {
            continue;
        }
        let candidate = alb_canon
            .parent()
            .filter(|p| !is_shallow_system_root(p))
            .map(Path::to_path_buf)
            .unwrap_or_else(|| alb_canon.clone());
        let cand_canon = cached_canonical_display(&candidate, canon_cache);
        let cand_key = normalize_path_key(&cand_canon);
        if !cand_key.is_empty() {
            uncovered_candidates.push((cand_key, cand_canon));
        }
    }

    uncovered_candidates.sort_by(|(ka, _), (kb, _)| ka.len().cmp(&kb.len()).then_with(|| ka.cmp(kb)));
    for (cand_key, cand_canon) in uncovered_candidates {
        if roots
            .iter()
            .any(|(rk, _, _)| is_same_or_ancestor_key(rk, &cand_key))
        {
            continue;
        }
        if seen_keys.insert(cand_key.clone()) {
            let disp = normalize_display_path(&cand_canon);
            roots.push((cand_key, cand_canon, disp));
        }
    }

    roots
}

fn find_descendant_album_cover(
    folder_key: &str,
    album_entries: &[(String, PathBuf, Option<String>)],
) -> Option<String> {
    let mut best: Option<(&str, &str)> = None;
    for (alb_key, _, cov_opt) in album_entries {
        let Some(cov) = cov_opt.as_deref() else {
            continue;
        };
        if !is_same_or_ancestor_key(folder_key, alb_key) {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_key, _)) => alb_key.as_str() < best_key,
        };
        if replace {
            best = Some((alb_key.as_str(), cov));
        }
    }
    best.map(|(_, cov)| cov.to_string())
}

fn canonical_format_label(raw_format: &str) -> String {
    let upper = raw_format.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return "AUDIO".to_string();
    }
    if upper == "AIF" {
        return "AIFF".to_string();
    }
    if upper == "DSF" || upper == "DFF" {
        return "DSD".to_string();
    }
    upper
}

fn tally_track_format(
    track: &LocalTrack,
    counts: &mut HashMap<String, u32>,
    max_sr: &mut u32,
    max_bd: &mut u16,
) {
    let label = canonical_format_label(&track.format);
    *counts.entry(label).or_insert(0) += 1;
    if track.sample_rate > *max_sr {
        *max_sr = track.sample_rate;
    }
    if track.bit_depth > *max_bd {
        *max_bd = track.bit_depth;
    }
}

fn summarize_folder_formats(
    counts: &HashMap<String, u32>,
    max_sr: u32,
    max_bd: u16,
) -> String {
    if counts.is_empty() {
        return String::new();
    }
    if counts.len() == 1 {
        if let Some((fmt, _)) = counts.iter().next() {
            return build_album_format_badge(fmt, max_sr, max_bd);
        }
    }
    let mut ordered: Vec<(&String, &u32)> = counts.iter().collect();
    ordered.sort_by(|(fa, ca), (fb, cb)| cb.cmp(ca).then_with(|| fa.cmp(fb)));
    ordered
        .into_iter()
        .take(3)
        .map(|(fmt, _)| fmt.as_str())
        .collect::<Vec<_>>()
        .join(" / ")
}

fn ext_format_label(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default();
    match ext.as_str() {
        "DSF" | "DFF" => "DSD".to_string(),
        "AIF" => "AIFF".to_string(),
        "ISO" => "SACD".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "AUDIO".to_string(),
    }
}

pub(crate) fn is_valid_audio_dir_entry(
    path: &Path,
    file_type_is_file: bool,
    known_len: Option<u64>,
) -> bool {
    if !file_type_is_file || is_appledouble_sidecar_path(path) || !is_supported_audio_file(path) {
        return false;
    }
    let check_magic = known_len
        .or_else(|| fs::metadata(path).ok().map(|m| m.len()))
        .map(|len| may_have_appledouble_header(path, len, false))
        .unwrap_or(false);
    !(check_magic && has_appledouble_magic(path))
}

#[allow(dead_code)]
pub(crate) fn is_valid_audio_candidate_file(path: &Path) -> bool {
    if is_appledouble_sidecar_path(path) || !is_supported_audio_file(path) {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let check_magic = may_have_appledouble_header(path, meta.len(), false);
    !(check_magic && has_appledouble_magic(path))
}

fn count_direct_audio_files(dir: &Path) -> (u32, HashMap<String, u32>) {
    let mut count = 0u32;
    let mut formats: HashMap<String, u32> = HashMap::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return (0, formats);
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let known_len = entry.metadata().ok().map(|m| m.len());
        if is_valid_audio_dir_entry(&path, true, known_len) {
            count = count.saturating_add(1);
            *formats.entry(ext_format_label(&path)).or_insert(0) += 1;
        }
    }
    (count, formats)
}

fn inspect_unindexed_disk_folder(dir: &Path) -> Option<UnindexedFolderStats> {
    let mut direct_track_count: u32 = 0;
    let mut total_track_count: u32 = 0;
    let mut subfolders: HashSet<String> = HashSet::new();
    let mut formats: HashMap<String, u32> = HashMap::new();

    for entry in WalkDir::new(dir)
        .min_depth(1)
        .max_depth(6)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let Some(name) = e.file_name().to_str() else {
                return true;
            };
            if e.file_type().is_dir() {
                !is_junk_directory_name(name)
            } else {
                !is_junk_filename(name)
            }
        })
        .flatten()
    {
        let is_file = entry.file_type().is_file();
        if !is_file {
            continue;
        }
        let path = entry.path();
        let known_len = entry.metadata().ok().map(|m| m.len());
        if !is_valid_audio_dir_entry(path, is_file, known_len) {
            continue;
        }
        total_track_count = total_track_count.saturating_add(1);
        *formats.entry(ext_format_label(path)).or_insert(0) += 1;
        if entry.depth() == 1 {
            direct_track_count = direct_track_count.saturating_add(1);
        } else if let Ok(rel) = path.strip_prefix(dir) {
            if let Some(std::path::Component::Normal(first)) = rel.components().next() {
                subfolders.insert(folder_segment_key(&first.to_string_lossy()));
            }
        }
    }

    if total_track_count == 0 {
        return None;
    }

    let cover_path = find_folder_cover(dir).map(|p| normalize_display_path(&p));
    Some(UnindexedFolderStats {
        subfolders,
        direct_track_count,
        total_track_count,
        formats,
        cover_path,
    })
}

fn build_probed_local_track(
    audio_path: &Path,
    parent_dir: &Path,
    fallback_track_no: u32,
    folder_cover: Option<&str>,
) -> LocalTrack {
    let audio_meta = probe_audio_file(audio_path, false);
    let (fname_track_no, fname_title) = parse_filename_track_info(audio_path);
    let (folder_artist, _) = parse_folder_album_info(parent_dir);

    let album_id = stable_md5_id(&normalize_path_key(parent_dir));
    let track_id = stable_md5_id(&format!("{}||0", normalize_path_key(audio_path)));

    LocalTrack {
        id: track_id,
        album_id,
        disc_no: audio_meta.disc_no.unwrap_or(1),
        track_no: audio_meta
            .track_no
            .or(fname_track_no)
            .unwrap_or(fallback_track_no),
        title: audio_meta.title.unwrap_or(fname_title),
        artist: audio_meta
            .artist
            .or(folder_artist)
            .unwrap_or_else(|| "Unknown Artist".to_string()),
        file_path: normalize_display_path(audio_path),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: sanitize_finite_nonneg_secs(audio_meta.duration_secs),
        format: audio_meta.format,
        sample_rate: audio_meta.sample_rate,
        bit_depth: audio_meta.bit_depth,
        channels: audio_meta.channels,
        bitrate_kbps: audio_meta.bitrate_kbps,
        is_favorite: false,
        cover_path: folder_cover.map(str::to_string),
        cover_thumb_path: None,
        composer: audio_meta.composer.unwrap_or_default(),
    }
}

fn aggregate_track_composers(tracks: &[LocalTrack]) -> Option<String> {
    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for track in tracks {
        for part in track.composer.split([';', '；']) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_lowercase()) {
                unique.push(trimmed.to_string());
                if unique.len() >= 4 {
                    return Some(unique.join("; "));
                }
            }
        }
    }
    if unique.is_empty() {
        None
    } else {
        Some(unique.join("; "))
    }
}

/// Fast, read-only background backfill for pre-v11.0 local albums that have no classical/label/
/// catalog/year metadata yet. Inspects the first track's file and optional `.cue` sheet on disk
/// (capped cleanly per invocation) and updates ONLY empty fields without overwriting any existing
/// or user-edited values.
pub fn backfill_classical_metadata_from_disk(db: &Database) -> AppResult<u32> {
    const MAX_BACKFILL_ALBUMS: usize = 500;

    let albums = db.list_local_albums(None, None, false)?;
    let mut updated_albums: u32 = 0;
    let mut inspected: usize = 0;

    for album in albums {
        if !album.composer.trim().is_empty()
            || !album.label.trim().is_empty()
            || !album.catalog_no.trim().is_empty()
            || album.release_year > 0
        {
            continue;
        }
        if inspected >= MAX_BACKFILL_ALBUMS {
            break;
        }
        inspected += 1;

        let tracks = db.get_album_tracks(&album.id)?;
        let Some(first_track) = tracks.first() else {
            continue;
        };

        let mut cue_composer: Option<String> = None;
        let mut cue_label: Option<String> = None;
        let mut cue_catalog_no: Option<String> = None;
        let mut cue_release_year: Option<u32> = None;
        let mut cue_track_composers: HashMap<(u32, u32), String> = HashMap::new();

        if let Some(cue_str) = first_track.cue_path.as_deref().filter(|s| {
            !s.trim().is_empty()
                && crate::audio::sacd_iso::parse_sacd_track_uri(Some(s)).is_none()
        }) {
            let cue_path = Path::new(cue_str);
            if cue_path.is_file() {
                if let Ok(raw_bytes) = fs::read(cue_path) {
                    if !(raw_bytes.len() >= 4 && raw_bytes[..4] == APPLEDOUBLE_MAGIC) {
                        let decoded = decode_cue_bytes(&raw_bytes);
                        let cue_dir = cue_path.parent().unwrap_or_else(|| Path::new("."));
                        if let Ok(sheet) = parse_cue_str(&decoded, cue_path, cue_dir) {
                            cue_composer = sheet.composer.as_deref().and_then(clean_classical_tag_value);
                            cue_label = sheet.label.as_deref().and_then(clean_classical_tag_value);
                            cue_catalog_no = sheet
                                .catalog_no
                                .as_deref()
                                .and_then(clean_classical_tag_value);
                            cue_release_year = sheet.release_year;
                            for ct in &sheet.tracks {
                                if let Some(tc) = ct.composer.as_deref().and_then(clean_classical_tag_value) {
                                    cue_track_composers.insert((ct.disc_no, ct.track_no), tc);
                                }
                            }
                        }
                    }
                }
            }
        }

        let first_path = Path::new(&first_track.file_path);
        let is_iso = first_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("iso"));
        let probed_opt = if !is_iso && first_path.is_file() {
            Some(probe_audio_file(first_path, false))
        } else {
            None
        };

        let composer = cue_composer
            .or_else(|| probed_opt.as_ref().and_then(|m| m.composer.clone()))
            .unwrap_or_default();
        let label = cue_label
            .or_else(|| probed_opt.as_ref().and_then(|m| m.label.clone()))
            .unwrap_or_default();
        let catalog_no = cue_catalog_no
            .or_else(|| probed_opt.as_ref().and_then(|m| m.catalog_no.clone()))
            .unwrap_or_default();
        let release_year = cue_release_year
            .or_else(|| probed_opt.as_ref().and_then(|m| m.release_year))
            .unwrap_or(0);

        if !composer.is_empty()
            || !label.is_empty()
            || !catalog_no.is_empty()
            || release_year > 0
        {
            db.update_album_classical_metadata(
                &album.id,
                &composer,
                &label,
                &catalog_no,
                release_year,
            )?;
            updated_albums = updated_albums.saturating_add(1);
        }

        let first_file_key = normalize_path_key(first_path);
        let probed_composer = probed_opt
            .as_ref()
            .and_then(|m| m.composer.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        for (idx, track) in tracks.iter().enumerate() {
            if !track.composer.trim().is_empty() {
                continue;
            }
            if let Some(tc) = cue_track_composers.get(&(track.disc_no, track.track_no)) {
                db.update_track_composer(&track.id, tc)?;
            } else if (idx == 0 || normalize_path_key(Path::new(&track.file_path)) == first_file_key)
                && probed_composer.is_some()
            {
                if let Some(pc) = probed_composer {
                    db.update_track_composer(&track.id, pc)?;
                }
            } else if track.cue_path.is_some() && !composer.is_empty() {
                db.update_track_composer(&track.id, &composer)?;
            }
        }
    }

    Ok(updated_albums)
}

fn probe_direct_audio_tracks_in_dir(dir: &Path) -> Vec<LocalTrack> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| {
            let is_file = e
                .file_type()
                .map(|ft| ft.is_file() && !ft.is_symlink())
                .unwrap_or(false);
            if !is_file {
                return None;
            }
            let path = e.path();
            let known_len = e.metadata().ok().map(|m| m.len());
            if is_valid_audio_dir_entry(&path, is_file, known_len) {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    if files.is_empty() {
        return Vec::new();
    }
    files.sort();
    let cover = find_folder_cover(dir).map(|p| normalize_display_path(&p));
    files
        .iter()
        .enumerate()
        .map(|(idx, p)| build_probed_local_track(p, dir, (idx + 1) as u32, cover.as_deref()))
        .collect()
}

fn probe_recursive_audio_tracks_in_dir(root_dir: &Path) -> Vec<LocalTrack> {
    let mut files: Vec<PathBuf> = WalkDir::new(root_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let Some(name) = e.file_name().to_str() else {
                return true;
            };
            if e.file_type().is_dir() {
                !is_junk_directory_name(name)
            } else {
                !is_junk_filename(name)
            }
        })
        .flatten()
        .filter_map(|e| {
            let is_file = e.file_type().is_file();
            if !is_file {
                return None;
            }
            let known_len = e.metadata().ok().map(|m| m.len());
            if is_valid_audio_dir_entry(e.path(), is_file, known_len) {
                Some(e.into_path())
            } else {
                None
            }
        })
        .collect();
    files.sort();

    let mut cover_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
    let mut per_dir_counter: HashMap<PathBuf, u32> = HashMap::new();
    let mut tracks = Vec::with_capacity(files.len());

    for file_path in files {
        let parent = file_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root_dir.to_path_buf());
        let counter = per_dir_counter.entry(parent.clone()).or_insert(0);
        *counter = counter.saturating_add(1);
        let fallback_no = *counter;

        let cover = cover_cache
            .entry(parent.clone())
            .or_insert_with(|| find_folder_cover(&parent).map(|p| normalize_display_path(&p)))
            .clone();

        tracks.push(build_probed_local_track(
            &file_path,
            &parent,
            fallback_no,
            cover.as_deref(),
        ));
    }

    tracks
}

fn natural_folder_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering as CmpOrd;

    let mut rem_a = a;
    let mut rem_b = b;

    while !rem_a.is_empty() && !rem_b.is_empty() {
        let a_digit = rem_a.as_bytes()[0].is_ascii_digit();
        let b_digit = rem_b.as_bytes()[0].is_ascii_digit();

        if a_digit && b_digit {
            let a_end = rem_a
                .bytes()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(rem_a.len());
            let b_end = rem_b
                .bytes()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(rem_b.len());

            let trim_a = rem_a[..a_end].trim_start_matches('0');
            let trim_b = rem_b[..b_end].trim_start_matches('0');

            let cmp = trim_a
                .len()
                .cmp(&trim_b.len())
                .then_with(|| trim_a.cmp(trim_b));
            if cmp != CmpOrd::Equal {
                return cmp;
            }

            rem_a = &rem_a[a_end..];
            rem_b = &rem_b[b_end..];
        } else {
            let mut chars_a = rem_a.chars();
            let mut chars_b = rem_b.chars();
            let (Some(ca), Some(cb)) = (chars_a.next(), chars_b.next()) else {
                break;
            };

            let cmp = ca.to_lowercase().cmp(cb.to_lowercase());
            if cmp != CmpOrd::Equal {
                return cmp;
            }

            rem_a = chars_a.as_str();
            rem_b = chars_b.as_str();
        }
    }

    rem_b
        .is_empty()
        .cmp(&rem_a.is_empty())
        .then_with(|| a.cmp(b))
}

// ============================================================================
// Helper Functions
// ============================================================================

fn default_covers_dir() -> PathBuf {
    Database::default_data_dir().join("covers")
}

fn normalize_path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut normalized = stripped.replace('\\', "/");
    if normalized.len() > 1 && !(normalized.len() == 3 && normalized.ends_with(":/")) {
        while normalized.ends_with('/') && normalized.len() > 1 {
            normalized.pop();
        }
    }
    if cfg!(target_os = "windows") {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// Fast canonical-root path key computation for `WalkDir` (`follow_links(false)`) descendants.
///
/// Produces byte-for-byte identical keys to `normalize_path_key(path)` while avoiding a per-entry
/// `fs::canonicalize()` syscall when `path` is a normal-component descendant of `raw_root`
/// without Windows 8.3 `'~'` short-name segments.
pub(crate) fn fast_walked_path_key(path: &Path, raw_root: &Path, canon_root_key: &str) -> String {
    if canon_root_key.is_empty() {
        return normalize_path_key(path);
    }
    let Ok(rel) = path.strip_prefix(raw_root) else {
        return normalize_path_key(path);
    };

    let mut out = String::with_capacity(canon_root_key.len() + rel.as_os_str().len() + 1);
    out.push_str(canon_root_key);

    for comp in rel.components() {
        let std::path::Component::Normal(seg) = comp else {
            return normalize_path_key(path);
        };
        let Some(seg_str) = seg.to_str() else {
            return normalize_path_key(path);
        };
        if seg_str.is_empty()
            || seg_str.contains('~')
            || seg_str.contains('\\')
            || seg_str.contains('/')
        {
            return normalize_path_key(path);
        }
        if !out.ends_with('/') {
            out.push('/');
        }
        if cfg!(target_os = "windows") {
            out.push_str(&seg_str.to_ascii_lowercase());
        } else {
            out.push_str(seg_str);
        }
    }

    out
}

fn resolve_walked_path_key(path: &Path, root_canon_prefixes: &[(&Path, String)]) -> String {
    for (raw_root, canon_root_key) in root_canon_prefixes {
        if path.starts_with(raw_root) {
            return fast_walked_path_key(path, raw_root, canon_root_key);
        }
    }
    normalize_path_key(path)
}

fn is_same_or_ancestor_key(ancestor: &str, descendant: &str) -> bool {
    if ancestor == "/" {
        return descendant.starts_with('/');
    }
    let a = ancestor.trim_end_matches('/');
    let d = descendant.trim_end_matches('/');
    if a.is_empty() || d.is_empty() {
        return false;
    }
    a == d || (d.len() > a.len() && d.starts_with(a) && d.as_bytes()[a.len()] == b'/')
}

fn lexical_normalize_path_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut parts: Vec<&str> = Vec::new();
    let unified = stripped.replace('\\', "/");
    let has_leading_slash = unified.starts_with('/');

    for seg in unified.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = parts.last() {
                if !last.ends_with(':') {
                    parts.pop();
                }
            }
        } else {
            parts.push(seg);
        }
    }

    let mut normalized = if has_leading_slash {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    };
    if normalized.len() == 2 && normalized.ends_with(':') {
        normalized.push('/');
    }
    if cfg!(target_os = "windows") {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// Returns `true` if `candidate` MUST NEVER be removed via `remove_dir_all`.
pub fn is_protected_directory(
    candidate: &Path,
    settings: &AppSettings,
    other_album_folders: &[PathBuf],
) -> bool {
    let resolved = fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    if candidate.parent().is_none() || resolved.parent().is_none() {
        return true;
    }

    let cand_key = normalize_path_key(candidate);
    let cand_lex_key = lexical_normalize_path_key(candidate);
    if cand_key.is_empty() {
        return true;
    }

    // 1. Shallow system/root paths (e.g., `C:\`, `C:\Users`, `/`, `/usr`)
    let depth = if cfg!(target_os = "windows") {
        cand_key.split('/').filter(|s| !s.is_empty()).count()
    } else {
        resolved.components().count()
    };
    if depth <= 2 {
        return true;
    }

    // 2. User home directory or direct standard profile directories
    for env_name in ["USERPROFILE", "HOME"] {
        if let Some(home_os) = std::env::var_os(env_name) {
            let home = PathBuf::from(home_os);
            if !home.as_os_str().is_empty() {
                let home_key = normalize_path_key(&home);
                if is_same_or_ancestor_key(&cand_key, &home_key) {
                    return true;
                }
                for sub in ["Desktop", "Music", "Downloads", "Documents"] {
                    let sub_key = normalize_path_key(&home.join(sub));
                    if is_same_or_ancestor_key(&cand_key, &sub_key) {
                        return true;
                    }
                }
            }
        }
    }

    // 3. Configured library root directories (default download dir & extra library dirs)
    if !settings.default_download_dir.trim().is_empty() {
        let default_key = normalize_path_key(Path::new(settings.default_download_dir.trim()));
        if is_same_or_ancestor_key(&cand_key, &default_key) {
            return true;
        }
    }
    for extra in &settings.extra_library_dirs {
        let trimmed = extra.trim();
        if trimmed.is_empty() {
            continue;
        }
        let extra_key = normalize_path_key(Path::new(trimmed));
        if is_same_or_ancestor_key(&cand_key, &extra_key) {
            return true;
        }
    }

    // 4. Other indexed albums in the local library:
    // Fast zero-I/O lexical check across thousands of albums first; only invoke `fs::canonicalize`
    // if a folder either matches lexically or contains symlink/relative/8.3 (`~`) indirection.
    for other in other_album_folders {
        if other.as_os_str().is_empty() {
            continue;
        }
        let other_lex = lexical_normalize_path_key(other);
        if is_same_or_ancestor_key(&cand_lex_key, &other_lex)
            || is_same_or_ancestor_key(&cand_key, &other_lex)
        {
            return true;
        }
        if other_lex.contains('~') {
            let other_canon = normalize_path_key(other);
            if is_same_or_ancestor_key(&cand_key, &other_canon) {
                return true;
            }
        }
    }

    false
}

fn clear_readonly_file(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn clear_readonly_recursive(path: &Path) {
    if fs::symlink_metadata(path).is_err() {
        return;
    }
    if path.is_file() {
        clear_readonly_file(path);
        return;
    }
    for entry in WalkDir::new(path).follow_links(false).into_iter().flatten() {
        clear_readonly_file(entry.path());
    }
}

fn is_retryable_delete_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || err.kind() == std::io::ErrorKind::DirectoryNotEmpty
        || matches!(err.raw_os_error(), Some(32) | Some(33) | Some(5) | Some(145))
}

fn remove_file_retry(path: &Path) -> AppResult<bool> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(false);
    }
    clear_readonly_file(path);
    const MAX_RETRIES: usize = 8;
    for attempt in 0..=MAX_RETRIES {
        match fs::remove_file(path) {
            Ok(()) => return Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) if is_retryable_delete_error(&err) && attempt < MAX_RETRIES => {
                clear_readonly_file(path);
                std::thread::sleep(std::time::Duration::from_millis(
                    45 + (attempt as u64) * 25,
                ));
            }
            Err(err) => {
                return Err(AppError::Io(format!(
                    "无法删除文件 {}: {}",
                    path.display(),
                    err
                )));
            }
        }
    }
    Ok(false)
}

fn remove_dir_all_retry(dir: &Path) -> AppResult<()> {
    if fs::symlink_metadata(dir).is_err() {
        return Ok(());
    }
    clear_readonly_recursive(dir);
    const MAX_RETRIES: usize = 8;
    for attempt in 0..=MAX_RETRIES {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) if is_retryable_delete_error(&err) && attempt < MAX_RETRIES => {
                clear_readonly_recursive(dir);
                std::thread::sleep(std::time::Duration::from_millis(
                    45 + (attempt as u64) * 25,
                ));
            }
            Err(err) => {
                return Err(AppError::Io(format!(
                    "无法删除目录 {}: {}",
                    dir.display(),
                    err
                )));
            }
        }
    }
    Ok(())
}

fn dir_contains_supported_audio(dir: &Path) -> bool {
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !e
                    .file_name()
                    .to_str()
                    .map(is_junk_directory_name)
                    .unwrap_or(false)
        })
        .flatten()
        .any(|e| {
            let is_file = e.file_type().is_file();
            if !is_file {
                return false;
            }
            let known_len = e.metadata().ok().map(|m| m.len());
            is_valid_audio_dir_entry(e.path(), is_file, known_len)
        })
}

fn is_dir_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|mut it| it.next().is_none())
        .unwrap_or(false)
}

fn stable_md5_id(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn file_mtime_secs(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FileMetaSig {
    size_bytes: u64,
    modified_at: i64,
    modified_nanos: u32,
}

type CoverSigEntry = (String, FileMetaSig);

fn file_meta_sig_from_metadata(meta: &fs::Metadata) -> FileMetaSig {
    let size_bytes = meta.len();
    let (modified_at, modified_nanos) = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
        .unwrap_or((0, 0));
    FileMetaSig {
        size_bytes,
        modified_at,
        modified_nanos,
    }
}

fn file_meta_sig(path: &Path) -> Option<FileMetaSig> {
    fs::metadata(path)
        .ok()
        .map(|m| file_meta_sig_from_metadata(&m))
}

fn file_size_and_mtime(path: &Path) -> Option<(u64, i64)> {
    let sig = file_meta_sig(path)?;
    Some((sig.size_bytes, sig.modified_at))
}

fn collect_cover_signatures_single_dir_from_disk(dir: &Path) -> Vec<CoverSigEntry> {
    let mut out: Vec<CoverSigEntry> = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();

    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if ft.is_dir() {
            if !is_junk_directory_name(name)
                && COVER_SUBDIR_NAMES
                    .iter()
                    .any(|cand| cand.eq_ignore_ascii_case(name))
            {
                subdirs.push((name.to_ascii_lowercase(), path));
            }
            continue;
        }
        if ft.is_file() && !is_junk_filename(name) && is_cover_image_ext(&path) {
            if let Ok(meta) = entry.metadata() {
                out.push((
                    name.to_ascii_lowercase(),
                    file_meta_sig_from_metadata(&meta),
                ));
            }
        }
    }

    for (sub_lower, sub_path) in subdirs {
        let Ok(sub_rd) = fs::read_dir(&sub_path) else {
            continue;
        };
        for sub_entry in sub_rd.flatten() {
            let Ok(sft) = sub_entry.file_type() else {
                continue;
            };
            let spath = sub_entry.path();
            let Some(sname) = spath.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if sft.is_dir() {
                if is_junk_directory_name(sname) {
                    continue;
                }
                let sname_lower = sname.to_ascii_lowercase();
                if let Ok(sub2_rd) = fs::read_dir(&spath) {
                    for sub2_entry in sub2_rd.flatten() {
                        let Ok(s2ft) = sub2_entry.file_type() else {
                            continue;
                        };
                        if !s2ft.is_file() {
                            continue;
                        }
                        let s2path = sub2_entry.path();
                        let Some(s2name) = s2path.file_name().and_then(|n| n.to_str()) else {
                            continue;
                        };
                        if !is_junk_filename(s2name) && is_cover_image_ext(&s2path) {
                            if let Ok(meta) = sub2_entry.metadata() {
                                out.push((
                                    format!(
                                        "{}/{}/{}",
                                        sub_lower,
                                        sname_lower,
                                        s2name.to_ascii_lowercase()
                                    ),
                                    file_meta_sig_from_metadata(&meta),
                                ));
                            }
                        }
                    }
                }
            } else if sft.is_file() && !is_junk_filename(sname) && is_cover_image_ext(&spath) {
                if let Ok(meta) = sub_entry.metadata() {
                    out.push((
                        format!("{}/{}", sub_lower, sname.to_ascii_lowercase()),
                        file_meta_sig_from_metadata(&meta),
                    ));
                }
            }
        }
    }

    out
}

fn collect_cover_signatures_single_dir_from_walk(
    dir: &Path,
    dir_cover_images: &HashMap<PathBuf, Vec<CoverSigEntry>>,
    cover_subdirs_of: &HashMap<PathBuf, Vec<(String, PathBuf)>>,
    nested_cover_subdirs_of: &HashMap<PathBuf, Vec<(String, PathBuf)>>,
) -> Vec<CoverSigEntry> {
    let mut out: Vec<CoverSigEntry> = Vec::new();
    if let Some(direct) = dir_cover_images.get(dir) {
        out.extend(direct.iter().cloned());
    }
    if let Some(subs) = cover_subdirs_of.get(dir) {
        for (sub_lower, sub_path) in subs {
            if let Some(sub_imgs) = dir_cover_images.get(sub_path) {
                for (fname_lower, sig) in sub_imgs {
                    out.push((format!("{sub_lower}/{fname_lower}"), *sig));
                }
            }
            if let Some(sub2s) = nested_cover_subdirs_of.get(sub_path) {
                for (sub2_lower, sub2_path) in sub2s {
                    if let Some(sub2_imgs) = dir_cover_images.get(sub2_path) {
                        for (fname_lower, sig) in sub2_imgs {
                            out.push((format!("{sub_lower}/{sub2_lower}/{fname_lower}"), *sig));
                        }
                    }
                }
            }
        }
    }
    out
}

fn collect_cover_signatures_for_album(
    album_dir: &Path,
    walked_dirs: Option<&HashSet<PathBuf>>,
    dir_cover_images: &HashMap<PathBuf, Vec<CoverSigEntry>>,
    cover_subdirs_of: &HashMap<PathBuf, Vec<(String, PathBuf)>>,
    nested_cover_subdirs_of: &HashMap<PathBuf, Vec<(String, PathBuf)>>,
) -> Vec<CoverSigEntry> {
    let mut sigs = if walked_dirs.is_some_and(|w| w.contains(album_dir)) {
        collect_cover_signatures_single_dir_from_walk(
            album_dir,
            dir_cover_images,
            cover_subdirs_of,
            nested_cover_subdirs_of,
        )
    } else {
        collect_cover_signatures_single_dir_from_disk(album_dir)
    };

    if is_disc_subfolder(album_dir) {
        if let Some(parent) = album_dir.parent() {
            let parent_sigs = if walked_dirs.is_some_and(|w| w.contains(parent)) {
                collect_cover_signatures_single_dir_from_walk(
                    parent,
                    dir_cover_images,
                    cover_subdirs_of,
                    nested_cover_subdirs_of,
                )
            } else {
                collect_cover_signatures_single_dir_from_disk(parent)
            };
            for (rel_lower, sig) in parent_sigs {
                sigs.push((format!("../{rel_lower}"), sig));
            }
        }
    }

    sigs.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.size_bytes.cmp(&b.1.size_bytes))
            .then_with(|| a.1.modified_at.cmp(&b.1.modified_at))
            .then_with(|| a.1.modified_nanos.cmp(&b.1.modified_nanos))
    });
    sigs.dedup();
    sigs
}

#[allow(clippy::too_many_arguments)]
fn compute_scan_dir_fingerprint(
    cue_files: &[PathBuf],
    audio_files: &[PathBuf],
    sacd_iso_files: &[PathBuf],
    file_meta_sigs: &HashMap<PathBuf, FileMetaSig>,
    dir_has_claimed_audio: bool,
    global_cue_claimed_keys: &HashSet<String>,
    external_cue_backing: &[(String, FileMetaSig)],
    cover_sigs: &[CoverSigEntry],
    root_canon_prefixes: &[(&Path, String)],
) -> String {
    let mut hasher = Md5::new();
    hasher.update(format!("epoch={SCAN_DIR_RULE_EPOCH}\n").as_bytes());

    let mut cue_items: Vec<(String, FileMetaSig)> = cue_files
        .iter()
        .map(|p| {
            let name_lower = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let sig = file_meta_sigs
                .get(p)
                .copied()
                .or_else(|| file_meta_sig(p))
                .unwrap_or_default();
            (name_lower, sig)
        })
        .collect();
    cue_items.sort_by(|a, b| a.0.cmp(&b.0));
    for (name_lower, sig) in cue_items {
        hasher.update(
            format!(
                "cue|{}|{}|{}|{}\n",
                name_lower, sig.size_bytes, sig.modified_at, sig.modified_nanos
            )
            .as_bytes(),
        );
    }

    let mut audio_items: Vec<(String, FileMetaSig, bool)> = audio_files
        .iter()
        .map(|p| {
            let name_lower = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let sig = file_meta_sigs
                .get(p)
                .copied()
                .or_else(|| file_meta_sig(p))
                .unwrap_or_default();
            let claimed = dir_has_claimed_audio
                && global_cue_claimed_keys
                    .contains(&resolve_walked_path_key(p, root_canon_prefixes));
            (name_lower, sig, claimed)
        })
        .collect();
    audio_items.sort_by(|a, b| a.0.cmp(&b.0));
    for (name_lower, sig, claimed) in audio_items {
        hasher.update(
            format!(
                "aud|{}|{}|{}|{}|{}\n",
                name_lower,
                sig.size_bytes,
                sig.modified_at,
                sig.modified_nanos,
                if claimed { 1 } else { 0 }
            )
            .as_bytes(),
        );
    }

    let mut iso_items: Vec<(String, FileMetaSig)> = sacd_iso_files
        .iter()
        .map(|p| {
            let name_lower = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let sig = file_meta_sigs
                .get(p)
                .copied()
                .or_else(|| file_meta_sig(p))
                .unwrap_or_default();
            (name_lower, sig)
        })
        .collect();
    iso_items.sort_by(|a, b| a.0.cmp(&b.0));
    for (name_lower, sig) in iso_items {
        hasher.update(
            format!(
                "iso|{}|{}|{}|{}\n",
                name_lower, sig.size_bytes, sig.modified_at, sig.modified_nanos
            )
            .as_bytes(),
        );
    }

    let mut ext_items: Vec<(String, FileMetaSig)> = external_cue_backing.to_vec();
    ext_items.sort_by(|a, b| a.0.cmp(&b.0));
    ext_items.dedup();
    for (norm_path, sig) in ext_items {
        hasher.update(
            format!(
                "ext|{}|{}|{}|{}\n",
                norm_path, sig.size_bytes, sig.modified_at, sig.modified_nanos
            )
            .as_bytes(),
        );
    }

    for (rel_lower, sig) in cover_sigs {
        hasher.update(
            format!(
                "cov|{}|{}|{}|{}\n",
                rel_lower, sig.size_bytes, sig.modified_at, sig.modified_nanos
            )
            .as_bytes(),
        );
    }

    hex::encode(hasher.finalize())
}

fn write_file_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = dest.parent() else {
        return fs::write(dest, bytes);
    };
    let tmp_name = format!(".cover_tmp_{}", uuid::Uuid::new_v4().simple());
    let tmp_path = parent.join(tmp_name);
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn rename_dir_retry(old_dir: &Path, new_dir: &Path) -> AppResult<()> {
    const MAX_RETRIES: usize = 5;
    for attempt in 0..=MAX_RETRIES {
        match fs::rename(old_dir, new_dir) {
            Ok(()) => return Ok(()),
            Err(err) if is_retryable_delete_error(&err) && attempt < MAX_RETRIES => {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            Err(err) => {
                return Err(AppError::Io(format!(
                    "无法重命名专辑文件夹 {} -> {}: {}（请先停止播放该专辑后重试）",
                    old_dir.display(),
                    new_dir.display(),
                    err
                )));
            }
        }
    }
    Ok(())
}

fn rebase_path_prefix(path_str: &str, old_dir: &Path, new_dir: &Path) -> String {
    let path = Path::new(path_str);
    if let Ok(rel) = path.strip_prefix(old_dir) {
        return new_dir.join(rel).to_string_lossy().into_owned();
    }

    // Fallback for case/separator differences on Windows
    let old_key = normalize_path_key(old_dir);
    let path_key = normalize_path_key(path);
    if is_same_or_ancestor_key(&old_key, &path_key) {
        if old_key == path_key {
            return new_dir.to_string_lossy().into_owned();
        }
        let norm_orig = path_str.replace('\\', "/");
        let norm_old = old_dir
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if norm_orig.len() > norm_old.len() {
            let prefix_chars = norm_old.chars().count();
            let orig_prefix: String = norm_orig.chars().take(prefix_chars).collect();
            if orig_prefix.eq_ignore_ascii_case(&norm_old) {
                let tail: String = norm_orig.chars().skip(prefix_chars).collect();
                let rel_str = tail.trim_start_matches('/');
                if !rel_str.is_empty() {
                    let mut out = new_dir.to_path_buf();
                    for seg in rel_str.split('/').filter(|s| !s.is_empty()) {
                        out.push(seg);
                    }
                    return out.to_string_lossy().into_owned();
                }
            }
        }
    }

    path_str.to_string()
}

fn is_cover_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            COVER_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

fn find_priority_cover_in_list(files: &[(PathBuf, u64)]) -> Option<PathBuf> {
    for stem in COVER_STEM_PRIORITY {
        for ext in COVER_EXTENSIONS {
            if let Some((found, _)) = files.iter().find(|(p, len)| {
                if *len == 0 {
                    return false;
                }
                let s_ok = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case(stem))
                    .unwrap_or(false);
                let e_ok = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case(ext))
                    .unwrap_or(false);
                s_ok && e_ok
            }) {
                return Some(found.clone());
            }
        }
    }
    None
}

fn largest_valid_image(files: &[(PathBuf, u64)], min_bytes: u64) -> Option<PathBuf> {
    let mut best: Option<(u64, &PathBuf)> = None;
    for (p, len) in files {
        if *len < min_bytes || !is_cover_image_ext(p) {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_len, best_path)) => *len > best_len || (*len == best_len && p < best_path),
        };
        if replace {
            best = Some((*len, p));
        }
    }
    best.map(|(_, p)| p.clone())
}

/// Deep album folder cover discovery:
/// 1. Root folder priority names (`cover`, `folder`, `front`, `album`, `artwork`, `booklet`, `cd`, `disc`)
/// 2. Immediate artwork subfolders (`artwork`, `scans`, `scan`, `booklet`, `covers`, `cover`, `images`, `img`, `art`, depth 1-2)
///    checking priority names first and then largest valid image (`>= 5 KB`)
/// 3. Largest valid `.jpg`/`.jpeg`/`.png`/`.webp` (`>= 5 KB`) in the album root folder
pub fn find_folder_cover(dir: &Path) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    let mut root_files: Vec<(PathBuf, u64)> = Vec::new();
    let mut artwork_subdirs: Vec<(usize, PathBuf)> = Vec::new();

    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let file_name_os = entry.file_name();
        let name_str = file_name_os.to_str();
        if ft.is_dir() {
            if let Some(name) = name_str {
                if let Some(rank) = COVER_SUBDIR_NAMES
                    .iter()
                    .position(|cand| cand.eq_ignore_ascii_case(name))
                {
                    artwork_subdirs.push((rank, entry.path()));
                }
            }
        } else if ft.is_file() {
            if !name_str.is_some_and(is_junk_filename)
                && is_cover_image_ext(Path::new(&file_name_os))
            {
                let len = entry.metadata().ok().map(|m| m.len()).unwrap_or(0);
                if len > 0 {
                    root_files.push((entry.path(), len));
                }
            }
        } else if ft.is_symlink() {
            let path = entry.path();
            if let Ok(meta) = fs::metadata(&path) {
                if meta.is_dir() {
                    if let Some(name) = name_str {
                        if let Some(rank) = COVER_SUBDIR_NAMES
                            .iter()
                            .position(|cand| cand.eq_ignore_ascii_case(name))
                        {
                            artwork_subdirs.push((rank, path));
                        }
                    }
                } else if meta.is_file()
                    && !name_str.is_some_and(is_junk_filename)
                    && is_cover_image_ext(&path)
                {
                    let len = meta.len();
                    if len > 0 {
                        root_files.push((path, len));
                    }
                }
            }
        }
    }

    root_files.sort_by(|a, b| a.0.cmp(&b.0));

    // 1) Root folder priority cover names
    if let Some(found) = find_priority_cover_in_list(&root_files) {
        return Some(found);
    }

    // 2) Immediate artwork/scans/booklet/covers/images/art subfolders (depth 1-2)
    artwork_subdirs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, sub) in artwork_subdirs {
        let mut sub_files: Vec<(PathBuf, u64)> = WalkDir::new(&sub)
            .min_depth(1)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                if !e.file_type().is_file() {
                    return None;
                }
                if e.file_name().to_str().is_some_and(is_junk_filename) {
                    return None;
                }
                if !is_cover_image_ext(e.path()) {
                    return None;
                }
                let len = e.metadata().ok().map(|m| m.len()).unwrap_or(0);
                if len == 0 {
                    return None;
                }
                Some((e.into_path(), len))
            })
            .collect();
        sub_files.sort_by(|a, b| a.0.cmp(&b.0));

        if let Some(found) = find_priority_cover_in_list(&sub_files) {
            return Some(found);
        }
        if let Some(largest) = largest_valid_image(&sub_files, MIN_FALLBACK_IMAGE_BYTES) {
            return Some(largest);
        }
    }

    // 3) Largest valid image (>= 5 KB) in the album root folder
    largest_valid_image(&root_files, MIN_FALLBACK_IMAGE_BYTES)
}

fn is_disc_subfolder(dir: &Path) -> bool {
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    name.starts_with("cd") || name.starts_with("disc") || name.starts_with("disk")
}

fn parse_filename_track_info(path: &Path) -> (Option<u32>, String) {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .trim();
    let decoded_stem = decode_html_entities(raw_stem);
    let stem = decoded_stem.trim();

    let digits_len = stem.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0 && digits_len <= 3 {
        if let Ok(num) = stem[..digits_len].parse::<u32>() {
            let rest = stem[digits_len..].trim_start_matches(['.', '-', '_', ' ']);
            if !rest.is_empty() {
                return (Some(num), rest.to_string());
            }
            return (Some(num), stem.to_string());
        }
    }
    (None, stem.to_string())
}

fn parse_folder_album_info(dir: &Path) -> (Option<String>, String) {
    let raw_folder_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Unknown Album")
        .trim();
    let decoded_folder = decode_html_entities(raw_folder_name);
    let folder_name = decoded_folder.trim();

    let cleaned = if let Some(idx) = folder_name.rfind('[') {
        let head = folder_name[..idx].trim();
        if !head.is_empty() {
            head
        } else {
            folder_name
        }
    } else {
        folder_name
    };

    if let Some((left, right)) = cleaned.split_once(" - ") {
        let artist = left.trim();
        let title = right.trim();
        if !artist.is_empty() && !title.is_empty() {
            return (Some(artist.to_string()), title.to_string());
        }
    }

    (None, cleaned.to_string())
}

#[inline]
fn regex_matches(re: &Lazy<Option<Regex>>, text: &str) -> bool {
    re.as_ref().is_some_and(|r| r.is_match(text))
}

static EDITION_SHM_SACD_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])shm[\s_-]*sacd(?:$|[^A-Za-z0-9])").ok());
static EDITION_SHM_CD_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])shm[\s_-]*cd(?:$|[^A-Za-z0-9])").ok());
static EDITION_SACD_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])sacd(?:$|[^A-Za-z0-9])").ok());
static EDITION_XRCD24_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])xrcd[\s_-]*24(?:$|[^A-Za-z0-9])").ok());
static EDITION_XRCD_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])xrcd2?(?:$|[^A-Za-z0-9])").ok());
static EDITION_K2HD_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])k2[\s_-]*hd(?:$|[^A-Za-z0-9])").ok());
static EDITION_MQA_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])mqa(?:$|[^A-Za-z0-9])").ok());
static EDITION_JP_FIRST_PRESS_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])jp[\s_-]*(?:1st|first)[\s_-]*press(?:ing)?(?:$|[^A-Za-z0-9])")
        .ok()
});
static EDITION_FIRST_PRESS_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:first|1st)[\s_-]*press(?:ing)?(?:$|[^A-Za-z0-9])").ok()
});
static EDITION_REMASTER_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])remaster(?:ed)?(?:$|[^A-Za-z0-9])").ok());
static EDITION_DSD256_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])dsd[\s_-]*256(?:$|[^A-Za-z0-9])").ok());
static EDITION_DSD128_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])dsd[\s_-]*128(?:$|[^A-Za-z0-9])").ok());
static EDITION_PCM_24_192_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:^|[^A-Za-z0-9])(?:24[\s_-]*(?:bit)?[\s/_-]+192(?:\.0)?(?:[\s_-]*khz)?|192(?:\.0)?[\s_-]*khz[\s/_-]+24[\s_-]*(?:bit)?)(?:$|[^A-Za-z0-9])",
    )
    .ok()
});
static EDITION_PCM_24_96_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:^|[^A-Za-z0-9])(?:24[\s_-]*(?:bit)?[\s/_-]+96(?:\.0)?(?:[\s_-]*khz)?|96(?:\.0)?[\s_-]*khz[\s/_-]+24[\s_-]*(?:bit)?)(?:$|[^A-Za-z0-9])",
    )
    .ok()
});

/// Recognize clean audiophile pressing / edition markers from an album folder name
/// (`SHM-SACD`, `SHM-CD`, `SACD`, `XRCD24`, `XRCD`, `K2HD`, `MQA`, `日首版`, `首版`,
/// `日版`, `First Press`, `母带版`, `Remaster`, `DSD256`, `DSD128`, `24-192`, `24-96`),
/// skipping any marker already present in `album_title` so callers never duplicate text.
pub fn extract_edition_suffix(folder_name: &str, album_title: &str) -> Option<String> {
    let decoded_folder = decode_html_entities(folder_name);
    let folder = decoded_folder.trim();
    if folder.is_empty() {
        return None;
    }

    let decoded_title = decode_html_entities(album_title);
    let title = decoded_title.trim();
    let title_lower = title.to_ascii_lowercase();

    let title_has_jp_first = title.contains("日首版")
        || title.contains("日本首版")
        || regex_matches(&EDITION_JP_FIRST_PRESS_RE, title);

    if regex_matches(&EDITION_SHM_SACD_RE, folder)
        && !regex_matches(&EDITION_SHM_SACD_RE, title)
        && !title_lower.contains("shm-sacd")
    {
        return Some("SHM-SACD".to_string());
    }
    if regex_matches(&EDITION_SHM_CD_RE, folder)
        && !regex_matches(&EDITION_SHM_CD_RE, title)
        && !title_lower.contains("shm-cd")
    {
        return Some("SHM-CD".to_string());
    }
    if regex_matches(&EDITION_SACD_RE, folder)
        && !regex_matches(&EDITION_SACD_RE, title)
        && !title_lower.contains("sacd")
    {
        return Some("SACD".to_string());
    }
    if regex_matches(&EDITION_XRCD24_RE, folder)
        && !regex_matches(&EDITION_XRCD24_RE, title)
        && !title_lower.contains("xrcd24")
    {
        return Some("XRCD24".to_string());
    }
    if regex_matches(&EDITION_XRCD_RE, folder)
        && !regex_matches(&EDITION_XRCD_RE, title)
        && !title_lower.contains("xrcd")
    {
        return Some("XRCD".to_string());
    }
    if regex_matches(&EDITION_K2HD_RE, folder)
        && !regex_matches(&EDITION_K2HD_RE, title)
        && !title_lower.contains("k2hd")
    {
        return Some("K2HD".to_string());
    }
    if regex_matches(&EDITION_MQA_RE, folder)
        && !regex_matches(&EDITION_MQA_RE, title)
        && !title_lower.contains("mqa")
    {
        return Some("MQA".to_string());
    }
    if (folder.contains("日首版")
        || folder.contains("日本首版")
        || regex_matches(&EDITION_JP_FIRST_PRESS_RE, folder))
        && !title_has_jp_first
    {
        return Some("日首版".to_string());
    }
    if folder.contains("首版")
        && !title.contains("首版")
        && !regex_matches(&EDITION_FIRST_PRESS_RE, title)
    {
        return Some("首版".to_string());
    }
    if (folder.contains("日版") || folder.contains("日本版"))
        && !title.contains("日版")
        && !title.contains("日本版")
        && !title_has_jp_first
    {
        return Some("日版".to_string());
    }
    if regex_matches(&EDITION_FIRST_PRESS_RE, folder)
        && !regex_matches(&EDITION_FIRST_PRESS_RE, title)
        && !title.contains("首版")
    {
        return Some("First Press".to_string());
    }
    if folder.contains("母带版") && !title.contains("母带版") {
        return Some("母带版".to_string());
    }
    if regex_matches(&EDITION_REMASTER_RE, folder)
        && !regex_matches(&EDITION_REMASTER_RE, title)
        && !title_lower.contains("remaster")
    {
        return Some("Remaster".to_string());
    }
    if regex_matches(&EDITION_DSD256_RE, folder)
        && !regex_matches(&EDITION_DSD256_RE, title)
        && !title_lower.contains("dsd256")
    {
        return Some("DSD256".to_string());
    }
    if regex_matches(&EDITION_DSD128_RE, folder)
        && !regex_matches(&EDITION_DSD128_RE, title)
        && !title_lower.contains("dsd128")
    {
        return Some("DSD128".to_string());
    }
    if regex_matches(&EDITION_PCM_24_192_RE, folder)
        && !regex_matches(&EDITION_PCM_24_192_RE, title)
        && !title_lower.contains("24-192")
    {
        return Some("24-192".to_string());
    }
    if regex_matches(&EDITION_PCM_24_96_RE, folder)
        && !regex_matches(&EDITION_PCM_24_96_RE, title)
        && !title_lower.contains("24-96")
    {
        return Some("24-96".to_string());
    }

    None
}

pub fn build_album_format_badge(format: &str, sample_rate: u32, bit_depth: u16) -> String {
    let upper = format.trim().to_ascii_uppercase();
    if upper.starts_with("SACD") {
        return upper;
    }
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" {
        return dsd_tier_label(sample_rate).to_string();
    }
    let display_fmt = if upper == "AIF" {
        "AIFF".to_string()
    } else {
        upper
    };
    let mut parts = Vec::new();
    if !display_fmt.is_empty() {
        parts.push(display_fmt);
    }
    if bit_depth > 0 && sample_rate > 0 {
        let khz = if sample_rate % 1000 == 0 {
            format!("{}kHz", sample_rate / 1000)
        } else {
            format!("{:.1}kHz", sample_rate as f64 / 1000.0)
        };
        parts.push(format!("{}bit/{}", bit_depth, khz));
    } else if sample_rate > 0 {
        let khz = if sample_rate % 1000 == 0 {
            format!("{}kHz", sample_rate / 1000)
        } else {
            format!("{:.1}kHz", sample_rate as f64 / 1000.0)
        };
        parts.push(khz);
    }

    if parts.is_empty() {
        "AUDIO".to_string()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod scanner_meta_and_cover_tests {
    use super::*;
    use crate::dap::tags::write_audio_cover;
    use tempfile::TempDir;

    fn make_minimal_flac(path: &Path) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"fLaC");
        buf.push(0x80);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 =
            ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn deep_cover_scanning_html_entity_decoding_and_embedded_extraction() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("cache_covers"));

        // 1) Subfolder `artwork/` + HTML entities in folder name (WENDY regression case)
        let wendy_dir = tmp
            .path()
            .join("WENDY - &#50924;&#46356; - Cerulean Verge [FLAC_96kHz_24bit]");
        let artwork_sub = wendy_dir.join("artwork");
        fs::create_dir_all(&artwork_sub).unwrap();
        make_minimal_flac(&wendy_dir.join("01 - &#50924;&#46356; Intro.flac"));
        let mut big_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        big_jpg.resize(8 * 1024, 0xAA);
        let art_cover = artwork_sub.join("Booklet_01.jpg");
        fs::write(&art_cover, &big_jpg).unwrap();

        let scanned = lib.scan_album_folder(&wendy_dir).unwrap();
        assert_eq!(scanned.len(), 1);
        let wendy = &scanned[0];
        assert_eq!(wendy.artist, "WENDY");
        assert_eq!(wendy.title, "웬디 - Cerulean Verge");
        assert_eq!(
            wendy.cover_path.as_deref(),
            Some(art_cover.to_string_lossy().as_ref())
        );
        assert!(wendy.cover_updated_at > 0);

        let wendy_tracks = lib.get_album_tracks(&wendy.id).unwrap();
        assert_eq!(wendy_tracks.len(), 1);
        assert_eq!(wendy_tracks[0].title, "웬디 Intro");
        assert_eq!(wendy_tracks[0].cover_path, wendy.cover_path);

        // 2) Largest image (>= 5 KB) fallback in root (ignoring tiny < 5 KB thumbnail)
        let largest_dir = tmp.path().join("Artist - LargestFallback");
        fs::create_dir_all(&largest_dir).unwrap();
        fs::write(largest_dir.join("tiny.jpg"), vec![0xFFu8; 512]).unwrap();
        let big_png = largest_dir.join("Scan_Full.png");
        fs::write(&big_png, vec![0x89u8; 10 * 1024]).unwrap();
        assert_eq!(find_folder_cover(&largest_dir), Some(big_png));

        // 3) Embedded cover extraction writes `<folder>/cover.png` when no disk image exists
        let embed_dir = tmp.path().join("Miles Davis - EmbeddedCover");
        fs::create_dir_all(&embed_dir).unwrap();
        let flac = embed_dir.join("01 - So What.flac");
        make_minimal_flac(&flac);
        let mut png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png_bytes.resize(2048, 0x77);
        assert!(write_audio_cover(&flac, &png_bytes, "image/png").unwrap());

        let emb_scanned = lib.scan_album_folder(&embed_dir).unwrap();
        assert_eq!(emb_scanned.len(), 1);
        let expected_cover = embed_dir.join("cover.png");
        assert!(expected_cover.is_file());
        assert_eq!(
            emb_scanned[0].cover_path.as_deref(),
            Some(expected_cover.to_string_lossy().as_ref())
        );
        assert!(emb_scanned[0].cover_updated_at > 0);
    }

    #[test]
    fn update_album_meta_renames_folder_updates_tags_and_blocks_collision() {
        let tmp = TempDir::new().unwrap();
        let lib_root = tmp.path().join("Library");
        fs::create_dir_all(&lib_root).unwrap();

        let db = Database::new_in_memory().unwrap();
        let mut settings = AppSettings::default();
        settings.default_download_dir = lib_root.to_string_lossy().into_owned();
        db.save_settings(&settings).unwrap();

        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let old_dir = lib_root.join("WENDY - &#50924;&#46356; - Cerulean Verge");
        let existing_other = lib_root.join("Existing Sibling");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&existing_other).unwrap();
        let flac = old_dir.join("01 - Fireproof.flac");
        make_minimal_flac(&flac);
        fs::write(old_dir.join("cover.jpg"), vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).unwrap();

        let scanned = lib.scan_album_folder(&old_dir).unwrap();
        let album = &scanned[0];

        // Collision with existing sibling directory MUST fail cleanly
        let collision_err = lib.update_album_meta(UpdateLocalAlbumMetaRequest {
            album_id: album.id.clone(),
            title: "Cerulean Verge".to_string(),
            artist: "WENDY (웬디)".to_string(),
            rename_folder: true,
            new_folder_name: Some("Existing Sibling".to_string()),
            update_embedded_tags: false,
            ..Default::default()
        });
        assert!(collision_err.is_err());
        assert!(old_dir.is_dir());

        // Valid rename + embedded tag update
        let updated = lib
            .update_album_meta(UpdateLocalAlbumMetaRequest {
                album_id: album.id.clone(),
                title: "Cerulean Verge".to_string(),
                artist: "WENDY (웬디)".to_string(),
                rename_folder: true,
                new_folder_name: Some("WENDY - 웬디 - Cerulean Verge [FLAC_96kHz_24bit]".to_string()),
                update_embedded_tags: true,
                ..Default::default()
            })
            .unwrap();

        let new_dir = lib_root.join("WENDY - 웬디 - Cerulean Verge [FLAC_96kHz_24bit]");
        assert!(!old_dir.exists());
        assert!(new_dir.is_dir());
        assert_eq!(updated.title, "Cerulean Verge");
        assert_eq!(updated.artist, "WENDY (웬디)");
        assert_eq!(updated.folder_path, new_dir.to_string_lossy());
        assert_eq!(
            updated.cover_path.as_deref(),
            Some(new_dir.join("cover.jpg").to_string_lossy().as_ref())
        );

        let tracks = lib.get_album_tracks(&updated.id).unwrap();
        assert_eq!(tracks.len(), 1);
        let new_flac = new_dir.join("01 - Fireproof.flac");
        assert_eq!(tracks[0].file_path, new_flac.to_string_lossy());

        let probed = probe_audio_file(&new_flac, false);
        assert_eq!(probed.album.as_deref(), Some("Cerulean Verge"));
        assert_eq!(probed.artist.as_deref(), Some("WENDY (웬디)"));
    }

    #[test]
    fn prune_missing_entries_and_parallel_preprobe_cache_work_cleanly() {
        let tmp = TempDir::new().unwrap();
        let covers_dir = tmp.path().join("cache_covers");
        fs::create_dir_all(&covers_dir).unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), covers_dir.clone());

        assert!(!lib.is_scanning());

        let album_a_dir = tmp.path().join("Artist A - Album One");
        let album_b_dir = tmp.path().join("Artist B - Album Two");
        fs::create_dir_all(&album_a_dir).unwrap();
        fs::create_dir_all(&album_b_dir).unwrap();
        for i in 1..=5u32 {
            make_minimal_flac(&album_a_dir.join(format!("{i:02} - Song A{i}.flac")));
        }
        for i in 1..=5u32 {
            make_minimal_flac(&album_b_dir.join(format!("{i:02} - Song B{i}.flac")));
        }

        let scanned = lib.scan_album_folder(tmp.path()).unwrap();
        assert_eq!(scanned.len(), 2);
        assert!(!lib.is_scanning());

        let cache_map = db.load_local_probe_cache_map().unwrap();
        assert_eq!(cache_map.len(), 10);

        let album_a = scanned
            .iter()
            .find(|a| Path::new(&a.folder_path) == album_a_dir.as_path())
            .unwrap();
        let album_b = scanned
            .iter()
            .find(|a| Path::new(&a.folder_path) == album_b_dir.as_path())
            .unwrap();
        let cached_cover_a = covers_dir.join(format!("{}.jpg", album_a.id));
        fs::write(&cached_cover_a, b"cover-a").unwrap();

        fs::remove_dir_all(&album_a_dir).unwrap();
        fs::remove_file(album_b_dir.join("01 - Song B1.flac")).unwrap();
        fs::remove_file(album_b_dir.join("02 - Song B2.flac")).unwrap();

        let pruned = lib.prune_missing_entries().unwrap();
        assert_eq!(pruned.removed_albums, 1);
        assert_eq!(pruned.removed_tracks, 7);
        assert!(!cached_cover_a.exists());
        assert!(db.get_local_album(&album_a.id).unwrap().is_none());

        let remaining_b = db.get_local_album(&album_b.id).unwrap().unwrap();
        assert_eq!(remaining_b.track_count, 3);

        for i in 3..=5u32 {
            fs::remove_file(album_b_dir.join(format!("{i:02} - Song B{i}.flac"))).unwrap();
        }
        let pruned2 = lib.prune_missing_entries().unwrap();
        assert_eq!(pruned2.removed_albums, 1);
        assert_eq!(pruned2.removed_tracks, 3);
        assert!(db.get_local_album(&album_b.id).unwrap().is_none());
    }

    fn make_synthetic_aiff_24bit_96khz(path: &Path, duration_secs: u32) {
        let channels: u16 = 2;
        let sample_rate: u32 = 96_000;
        let bit_depth: u16 = 24;
        let num_sample_frames = sample_rate * duration_secs;
        let sample_rate_ext80: [u8; 10] = [0x40, 0x0F, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];
        let pcm_bytes_len = (num_sample_frames as usize) * (channels as usize) * ((bit_depth / 8) as usize);

        let mut comm = Vec::with_capacity(26);
        comm.extend_from_slice(b"COMM");
        comm.extend_from_slice(&18u32.to_be_bytes());
        comm.extend_from_slice(&channels.to_be_bytes());
        comm.extend_from_slice(&num_sample_frames.to_be_bytes());
        comm.extend_from_slice(&bit_depth.to_be_bytes());
        comm.extend_from_slice(&sample_rate_ext80);

        let ssnd_size = (8 + pcm_bytes_len) as u32;
        let form_size = (4 + comm.len() + 8 + (ssnd_size as usize)) as u32;

        let mut buf = Vec::with_capacity(12 + comm.len() + 16 + pcm_bytes_len);
        buf.extend_from_slice(b"FORM");
        buf.extend_from_slice(&form_size.to_be_bytes());
        buf.extend_from_slice(b"AIFF");
        buf.extend_from_slice(&comm);
        buf.extend_from_slice(b"SSND");
        buf.extend_from_slice(&ssnd_size.to_be_bytes());
        buf.extend_from_slice(&0u32.to_be_bytes()); // offset
        buf.extend_from_slice(&0u32.to_be_bytes()); // blockSize
        buf.resize(buf.len() + pcm_bytes_len, 0u8);

        fs::write(path, &buf).unwrap();
    }

    fn make_synthetic_aifc_24bit_96khz(path: &Path, duration_secs: u32) {
        let channels: u16 = 2;
        let sample_rate: u32 = 96_000;
        let bit_depth: u16 = 24;
        let num_sample_frames = sample_rate * duration_secs;
        let sample_rate_ext80: [u8; 10] = [0x40, 0x0F, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];

        // FVER chunk (standard AIFC version chunk)
        let mut body = Vec::new();
        body.extend_from_slice(b"AIFC");
        body.extend_from_slice(b"FVER");
        body.extend_from_slice(&4u32.to_be_bytes());
        body.extend_from_slice(&0xA280_5140u32.to_be_bytes());

        // Odd-sized ANNO chunk (5 bytes + 1 pad byte) to verify IFF even-boundary padding
        body.extend_from_slice(b"ANNO");
        body.extend_from_slice(&5u32.to_be_bytes());
        body.extend_from_slice(b"Hello");
        body.push(0x00);

        // AIFC COMM chunk: 18 base bytes + 4-byte compressionType + Pascal string ("none")
        let mut comm_data = Vec::new();
        comm_data.extend_from_slice(&channels.to_be_bytes());
        comm_data.extend_from_slice(&num_sample_frames.to_be_bytes());
        comm_data.extend_from_slice(&bit_depth.to_be_bytes());
        comm_data.extend_from_slice(&sample_rate_ext80);
        comm_data.extend_from_slice(b"NONE");
        comm_data.push(4); // Pascal string len
        comm_data.extend_from_slice(b"none");
        comm_data.push(0); // pad to even length

        body.extend_from_slice(b"COMM");
        body.extend_from_slice(&(comm_data.len() as u32).to_be_bytes());
        body.extend_from_slice(&comm_data);

        let mut buf = Vec::with_capacity(8 + body.len());
        buf.extend_from_slice(b"FORM");
        buf.extend_from_slice(&(body.len() as u32).to_be_bytes());
        buf.extend_from_slice(&body);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn ieee_extended_80_decodes_standard_audio_sample_rates() {
        let sr_44100 = [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0];
        let sr_48000 = [0x40, 0x0E, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];
        let sr_88200 = [0x40, 0x0F, 0xAC, 0x44, 0, 0, 0, 0, 0, 0];
        let sr_96000 = [0x40, 0x0F, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];
        let sr_176400 = [0x40, 0x10, 0xAC, 0x44, 0, 0, 0, 0, 0, 0];
        let sr_192000 = [0x40, 0x10, 0xBB, 0x80, 0, 0, 0, 0, 0, 0];

        assert!((decode_ieee_extended_80(sr_44100) - 44_100.0).abs() < 1e-9);
        assert!((decode_ieee_extended_80(sr_48000) - 48_000.0).abs() < 1e-9);
        assert!((decode_ieee_extended_80(sr_88200) - 88_200.0).abs() < 1e-9);
        assert!((decode_ieee_extended_80(sr_96000) - 96_000.0).abs() < 1e-9);
        assert!((decode_ieee_extended_80(sr_176400) - 176_400.0).abs() < 1e-9);
        assert!((decode_ieee_extended_80(sr_192000) - 192_000.0).abs() < 1e-9);

        assert_eq!(decode_ieee_extended_80([0u8; 10]), 0.0);
        let neg_44100 = [0xC0, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0];
        assert!((decode_ieee_extended_80(neg_44100) + 44_100.0).abs() < 1e-9);
        let pos_inf = [0x7F, 0xFF, 0x80, 0x00, 0, 0, 0, 0, 0, 0];
        assert!(decode_ieee_extended_80(pos_inf).is_infinite());
        let nan_val = [0x7F, 0xFF, 0xC0, 0x00, 0, 0, 0, 0, 0, 0];
        assert!(decode_ieee_extended_80(nan_val).is_nan());
    }

    #[test]
    fn aiff_and_aif_binary_probing_and_library_scanning() {
        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("Ryuichi Sakamoto - Playing the Piano [AIFF 24-96]");
        fs::create_dir_all(&album_dir).unwrap();

        let aiff_path = album_dir.join("01 - Merry Christmas Mr. Lawrence.aiff");
        let aif_path = album_dir.join("02 - Energy Flow.aif");
        make_synthetic_aiff_24bit_96khz(&aiff_path, 1);
        make_synthetic_aifc_24bit_96khz(&aif_path, 10);

        assert!(is_supported_audio_file(&aiff_path));
        assert!(is_supported_audio_file(&aif_path));

        let parsed_aiff = parse_aiff_header(&aiff_path).expect("AIFF COMM header should parse");
        assert_eq!(parsed_aiff.format, "AIFF");
        assert_eq!(parsed_aiff.sample_rate, 96_000);
        assert_eq!(parsed_aiff.bit_depth, 24);
        assert_eq!(parsed_aiff.channels, 2);
        assert_eq!(parsed_aiff.num_sample_frames, 96_000);
        assert!((parsed_aiff.duration_secs - 1.0).abs() < 1e-6);
        assert_eq!(parsed_aiff.bitrate_kbps, 4608);

        let probed_aiff = probe_audio_file(&aiff_path, false);
        assert_eq!(probed_aiff.format, "AIFF");
        assert_eq!(probed_aiff.sample_rate, 96_000);
        assert_eq!(probed_aiff.bit_depth, 24);
        assert_eq!(probed_aiff.channels, 2);
        assert!((probed_aiff.duration_secs - 1.0).abs() < 1e-3);
        assert!((4600..=4620).contains(&probed_aiff.bitrate_kbps));

        let probed_aif = probe_audio_file(&aif_path, false);
        assert_eq!(probed_aif.format, "AIFF");
        assert_eq!(probed_aif.sample_rate, 96_000);
        assert_eq!(probed_aif.bit_depth, 24);
        assert_eq!(probed_aif.channels, 2);
        assert!((probed_aif.duration_secs - 10.0).abs() < 1e-6);
        assert_eq!(probed_aif.bitrate_kbps, 4608);

        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db, tmp.path().join("covers"));
        let scanned = lib.scan_album_folder(&album_dir).unwrap();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].track_count, 2);
        assert_eq!(scanned[0].format_badge, "AIFF 24bit/96kHz");
        assert_eq!(scanned[0].sample_rate, 96_000);
        assert_eq!(scanned[0].bit_depth, 24);
    }

    #[test]
    fn extract_edition_suffix_and_multiversion_album_id_isolation() {
        assert_eq!(
            extract_edition_suffix("Eagles - Hotel California [DSD64 SACD]", "Hotel California"),
            Some("SACD".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Eagles - Hotel California [SHM-SACD]", "Hotel California"),
            Some("SHM-SACD".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Eagles - Hotel California [SHM-CD]", "Hotel California"),
            Some("SHM-CD".to_string())
        );
        assert_eq!(
            extract_edition_suffix("蔡琴 - 民歌蔡琴 [XRCD24]", "民歌蔡琴"),
            Some("XRCD24".to_string())
        );
        assert_eq!(
            extract_edition_suffix("蔡琴 - 民歌蔡琴 [XRCD]", "民歌蔡琴"),
            Some("XRCD".to_string())
        );
        assert_eq!(
            extract_edition_suffix("陈百强 - 偏偏喜欢你 [K2HD]", "偏偏喜欢你"),
            Some("K2HD".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Diana Krall - Turn Up The Quiet [MQA]", "Turn Up The Quiet"),
            Some("MQA".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Eagles - Hotel California [First Press]", "Hotel California"),
            Some("First Press".to_string())
        );
        assert_eq!(
            extract_edition_suffix("邓丽君 - 淡淡幽情 [日首版]", "淡淡幽情"),
            Some("日首版".to_string())
        );
        assert_eq!(
            extract_edition_suffix("邓丽君 - 淡淡幽情 [首版]", "淡淡幽情"),
            Some("首版".to_string())
        );
        assert_eq!(
            extract_edition_suffix("邓丽君 - 淡淡幽情 [日版]", "淡淡幽情"),
            Some("日版".to_string())
        );
        assert_eq!(
            extract_edition_suffix("蔡琴 - 机遇 [母带版]", "机遇"),
            Some("母带版".to_string())
        );
        assert_eq!(
            extract_edition_suffix(
                "Pink Floyd - Wish You Were Here [2011 Remaster]",
                "Wish You Were Here"
            ),
            Some("Remaster".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Miles Davis - Kind of Blue [DSD128]", "Kind of Blue"),
            Some("DSD128".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Miles Davis - Kind of Blue [DSD256]", "Kind of Blue"),
            Some("DSD256".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Bill Evans - Waltz for Debby [24-192]", "Waltz for Debby"),
            Some("24-192".to_string())
        );
        assert_eq!(
            extract_edition_suffix("Bill Evans - Waltz for Debby [24-96]", "Waltz for Debby"),
            Some("24-96".to_string())
        );
        assert_eq!(
            extract_edition_suffix("WENDY - Cerulean Verge [FLAC_96kHz_24bit]", "Cerulean Verge"),
            Some("24-96".to_string())
        );

        // Must never duplicate edition markers already present in `album_title`
        assert_eq!(
            extract_edition_suffix("Eagles - Hotel California [SACD]", "Hotel California (SACD)"),
            None
        );
        assert_eq!(
            extract_edition_suffix(
                "Eagles - Hotel California [SHM-SACD]",
                "Hotel California (SHM-SACD)"
            ),
            None
        );
        assert_eq!(
            extract_edition_suffix("蔡琴 - 民歌蔡琴 [XRCD24]", "民歌蔡琴 (XRCD24)"),
            None
        );
        assert_eq!(
            extract_edition_suffix("邓丽君 - 淡淡幽情 [日首版]", "淡淡幽情 (日首版)"),
            None
        );
        assert_eq!(
            extract_edition_suffix("Pink Floyd - Animals [2018 Remaster]", "Animals (Remastered)"),
            None
        );
        assert_eq!(
            extract_edition_suffix(
                "Bill Evans - Waltz for Debby [24bit/192kHz]",
                "Waltz for Debby (24-192)"
            ),
            None
        );
        assert_eq!(
            extract_edition_suffix("Miles Davis - Kind of Blue", "Kind of Blue"),
            None
        );

        // Separate folders of the same album in different masterings must NEVER collide in SQLite
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let edition_jp = tmp.path().join("Hotel California [16-44.1 JP]");
        let edition_sacd = tmp.path().join("Hotel California [DSD64 SACD]");
        fs::create_dir_all(&edition_jp).unwrap();
        fs::create_dir_all(&edition_sacd).unwrap();

        let flac_jp = edition_jp.join("01 - Hotel California.flac");
        let flac_sacd = edition_sacd.join("01 - Hotel California.flac");
        make_minimal_flac(&flac_jp);
        make_minimal_flac(&flac_sacd);
        let mut shared_tags = AudioTagPatch::default();
        shared_tags.title = Some("Hotel California".to_string());
        shared_tags.artist = Some("Eagles".to_string());
        shared_tags.album = Some("Hotel California".to_string());
        shared_tags.track_no = Some(1);
        shared_tags.disc_no = Some(1);
        let _ = write_audio_tags(&flac_jp, &shared_tags);
        let _ = write_audio_tags(&flac_sacd, &shared_tags);

        let scanned = lib.scan_album_folder(tmp.path()).unwrap();
        assert_eq!(scanned.len(), 2);
        assert_ne!(scanned[0].id, scanned[1].id);
        let all_rows = db.list_local_albums(None, None, false).unwrap();
        assert_eq!(all_rows.len(), 2);
    }

    #[test]
    fn cue_whole_image_and_redundant_cue_dedup_never_double_indexes_backing_image() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let album_dir = tmp.path().join("Dark Side [Single Image]");
        fs::create_dir_all(&album_dir).unwrap();

        let flac_image = album_dir.join("CDImage.flac");
        make_minimal_flac(&flac_image);

        // Both a legacy `CDImage.wav.cue` (pointing to non-existent `CDImage.wav` resolved via
        // extension fallback) AND `CDImage.flac.cue` exist alongside `CDImage.flac`.
        // Scanner MUST index ONLY the 3 virtual CUE tracks once — NEVER index `CDImage.flac` as
        // a 4th whole-image track, and NEVER duplicate the 3 tracks from the redundant `.cue`!
        let cue_body_wav = r#"PERFORMER "Pink Floyd"
TITLE "The Dark Side of the Moon"
FILE "CDImage.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Speak to Me"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Breathe"
    INDEX 01 00:00:15
  TRACK 03 AUDIO
    TITLE "On the Run"
    INDEX 01 00:00:35
"#;
        let cue_body_flac = cue_body_wav.replace("CDImage.wav", "CDImage.flac");
        fs::write(album_dir.join("CDImage.wav.cue"), cue_body_wav).unwrap();
        fs::write(album_dir.join("CDImage.flac.cue"), cue_body_flac).unwrap();

        let albums = lib.scan_album_folder(&album_dir).unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].track_count, 3);

        let tracks = lib.get_album_tracks(&albums[0].id).unwrap();
        assert_eq!(tracks.len(), 3);
        assert!(
            tracks.iter().all(|t| t.cue_path.is_some()),
            "whole backing image must NEVER be indexed as a standalone non-CUE track"
        );
        assert_eq!(tracks[0].title, "Speak to Me");
        assert_eq!(tracks[1].title, "Breathe");
        assert_eq!(tracks[2].title, "On the Run");
    }

    #[test]
    fn rf64_4gb_wav_and_odd_chunk_riff_aiff_headers_parse_accurately() {
        let tmp = TempDir::new().unwrap();

        // 1. RF64 WAV with odd-length 7-byte JUNK chunk (+ 1 alignment pad byte) and >4GB ds64 data size:
        //    96 kHz, 24-bit stereo (6 bytes/frame), 1,000,000,000 frames = 6,000,000,000 bytes (> 4 GiB),
        //    exact duration = 1,000,000,000 / 96,000 = 10416.666666... seconds.
        let rf64_path = tmp.path().join("master_rf64.wav");
        let frames_64: u64 = 1_000_000_000;
        let data_bytes_64: u64 = frames_64 * 6;
        let riff_size_64: u64 = data_bytes_64 + 88;
        let mut rf64 = Vec::new();
        rf64.extend_from_slice(b"RF64");
        rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rf64.extend_from_slice(b"WAVE");
        // ds64 chunk (28 bytes)
        rf64.extend_from_slice(b"ds64");
        rf64.extend_from_slice(&28u32.to_le_bytes());
        rf64.extend_from_slice(&riff_size_64.to_le_bytes());
        rf64.extend_from_slice(&data_bytes_64.to_le_bytes());
        rf64.extend_from_slice(&frames_64.to_le_bytes());
        rf64.extend_from_slice(&0u32.to_le_bytes());
        // Odd-sized JUNK chunk (7 bytes + 1 pad byte = 8 bytes)
        rf64.extend_from_slice(b"JUNK");
        rf64.extend_from_slice(&7u32.to_le_bytes());
        rf64.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 0]);
        // fmt chunk (24-bit 96 kHz stereo)
        rf64.extend_from_slice(b"fmt ");
        rf64.extend_from_slice(&16u32.to_le_bytes());
        rf64.extend_from_slice(&1u16.to_le_bytes());
        rf64.extend_from_slice(&2u16.to_le_bytes());
        rf64.extend_from_slice(&96_000u32.to_le_bytes());
        rf64.extend_from_slice(&(96_000u32 * 6).to_le_bytes());
        rf64.extend_from_slice(&6u16.to_le_bytes());
        rf64.extend_from_slice(&24u16.to_le_bytes());
        // data chunk (0xFFFFFFFF -> resolved from ds64)
        rf64.extend_from_slice(b"data");
        rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rf64.extend_from_slice(&[0u8; 24]);
        fs::write(&rf64_path, &rf64).unwrap();

        let probed_rf64 = probe_audio_file(&rf64_path, false);
        assert_eq!(probed_rf64.format, "WAV");
        assert_eq!(probed_rf64.sample_rate, 96_000);
        assert_eq!(probed_rf64.bit_depth, 24);
        assert_eq!(probed_rf64.channels, 2);
        let expected_dur = (frames_64 as f64) / 96_000.0;
        assert!(
            (probed_rf64.duration_secs - expected_dur).abs() < 1e-3,
            "RF64 >4GB duration mismatch: got {}, expected {}",
            probed_rf64.duration_secs,
            expected_dur
        );

        // 2. AIFF with odd-length 5-byte ANNO chunk (+ 1 alignment pad byte) before COMM & SSND
        let aiff_path = tmp.path().join("odd_chunk.aiff");
        let sr_96k: [u8; 10] = [0x40, 0x0F, 0xBB, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let mut aiff = Vec::new();
        aiff.extend_from_slice(b"FORM");
        aiff.extend_from_slice(&120u32.to_be_bytes());
        aiff.extend_from_slice(b"AIFF");
        // Odd ANNO chunk (5 bytes + 1 pad byte)
        aiff.extend_from_slice(b"ANNO");
        aiff.extend_from_slice(&5u32.to_be_bytes());
        aiff.extend_from_slice(b"HiRes\0");
        // COMM chunk: 2 ch, 96000 frames (1.0s), 24-bit, 96 kHz
        aiff.extend_from_slice(b"COMM");
        aiff.extend_from_slice(&18u32.to_be_bytes());
        aiff.extend_from_slice(&2u16.to_be_bytes());
        aiff.extend_from_slice(&96_000u32.to_be_bytes());
        aiff.extend_from_slice(&24u16.to_be_bytes());
        aiff.extend_from_slice(&sr_96k);
        // SSND chunk
        aiff.extend_from_slice(b"SSND");
        aiff.extend_from_slice(&32u32.to_be_bytes());
        aiff.extend_from_slice(&[0u8; 32]);
        fs::write(&aiff_path, &aiff).unwrap();

        let probed_aiff = parse_aiff_header(&aiff_path).expect("odd-chunk AIFF must parse");
        assert_eq!(probed_aiff.sample_rate, 96_000);
        assert_eq!(probed_aiff.bit_depth, 24);
        assert_eq!(probed_aiff.channels, 2);
        assert!((probed_aiff.duration_secs - 1.0).abs() < 1e-6);
    }

    #[test]
    fn browse_folders_and_collect_folder_playable_tracks_handle_hierarchy_and_fallback() {
        let tmp = TempDir::new().unwrap();
        let lib_root = tmp.path().join("HiResLibrary");
        let jazz_dir = lib_root.join("Jazz");
        let miles_dir = jazz_dir.join("Miles Davis - Kind of Blue");
        let rock_dir = lib_root.join("Rock");
        let scans_only_dir = miles_dir.join("Scans");
        let unindexed_dir = lib_root.join("Unindexed New Rip");

        fs::create_dir_all(&scans_only_dir).unwrap();
        fs::create_dir_all(&rock_dir).unwrap();
        fs::create_dir_all(&unindexed_dir).unwrap();

        // Indexed Jazz tracks + cover + Scans folder (no audio -> must not appear as audio subfolder)
        make_minimal_flac(&miles_dir.join("01 - So What.flac"));
        make_minimal_flac(&miles_dir.join("02 - Freddie Freeloader.flac"));
        let mut cover_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        cover_jpg.resize(6 * 1024, 0xAB);
        fs::write(miles_dir.join("cover.jpg"), &cover_jpg).unwrap();
        fs::write(scans_only_dir.join("booklet01.jpg"), &cover_jpg).unwrap();

        // Indexed Rock track
        make_minimal_flac(&rock_dir.join("01 - Time.flac"));

        let db = Database::new_in_memory().unwrap();
        let mut settings = AppSettings::default();
        settings.default_download_dir = lib_root.to_string_lossy().into_owned();
        settings.extra_library_dirs.clear();
        db.save_settings(&settings).unwrap();

        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        // Index only Jazz & Rock initially, leaving `Unindexed New Rip` untouched on disk
        lib.scan_album_folder(&jazz_dir).unwrap();
        lib.scan_album_folder(&rock_dir).unwrap();

        // Now drop an unindexed audio file inside `Unindexed New Rip`
        make_minimal_flac(&unindexed_dir.join("01 - Fresh Track.flac"));

        // 1. Roots overview (`folder_path = None`)
        let root_view = lib.browse_folders(None).unwrap();
        assert!(root_view.current_path.is_none());
        assert!(root_view.parent_path.is_none());
        assert_eq!(root_view.roots.len(), 1);
        assert_eq!(root_view.folders.len(), 1);
        let root_node = &root_view.folders[0];
        assert!(root_node.is_root);
        assert!(root_node.parent_path.is_none());
        assert_eq!(root_node.subfolder_count, 3); // Jazz, Rock, Unindexed New Rip
        assert_eq!(root_node.direct_track_count, 0);
        assert_eq!(root_node.total_track_count, 4); // 2 Jazz + 1 Rock + 1 Unindexed
        assert!(root_node.cover_path.is_some());

        // 2. Drill into root -> sees Jazz, Rock, Unindexed New Rip; parent_path == None (at root!)
        let level1 = lib
            .browse_folders(Some(&root_node.path))
            .unwrap();
        assert!(level1.current_path.is_some());
        assert!(
            level1.parent_path.is_none(),
            "At library root, parent_path must be None so UI jumps back to roots overview"
        );
        assert!(level1.tracks.is_empty());
        let level1_names: Vec<&str> = level1.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(level1_names, vec!["Jazz", "Rock", "Unindexed New Rip"]);
        let jazz_node = &level1.folders[0];
        assert!(!jazz_node.is_root);
        assert_eq!(jazz_node.subfolder_count, 1);
        assert_eq!(jazz_node.total_track_count, 2);
        assert!(jazz_node.cover_path.is_some());

        // 3. Drill into Jazz -> parent_path points back to lib_root; child is Miles Davis
        let level2 = lib.browse_folders(Some(&jazz_node.path)).unwrap();
        assert_eq!(level2.parent_path.as_deref(), Some(root_node.path.as_str()));
        assert_eq!(level2.folders.len(), 1);
        assert_eq!(level2.folders[0].name, "Miles Davis - Kind of Blue");
        assert_eq!(level2.folders[0].direct_track_count, 2);
        assert_eq!(level2.folders[0].total_track_count, 2);
        assert_eq!(
            level2.folders[0].subfolder_count, 0,
            "Pure image Scans/ folder must not be counted as audio subfolder"
        );

        // 4. Drill into album folder -> direct tracks sorted by (disc_no, track_no, file_path)
        let album_view = lib
            .browse_folders(Some(&level2.folders[0].path))
            .unwrap();
        assert_eq!(album_view.parent_path.as_deref(), Some(jazz_node.path.as_str()));
        assert!(album_view.folders.is_empty());
        assert_eq!(album_view.tracks.len(), 2);
        assert_eq!(album_view.tracks[0].track_no, 1);
        assert_eq!(album_view.tracks[0].title, "So What");
        assert_eq!(album_view.tracks[1].track_no, 2);
        assert_eq!(album_view.tracks[1].title, "Freddie Freeloader");

        // 5. collect_folder_playable_tracks on root returns all 3 indexed tracks in deterministic order
        let root_playable = lib
            .collect_folder_playable_tracks(&lib_root.to_string_lossy())
            .unwrap();
        assert_eq!(root_playable.len(), 3);
        assert_eq!(root_playable[0].title, "So What");
        assert_eq!(root_playable[1].title, "Freddie Freeloader");
        assert_eq!(root_playable[2].title, "Time");

        // 6. collect_folder_playable_tracks on unindexed folder falls back to probe_audio_file
        let unindexed_playable = lib
            .collect_folder_playable_tracks(&unindexed_dir.to_string_lossy())
            .unwrap();
        assert_eq!(unindexed_playable.len(), 1);
        assert_eq!(unindexed_playable[0].title, "Fresh Track");
        assert_eq!(unindexed_playable[0].format, "FLAC");
        assert_eq!(unindexed_playable[0].sample_rate, 96_000);
        assert_eq!(unindexed_playable[0].bit_depth, 24);
    }

    fn make_flac_with_vorbis_comments(path: &Path, comments: &[(&str, &str)]) {
        let mut vc = Vec::new();
        let vendor = b"HiResDeskTest";
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for (k, v) in comments {
            let entry = format!("{k}={v}");
            let eb = entry.as_bytes();
            vc.extend_from_slice(&(eb.len() as u32).to_le_bytes());
            vc.extend_from_slice(eb);
        }

        let mut buf = Vec::with_capacity(64 + 4 + vc.len());
        buf.extend_from_slice(b"fLaC");
        // STREAMINFO (not last: 0x00)
        buf.push(0x00);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 =
            ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        // VORBIS_COMMENT (last: 0x84)
        let vc_len = vc.len() as u32;
        buf.push(0x84);
        buf.push(((vc_len >> 16) & 0xFF) as u8);
        buf.push(((vc_len >> 8) & 0xFF) as u8);
        buf.push((vc_len & 0xFF) as u8);
        buf.extend_from_slice(&vc);

        fs::write(path, &buf).unwrap();
    }

    fn make_dsf_with_classical_id3v23(
        path: &Path,
        title: &str,
        artist: &str,
        album: &str,
        composer: &str,
        publisher: &str,
        catalog_no: &str,
        year: &str,
    ) {
        let mut frames = Vec::new();
        let push_text = |out: &mut Vec<u8>, id: &[u8; 4], val: &str| {
            let payload_len = 1 + val.len();
            out.extend_from_slice(id);
            out.extend_from_slice(&(payload_len as u32).to_be_bytes());
            out.extend_from_slice(&[0x00, 0x00]);
            out.push(0x00); // ISO-8859-1
            out.extend_from_slice(val.as_bytes());
        };
        push_text(&mut frames, b"TIT2", title);
        push_text(&mut frames, b"TPE1", artist);
        push_text(&mut frames, b"TALB", album);
        push_text(&mut frames, b"TCOM", composer);
        push_text(&mut frames, b"TPUB", publisher);
        push_text(&mut frames, b"TYER", year);

        // TXXX:CATALOGNUMBER
        let desc = b"CATALOGNUMBER";
        let txxx_len = 1 + desc.len() + 1 + catalog_no.len();
        frames.extend_from_slice(b"TXXX");
        frames.extend_from_slice(&(txxx_len as u32).to_be_bytes());
        frames.extend_from_slice(&[0x00, 0x00]);
        frames.push(0x00);
        frames.extend_from_slice(desc);
        frames.push(0x00);
        frames.extend_from_slice(catalog_no.as_bytes());

        let body_len = frames.len() as u32;
        let syncsafe = [
            ((body_len >> 21) & 0x7F) as u8,
            ((body_len >> 14) & 0x7F) as u8,
            ((body_len >> 7) & 0x7F) as u8,
            (body_len & 0x7F) as u8,
        ];
        let mut id3 = Vec::with_capacity(10 + frames.len());
        id3.extend_from_slice(b"ID3");
        id3.extend_from_slice(&[0x03, 0x00, 0x00]);
        id3.extend_from_slice(&syncsafe);
        id3.extend_from_slice(&frames);

        let metadata_pointer: u64 = 28 + 52 + 12;
        let total_size = metadata_pointer + (id3.len() as u64);
        let sample_rate: u32 = 2_822_400;
        let sample_count: u64 = (sample_rate as u64) * 60;

        let mut dsf = Vec::with_capacity(total_size as usize);
        dsf.extend_from_slice(b"DSD ");
        dsf.extend_from_slice(&28u64.to_le_bytes());
        dsf.extend_from_slice(&total_size.to_le_bytes());
        dsf.extend_from_slice(&metadata_pointer.to_le_bytes());

        dsf.extend_from_slice(b"fmt ");
        dsf.extend_from_slice(&52u64.to_le_bytes());
        dsf.extend_from_slice(&1u32.to_le_bytes());
        dsf.extend_from_slice(&0u32.to_le_bytes());
        dsf.extend_from_slice(&2u32.to_le_bytes());
        dsf.extend_from_slice(&2u32.to_le_bytes());
        dsf.extend_from_slice(&sample_rate.to_le_bytes());
        dsf.extend_from_slice(&1u32.to_le_bytes());
        dsf.extend_from_slice(&sample_count.to_le_bytes());
        dsf.extend_from_slice(&4096u32.to_le_bytes());
        dsf.extend_from_slice(&0u32.to_le_bytes());

        dsf.extend_from_slice(b"data");
        dsf.extend_from_slice(&12u64.to_le_bytes());
        dsf.extend_from_slice(&id3);

        fs::write(path, &dsf).unwrap();
    }

    #[test]
    fn v11_classical_metadata_extraction_flac_dsf_cue_and_backfill() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        // 1. FLAC with VorbisComments (COMPOSER, ORGANIZATION, CATALOGNUMBER, DATE)
        let flac_dir = tmp.path().join("Keith Jarrett - The Koln Concert");
        fs::create_dir_all(&flac_dir).unwrap();
        let flac_file = flac_dir.join("01 - Part I.flac");
        make_flac_with_vorbis_comments(
            &flac_file,
            &[
                ("TITLE", "Part I"),
                ("ARTIST", "Keith Jarrett"),
                ("ALBUM", "The Koln Concert"),
                ("COMPOSER", "Keith Jarrett"),
                ("ORGANIZATION", "ECM Records"),
                ("CATALOGNUMBER", "ECM 1064/65"),
                ("DATE", "1975-01-24"),
            ],
        );

        let probed_flac = probe_audio_file(&flac_file, false);
        assert_eq!(probed_flac.composer.as_deref(), Some("Keith Jarrett"));
        assert_eq!(probed_flac.label.as_deref(), Some("ECM Records"));
        assert_eq!(probed_flac.catalog_no.as_deref(), Some("ECM 1064/65"));
        assert_eq!(probed_flac.release_year, Some(1975));

        // 2. Sony DSF with trailing ID3v2.3 (TCOM, TPUB, TXXX:CATALOGNUMBER, TYER)
        let dsf_dir = tmp.path().join("Karajan - Mahler 5");
        fs::create_dir_all(&dsf_dir).unwrap();
        let dsf_file = dsf_dir.join("01 - Trauermarsch.dsf");
        make_dsf_with_classical_id3v23(
            &dsf_file,
            "I. Trauermarsch",
            "Berliner Philharmoniker",
            "Symphony No. 5",
            "Gustav Mahler",
            "Deutsche Grammophon",
            "DG 477 5569",
            "1973",
        );

        let probed_dsf = probe_audio_file(&dsf_file, false);
        assert_eq!(probed_dsf.composer.as_deref(), Some("Gustav Mahler"));
        assert_eq!(probed_dsf.label.as_deref(), Some("Deutsche Grammophon"));
        assert_eq!(probed_dsf.catalog_no.as_deref(), Some("DG 477 5569"));
        assert_eq!(probed_dsf.release_year, Some(1973));

        // 3. CUE sheet with REM COMPOSER / REM LABEL / REM CATALOGNUMBER / REM DATE + track SONGWRITER
        let cue_dir = tmp.path().join("Miles Davis - Kind of Blue");
        fs::create_dir_all(&cue_dir).unwrap();
        let cue_flac = cue_dir.join("KindOfBlue.flac");
        make_minimal_flac(&cue_flac);
        let cue_text = r#"REM COMPOSER "Miles Davis"
REM LABEL "Columbia / Blue Note"
REM CATALOGNUMBER "CS 8163"
REM DATE 1959
PERFORMER "Miles Davis"
TITLE "Kind of Blue"
FILE "KindOfBlue.flac" WAVE
  TRACK 01 AUDIO
    TITLE "So What"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Blue in Green"
    SONGWRITER "Bill Evans"
    INDEX 01 00:00:30
"#;
        fs::write(cue_dir.join("KindOfBlue.cue"), cue_text).unwrap();

        let scanned = lib.scan_album_folder(tmp.path()).unwrap();
        assert_eq!(scanned.len(), 3);

        let ecm_alb = db.list_local_albums(None, Some("ECM"), false).unwrap();
        assert_eq!(ecm_alb.len(), 1);
        assert_eq!(ecm_alb[0].label, "ECM Records");
        assert_eq!(ecm_alb[0].catalog_no, "ECM 1064/65");
        assert_eq!(ecm_alb[0].release_year, 1975);
        assert_eq!(ecm_alb[0].composer, "Keith Jarrett");

        let dg_alb = db.list_local_albums(None, Some("Mahler"), false).unwrap();
        assert_eq!(dg_alb.len(), 1);
        assert_eq!(dg_alb[0].label, "Deutsche Grammophon");
        assert_eq!(dg_alb[0].catalog_no, "DG 477 5569");
        assert_eq!(dg_alb[0].release_year, 1973);

        let kob_alb = db.list_local_albums(None, Some("1959"), false).unwrap();
        assert_eq!(kob_alb.len(), 1);
        assert_eq!(kob_alb[0].composer, "Miles Davis; Bill Evans");
        let kob_tracks = db.get_album_tracks(&kob_alb[0].id).unwrap();
        assert_eq!(kob_tracks[0].composer, "Miles Davis");
        assert_eq!(kob_tracks[1].composer, "Bill Evans");

        // 4. Test `backfill_classical_metadata_from_disk` on legacy empty album without touching user-edited album
        let legacy_id = ecm_alb[0].id.clone();
        let user_edited_id = dg_alb[0].id.clone();
        db.with_transaction(|tx| {
            tx.execute(
                "UPDATE local_albums SET composer = '', label = '', catalog_no = '', release_year = 0 WHERE id = ?1",
                rusqlite::params![legacy_id],
            )?;
            tx.execute(
                "UPDATE local_tracks SET composer = '' WHERE album_id = ?1",
                rusqlite::params![legacy_id],
            )?;
            tx.execute(
                "UPDATE local_albums SET label = 'User Custom DG' WHERE id = ?1",
                rusqlite::params![user_edited_id],
            )?;
            Ok(())
        })
        .unwrap();

        let backfilled_count = backfill_classical_metadata_from_disk(&db).unwrap();
        assert_eq!(backfilled_count, 1);

        let restored = db.get_local_album(&legacy_id).unwrap().unwrap();
        assert_eq!(restored.composer, "Keith Jarrett");
        assert_eq!(restored.label, "ECM Records");
        assert_eq!(restored.catalog_no, "ECM 1064/65");
        assert_eq!(restored.release_year, 1975);
        assert_eq!(
            db.get_album_tracks(&legacy_id).unwrap()[0].composer,
            "Keith Jarrett"
        );

        let preserved = db.get_local_album(&user_edited_id).unwrap().unwrap();
        assert_eq!(preserved.label, "User Custom DG");
    }

    #[test]
    fn sanitize_non_finite_track_timings_prevents_json_poison() {
        assert_eq!(sanitize_finite_nonneg_secs(f64::INFINITY), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(f64::NEG_INFINITY), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(f64::NAN), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(-15.0), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(0.0), 0.0);
        assert!((sanitize_finite_nonneg_secs(180.5) - 180.5).abs() < 1e-9);

        assert_eq!(sanitize_optional_finite_nonneg_secs(Some(f64::INFINITY)), None);
        assert_eq!(
            sanitize_optional_finite_nonneg_secs(Some(f64::NEG_INFINITY)),
            None
        );
        assert_eq!(sanitize_optional_finite_nonneg_secs(Some(f64::NAN)), None);
        assert_eq!(sanitize_optional_finite_nonneg_secs(Some(-1.0)), None);
        assert_eq!(sanitize_optional_finite_nonneg_secs(Some(0.0)), Some(0.0));
        assert_eq!(
            sanitize_optional_finite_nonneg_secs(Some(245.25)),
            Some(245.25)
        );

        // Verify CachedProbeMeta round-trip sanitizes non-finite durations.
        for bad_dur in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            let meta = AudioFileMeta {
                title: Some("Test".to_string()),
                artist: Some("Artist".to_string()),
                album: Some("Album".to_string()),
                track_no: Some(1),
                disc_no: Some(1),
                composer: None,
                label: None,
                catalog_no: None,
                release_year: None,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: bad_dur,
                bitrate_kbps: 2800,
                embedded_cover: None,
            };
            let cached = CachedProbeMeta::from_audio_meta(&meta, Some(false));
            assert_eq!(cached.duration_secs, 0.0);
            let restored = cached.into_audio_meta();
            assert_eq!(restored.duration_secs, 0.0);
        }

        let tracks = vec![
            LocalTrack {
                id: "t-inf".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Pos Inf".to_string(),
                artist: "Artist".to_string(),
                file_path: "01.flac".to_string(),
                start_secs: sanitize_finite_nonneg_secs(f64::INFINITY),
                end_secs: sanitize_optional_finite_nonneg_secs(Some(f64::INFINITY)),
                duration_secs: sanitize_finite_nonneg_secs(f64::INFINITY),
                format: "FLAC".to_string(),
                ..Default::default()
            },
            LocalTrack {
                id: "t-neginf".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Neg Inf".to_string(),
                artist: "Artist".to_string(),
                file_path: "02.flac".to_string(),
                start_secs: sanitize_finite_nonneg_secs(f64::NEG_INFINITY),
                end_secs: sanitize_optional_finite_nonneg_secs(Some(f64::NEG_INFINITY)),
                duration_secs: sanitize_finite_nonneg_secs(f64::NEG_INFINITY),
                format: "FLAC".to_string(),
                ..Default::default()
            },
            LocalTrack {
                id: "t-nan".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 3,
                title: "NaN".to_string(),
                artist: "Artist".to_string(),
                file_path: "03.flac".to_string(),
                start_secs: sanitize_finite_nonneg_secs(f64::NAN),
                end_secs: sanitize_optional_finite_nonneg_secs(Some(f64::NAN)),
                duration_secs: sanitize_finite_nonneg_secs(f64::NAN),
                format: "FLAC".to_string(),
                ..Default::default()
            },
            LocalTrack {
                id: "t-valid".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 4,
                title: "Valid".to_string(),
                artist: "Artist".to_string(),
                file_path: "04.flac".to_string(),
                start_secs: sanitize_finite_nonneg_secs(12.5),
                end_secs: sanitize_optional_finite_nonneg_secs(Some(193.0)),
                duration_secs: sanitize_finite_nonneg_secs(180.5),
                format: "FLAC".to_string(),
                ..Default::default()
            },
        ];

        let total_duration_secs = sum_finite_track_durations(&tracks);
        assert!((total_duration_secs - 180.5).abs() < 1e-9);

        // Verify sum overflow to Infinity also sanitizes cleanly.
        let overflow_tracks = vec![
            LocalTrack {
                id: "ov-1".to_string(),
                duration_secs: f64::MAX / 1.5,
                ..Default::default()
            },
            LocalTrack {
                id: "ov-2".to_string(),
                duration_secs: f64::MAX / 1.5,
                ..Default::default()
            },
        ];
        assert_eq!(sum_finite_track_durations(&overflow_tracks), 0.0);

        let album = LocalAlbum {
            id: "alb-1".to_string(),
            title: "Sanitized Album".to_string(),
            artist: "Artist".to_string(),
            format_badge: "FLAC 24/96".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: r"E:\Music\Sanitized".to_string(),
            track_count: tracks.len() as u32,
            total_duration_secs,
            ..Default::default()
        };

        let tracks_json = serde_json::to_string(&tracks)
            .expect("sanitized LocalTrack list must serialize to valid JSON");
        let parsed_tracks: Vec<LocalTrack> = serde_json::from_str(&tracks_json)
            .expect("sanitized LocalTrack JSON must round-trip without null f64 poison");
        assert_eq!(parsed_tracks.len(), 4);
        assert!((parsed_tracks[3].duration_secs - 180.5).abs() < 1e-9);
        assert_eq!(parsed_tracks[3].end_secs, Some(193.0));

        let album_json = serde_json::to_string(&album)
            .expect("sanitized LocalAlbum must serialize to valid JSON");
        let parsed_album: LocalAlbum = serde_json::from_str(&album_json)
            .expect("sanitized LocalAlbum JSON must round-trip without null f64 poison");
        assert!((parsed_album.total_duration_secs - 180.5).abs() < 1e-9);
    }

    fn make_minimal_pcm_wav(path: &Path, sample_rate: u32, bit_depth: u16, frames: u32) {
        let channels: u16 = 2;
        let bytes_per_sample = bit_depth / 8;
        let block_align = channels * bytes_per_sample;
        let byte_rate = sample_rate * (block_align as u32);
        let data_bytes = frames * (block_align as u32);
        let riff_size = 36u32 + data_bytes;

        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bit_depth.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        buf.resize(44 + data_bytes as usize, 0u8);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn may_have_appledouble_header_skips_normal_cue_and_audio_files() {
        assert!(may_have_appledouble_header(
            Path::new("._foo.flac"),
            500_000,
            false
        ));
        assert!(may_have_appledouble_header(
            Path::new("._foo.cue"),
            500,
            true
        ));
        assert!(may_have_appledouble_header(
            Path::new("album.cue"),
            64,
            true
        ));
        assert!(may_have_appledouble_header(
            Path::new("album.cue"),
            128,
            true
        ));
        assert!(!may_have_appledouble_header(
            Path::new("album.cue"),
            200,
            true
        ));
        assert!(!may_have_appledouble_header(
            Path::new("01 - Normal.flac"),
            500 * 1024,
            false
        ));
        assert!(may_have_appledouble_header(
            Path::new("tiny.flac"),
            2 * 1024,
            false
        ));
        assert!(may_have_appledouble_header(
            Path::new("tiny_edge.flac"),
            4096,
            false
        ));
        assert!(!may_have_appledouble_header(
            Path::new("normal_edge.flac"),
            4097,
            false
        ));
        assert!(!may_have_appledouble_header(
            Path::new("sub4.flac"),
            3,
            false
        ));
        assert!(!may_have_appledouble_header(
            Path::new("sub4.cue"),
            3,
            true
        ));

        // Verify a renamed >128B AppleDouble `.cue` file is safely skipped in-memory in Phase 2
        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("Artist - Renamed Cue AppleDouble");
        fs::create_dir_all(&album_dir).unwrap();
        make_minimal_pcm_wav(&album_dir.join("01 - Real Track.wav"), 44_100, 16, 4_410);
        let mut fake_cue = vec![0u8; 256];
        fake_cue[0..4].copy_from_slice(&APPLEDOUBLE_MAGIC);
        fs::write(album_dir.join("ghost_renamed.cue"), &fake_cue).unwrap();

        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db, tmp.path().join("covers"));
        let scanned = lib.scan_album_folder(&album_dir).unwrap();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].track_count, 1);
    }

    #[test]
    fn incremental_hot_rescan_short_circuits_unchanged_dirs_and_detects_cover_or_file_edits() {
        let tmp = TempDir::new().unwrap();
        let lib_root = tmp.path().join("Library");
        fs::create_dir_all(&lib_root).unwrap();

        let mut album_dirs: Vec<PathBuf> = Vec::with_capacity(20);
        for i in 1..=20u32 {
            let dir = lib_root.join(format!("Artist {i:02} - Album {i:02}"));
            fs::create_dir_all(&dir).unwrap();
            make_minimal_pcm_wav(
                &dir.join(format!("01 - Track {i:02}.wav")),
                44_100,
                16,
                4_410,
            );
            album_dirs.push(dir);
        }

        let db = Database::new_in_memory().unwrap();
        let mut settings = AppSettings::default();
        settings.default_download_dir = lib_root.to_string_lossy().into_owned();
        settings.extra_library_dirs.clear();
        db.save_settings(&settings).unwrap();

        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        // 1. Cold scan populates SQLite albums, probe cache, and scan_dir_cache
        let cold_start = Instant::now();
        let cold = lib.scan_all().unwrap();
        let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(cold.albums_count, 20);
        assert_eq!(cold.tracks_count, 20);
        assert_eq!(lib.last_scan_skipped_dirs(), 0);
        let dir_cache = db.load_scan_dir_cache_map().unwrap();
        assert_eq!(dir_cache.len(), 20);

        // 2. Hot rescan: all 20 dirs unchanged -> 0 probe cache rows loaded, 20 dirs skipped
        let hot_start = Instant::now();
        let hot = lib.scan_all().unwrap();
        let hot_ms = hot_start.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "[v16-scanner-bench] 20 dirs: cold={cold_ms:.2}ms vs hot={hot_ms:.2}ms (loaded_probe_rows={}, skipped_dirs={})",
            lib.last_scan_loaded_probe_rows(),
            lib.last_scan_skipped_dirs()
        );
        assert_eq!(hot.albums_count, 20);
        assert_eq!(hot.tracks_count, 20);
        assert_eq!(lib.last_scan_loaded_probe_rows(), 0);
        assert_eq!(lib.last_scan_skipped_dirs(), 20);

        // 3. Add cover.jpg to dir #1 AND modify audio file in dir #2 -> ONLY 2 dirs re-indexed (18 skipped!)
        let cover_dir = &album_dirs[0];
        let added_cover = cover_dir.join("cover.jpg");
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpg.resize(6 * 1024, 0xAB);
        fs::write(&added_cover, &jpg).unwrap();

        let edited_dir = &album_dirs[1];
        let edited_wav = edited_dir.join("01 - Track 02.wav");
        make_minimal_pcm_wav(&edited_wav, 96_000, 24, 9_600);

        let edited = lib.scan_all().unwrap();
        assert_eq!(edited.albums_count, 20);
        assert_eq!(edited.tracks_count, 20);
        assert_eq!(lib.last_scan_skipped_dirs(), 18);
        assert_eq!(lib.last_scan_loaded_probe_rows(), 2);

        let all_albums = db.list_local_albums(None, None, false).unwrap();
        let alb1 = all_albums
            .iter()
            .find(|a| normalize_path_key(Path::new(&a.folder_path)) == normalize_path_key(cover_dir))
            .expect("dir #1 album should exist");
        assert_eq!(
            alb1.cover_path.as_deref(),
            Some(added_cover.to_string_lossy().as_ref())
        );
        assert!(alb1.cover_updated_at > 0);

        let alb2 = all_albums
            .iter()
            .find(|a| {
                normalize_path_key(Path::new(&a.folder_path)) == normalize_path_key(edited_dir)
            })
            .expect("dir #2 album should exist");
        assert_eq!(alb2.sample_rate, 96_000);
        assert_eq!(alb2.bit_depth, 24);
        assert_eq!(alb2.format_badge, "WAV 24bit/96kHz");

        // 4. Subsequent hot rescan skips all 20 dirs again with 0 probe rows loaded
        let hot2 = lib.scan_all().unwrap();
        assert_eq!(hot2.albums_count, 20);
        assert_eq!(lib.last_scan_skipped_dirs(), 20);
        assert_eq!(lib.last_scan_loaded_probe_rows(), 0);
    }

    #[test]
    fn scan_all_prunes_deleted_folders_and_deleted_cue_ghost_tracks() {
        let tmp = TempDir::new().unwrap();
        let lib_root = tmp.path().join("Library");
        let ghost_cover_dir = lib_root.join("Artist One - Ghost Cover Only");
        let deleted_dir = lib_root.join("Artist Two - Deleted Folder");
        let cue_dir = lib_root.join("Artist Three - Cue Album");
        fs::create_dir_all(&ghost_cover_dir).unwrap();
        fs::create_dir_all(&deleted_dir).unwrap();
        fs::create_dir_all(&cue_dir).unwrap();

        // Album 1: audio + cover.jpg (audio will be deleted leaving cover.jpg behind)
        let ghost_wav = ghost_cover_dir.join("01 - Vanishing.wav");
        make_minimal_pcm_wav(&ghost_wav, 44_100, 16, 4_410);
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpg.resize(6 * 1024, 0xCD);
        fs::write(ghost_cover_dir.join("cover.jpg"), &jpg).unwrap();

        // Album 2: entire folder will be deleted
        make_minimal_pcm_wav(&deleted_dir.join("01 - Gone.wav"), 44_100, 16, 4_410);

        // Album 3: CUE-based album (3 virtual tracks referencing CDImage.wav)
        let cue_wav = cue_dir.join("CDImage.wav");
        make_minimal_pcm_wav(&cue_wav, 44_100, 16, 88_200);
        let cue_path = cue_dir.join("CDImage.cue");
        let cue_body = r#"PERFORMER "Artist Three"
TITLE "Cue Album"
FILE "CDImage.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Movement I"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Movement II"
    INDEX 01 00:00:35
  TRACK 03 AUDIO
    TITLE "Movement III"
    INDEX 01 00:01:10
"#;
        fs::write(&cue_path, cue_body).unwrap();

        let db = Database::new_in_memory().unwrap();
        let mut settings = AppSettings::default();
        settings.default_download_dir = lib_root.to_string_lossy().into_owned();
        settings.extra_library_dirs.clear();
        db.save_settings(&settings).unwrap();

        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let initial = lib.scan_all().unwrap();
        assert_eq!(initial.albums_count, 3);
        assert_eq!(initial.tracks_count, 5);

        let initial_albums = db.list_local_albums(None, None, false).unwrap();
        let ghost_alb_id = initial_albums
            .iter()
            .find(|a| {
                normalize_path_key(Path::new(&a.folder_path))
                    == normalize_path_key(&ghost_cover_dir)
            })
            .expect("ghost album should exist initially")
            .id
            .clone();
        let deleted_alb_id = initial_albums
            .iter()
            .find(|a| {
                normalize_path_key(Path::new(&a.folder_path)) == normalize_path_key(&deleted_dir)
            })
            .expect("deleted folder album should exist initially")
            .id
            .clone();
        let cue_alb_id = initial_albums
            .iter()
            .find(|a| normalize_path_key(Path::new(&a.folder_path)) == normalize_path_key(&cue_dir))
            .expect("cue album should exist initially")
            .id
            .clone();
        let initial_cue_tracks = lib.get_album_tracks(&cue_alb_id).unwrap();
        assert_eq!(initial_cue_tracks.len(), 3);
        assert!(initial_cue_tracks.iter().all(|t| t.cue_path.is_some()));

        // Delete Album 1's audio (leaving cover.jpg), Album 2's folder, and Album 3's `.cue` (leaving CDImage.wav)
        fs::remove_file(&ghost_wav).unwrap();
        fs::remove_dir_all(&deleted_dir).unwrap();
        fs::remove_file(&cue_path).unwrap();

        let after_scan = lib.scan_all().unwrap();
        assert_eq!(after_scan.albums_count, 1);
        assert_eq!(after_scan.tracks_count, 1);
        assert!(db.get_local_album(&ghost_alb_id).unwrap().is_none());
        assert!(db.get_local_album(&deleted_alb_id).unwrap().is_none());

        let remaining_tracks = lib.get_album_tracks(&cue_alb_id).unwrap();
        assert_eq!(remaining_tracks.len(), 1);
        assert!(
            remaining_tracks.iter().all(|t| t.cue_path.is_none()),
            "orphaned virtual CUE tracks must be replaced cleanly after .cue deletion"
        );

        // Also directly test `prune_missing_entries()` when a `.cue` sheet is deleted while backing `.wav` remains
        let direct_cue_dir = lib_root.join("Artist Four - Direct Prune Cue");
        fs::create_dir_all(&direct_cue_dir).unwrap();
        make_minimal_pcm_wav(&direct_cue_dir.join("Disc.wav"), 44_100, 16, 88_200);
        let direct_cue_path = direct_cue_dir.join("Disc.cue");
        let direct_cue_body = cue_body.replace("CDImage.wav", "Disc.wav");
        fs::write(&direct_cue_path, direct_cue_body).unwrap();

        let rescan_with_cue = lib.scan_all().unwrap();
        assert_eq!(rescan_with_cue.albums_count, 2);
        let direct_alb_id = db
            .list_local_albums(None, None, false)
            .unwrap()
            .into_iter()
            .find(|a| {
                normalize_path_key(Path::new(&a.folder_path))
                    == normalize_path_key(&direct_cue_dir)
            })
            .expect("direct cue album should exist")
            .id;
        assert_eq!(lib.get_album_tracks(&direct_alb_id).unwrap().len(), 3);

        fs::remove_file(&direct_cue_path).unwrap();
        let pruned = lib.prune_missing_entries().unwrap();
        assert_eq!(pruned.removed_tracks, 3);
        assert_eq!(pruned.removed_albums, 1);
        assert!(db.get_local_album(&direct_alb_id).unwrap().is_none());
    }

    #[test]
    fn test_fast_walked_path_key_matches_normalize_path_key() {
        let tmp = TempDir::new().unwrap();
        let raw_root = tmp.path().join("HiRes_Library [Root]");
        fs::create_dir_all(&raw_root).unwrap();
        let canon_root_key = normalize_path_key(&raw_root);

        // Root itself
        assert_eq!(
            fast_walked_path_key(&raw_root, &raw_root, &canon_root_key),
            normalize_path_key(&raw_root)
        );

        let sample_files = [
            raw_root
                .join("Artist One - Plain ASCII")
                .join("01 - Track One.wav"),
            raw_root
                .join("坂本龍一 - 戦場のメリークリスマス [DSD]")
                .join("01 曲目 (Été) テスト.flac"),
            raw_root
                .join("Miles Davis - Kind of Blue [24bit 96kHz] (Remaster)")
                .join("Disc 01")
                .join("02 - Freddie Freeloader [Master].wav"),
            raw_root
                .join("Classical")
                .join("Mahler")
                .join("Symphony No. 5 [DG]")
                .join("artwork")
                .join("Booklet_01.jpg"),
            raw_root
                .join("Artist ~ Bonus")
                .join("01 ~ ShortNameFallback.wav"),
        ];

        for file_path in &sample_files {
            if let Some(parent) = file_path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(file_path, b"test-payload").unwrap();
        }

        // Verify every walked directory and file matches normalize_path_key byte-for-byte
        let mut checked_walked = 0usize;
        for entry in WalkDir::new(&raw_root)
            .follow_links(false)
            .into_iter()
            .flatten()
        {
            let p = entry.path();
            assert_eq!(
                fast_walked_path_key(p, &raw_root, &canon_root_key),
                normalize_path_key(p),
                "fast_walked_path_key mismatch for '{}'",
                p.display()
            );
            checked_walked += 1;
        }
        assert!(checked_walked >= sample_files.len() + 1);

        // Explicit fallback checks: '~' short-name marker, parent '..' traversal, and outside root
        let tilde_file = &sample_files[4];
        assert_eq!(
            fast_walked_path_key(tilde_file, &raw_root, &canon_root_key),
            normalize_path_key(tilde_file)
        );

        let parent_traversal = raw_root
            .join("Artist One - Plain ASCII")
            .join("..")
            .join("Artist One - Plain ASCII")
            .join("01 - Track One.wav");
        assert_eq!(
            fast_walked_path_key(&parent_traversal, &raw_root, &canon_root_key),
            normalize_path_key(&parent_traversal)
        );

        let outside_dir = tmp.path().join("Outside_Root");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_file = outside_dir.join("external.wav");
        fs::write(&outside_file, b"outside").unwrap();
        assert_eq!(
            fast_walked_path_key(&outside_file, &raw_root, &canon_root_key),
            normalize_path_key(&outside_file)
        );
    }

    #[test]
    fn test_valid_audio_dir_entry_and_appledouble_filtering() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("AppleDouble_Filter_Test");
        fs::create_dir_all(&dir).unwrap();

        let valid_wav = dir.join("01 - Real.wav");
        make_minimal_pcm_wav(&valid_wav, 44_100, 16, 4_410);
        let valid_len = fs::metadata(&valid_wav).unwrap().len();

        let ad_sidecar = dir.join("._01 - Real.wav");
        let mut ad_bytes = vec![0u8; 256];
        ad_bytes[0..4].copy_from_slice(&APPLEDOUBLE_MAGIC);
        fs::write(&ad_sidecar, &ad_bytes).unwrap();

        let renamed_ad_flac = dir.join("renamed_ghost.flac");
        fs::write(&renamed_ad_flac, &ad_bytes).unwrap();

        let sidecar_lrc = dir.join("01 - Real.lrc");
        fs::write(&sidecar_lrc, b"[00:00.00]Lyrics").unwrap();

        assert!(is_valid_audio_dir_entry(&valid_wav, true, Some(valid_len)));
        assert!(!is_valid_audio_dir_entry(&valid_wav, false, Some(valid_len)));
        assert!(!is_valid_audio_dir_entry(&ad_sidecar, true, Some(256)));
        assert!(!is_valid_audio_dir_entry(&renamed_ad_flac, true, Some(256)));
        assert!(!is_valid_audio_dir_entry(&sidecar_lrc, true, Some(16)));

        assert!(is_valid_audio_candidate_file(&valid_wav));
        assert!(!is_valid_audio_candidate_file(&ad_sidecar));
        assert!(!is_valid_audio_candidate_file(&renamed_ad_flac));
        assert!(!is_valid_audio_candidate_file(&sidecar_lrc));
        assert!(!is_valid_audio_candidate_file(&dir));

        let (direct_count, _) = count_direct_audio_files(&dir);
        assert_eq!(direct_count, 1);
        assert!(dir_contains_supported_audio(&dir));

        // Directory with ONLY AppleDouble fake audio must report false
        let fake_only_dir = tmp.path().join("Only_AppleDouble");
        fs::create_dir_all(&fake_only_dir).unwrap();
        fs::write(fake_only_dir.join("ghost.flac"), &ad_bytes).unwrap();
        fs::write(fake_only_dir.join("._ghost.wav"), &ad_bytes).unwrap();
        assert!(!dir_contains_supported_audio(&fake_only_dir));
    }

    #[test]
    fn test_v17_bench_50_album_dirs_discovery_and_hot_rescan() {
        let tmp = TempDir::new().unwrap();
        let lib_root = tmp.path().join("BenchLibrary50");
        fs::create_dir_all(&lib_root).unwrap();

        let mut valid_jpg = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
        valid_jpg.resize(6 * 1024, 0xAB);
        let jpg_len = valid_jpg.len();
        valid_jpg[jpg_len - 2] = 0xFF;
        valid_jpg[jpg_len - 1] = 0xD9;

        let mut album_dirs: Vec<PathBuf> = Vec::with_capacity(50);
        for i in 1..=50u32 {
            let dir = lib_root.join(format!("Artist {i:02} - Album {i:02}"));
            fs::create_dir_all(&dir).unwrap();
            make_minimal_pcm_wav(
                &dir.join(format!("01 - Opening {i:02}.wav")),
                44_100,
                16,
                4_410,
            );
            make_minimal_pcm_wav(
                &dir.join(format!("02 - Finale {i:02}.wav")),
                44_100,
                16,
                4_410,
            );
            fs::write(dir.join("cover.jpg"), &valid_jpg).unwrap();
            fs::write(
                dir.join(format!("01 - Opening {i:02}.lrc")),
                b"[00:00.00]Benchmark lyric line\n",
            )
            .unwrap();
            fs::write(dir.join("eac_rip.log"), b"Exact Audio Copy V1.6 log\n").unwrap();
            fs::write(dir.join("info.txt"), b"Hi-Res release notes\n").unwrap();
            fs::write(dir.join("booklet.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();
            album_dirs.push(dir);
        }

        let db = Database::new_in_memory().unwrap();
        let mut settings = AppSettings::default();
        settings.default_download_dir = lib_root.to_string_lossy().into_owned();
        settings.extra_library_dirs.clear();
        db.save_settings(&settings).unwrap();

        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let cold_start = Instant::now();
        let cold = lib.scan_all().unwrap();
        let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(cold.albums_count, 50);
        assert_eq!(cold.tracks_count, 100);
        assert_eq!(lib.last_scan_skipped_dirs(), 0);

        let albums = db.list_local_albums(None, None, false).unwrap();
        assert_eq!(albums.len(), 50);
        let covers_count = albums
            .iter()
            .filter(|a| {
                a.cover_path
                    .as_deref()
                    .is_some_and(|p| p.ends_with("cover.jpg"))
            })
            .count();
        assert_eq!(covers_count, 50);

        let hot_start = Instant::now();
        let hot = lib.scan_all().unwrap();
        let hot_ms = hot_start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(hot.albums_count, 50);
        assert_eq!(hot.tracks_count, 100);
        assert_eq!(lib.last_scan_skipped_dirs(), 50);
        assert_eq!(lib.last_scan_loaded_probe_rows(), 0);

        let cover_start = Instant::now();
        let mut found_covers = 0usize;
        for dir in &album_dirs {
            if find_folder_cover(dir).is_some() {
                found_covers += 1;
            }
        }
        let cover_ms = cover_start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(found_covers, 50);

        eprintln!(
            "[BENCH-V17-SCAN] 50 album dirs (100 wav + 50 cover.jpg + 200 sidecars): cold={cold_ms:.2}ms, hot={hot_ms:.2}ms, find_folder_cover_x50={cover_ms:.2}ms, skipped_dirs={}, loaded_probe_rows={}",
            lib.last_scan_skipped_dirs(),
            lib.last_scan_loaded_probe_rows()
        );
    }
}
