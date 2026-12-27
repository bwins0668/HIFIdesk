use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, Tag, TagExt, TagType};
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Partial tag update applied to a local or staged DAP audio file.
#[derive(Debug, Clone, Default)]
pub struct AudioTagPatch {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
}

impl AudioTagPatch {
    pub fn is_empty(&self) -> bool {
        self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none()
            && self
                .artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self.track_no.filter(|&n| n > 0).is_none()
            && self.disc_no.filter(|&n| n > 0).is_none()
    }
}

/// Metadata probed purely from the leading byte prefix of an audio stream (e.g. 256 KiB over MTP).
#[derive(Debug, Clone, Default)]
pub struct ProbedStreamMeta {
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub embedded_cover: Option<(Vec<u8>, &'static str)>,
    pub needed_cover_prefix_bytes: Option<usize>,
}

const MAX_EMBEDDED_COVER_PREFIX_BYTES: usize = 3 * 1024 * 1024;
const MAX_VALID_COVER_BYTES: usize = 15 * 1024 * 1024;

/// Validate image bytes directly via magic bytes (`jpg` / `png` / `webp`).
/// Returns `None` if bytes are too small, oversized, or do not start with valid JPEG/PNG/WebP headers.
pub fn detect_valid_image_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 16 || bytes.len() > MAX_VALID_COVER_BYTES {
        return None;
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("jpg");
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return Some("png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// Probe exact audio specifications (`sample_rate`, `bit_depth`, `channels`, `duration_secs`,
/// `bitrate_kbps`), text tags, and embedded artwork purely from a leading byte prefix
/// (typically 256 KiB read over WPD/MTP without downloading the entire file).
pub fn probe_audio_header_prefix(
    prefix: &[u8],
    total_file_size: u64,
    file_name: &str,
) -> Option<ProbedStreamMeta> {
    if prefix.len() < 12 {
        return None;
    }
    // Reject macOS AppleDouble resource fork files immediately (`00 05 16 07`).
    if prefix.starts_with(&[0x00, 0x05, 0x16, 0x07]) {
        return None;
    }

    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    // 1. FLAC (native `fLaC` or ID3v2-prefixed `fLaC`)
    if prefix.starts_with(b"fLaC") {
        return parse_flac_prefix(prefix, 0, total_file_size);
    }
    if prefix.starts_with(b"ID3") {
        let id3_len = id3v2_total_size(prefix).unwrap_or(0);
        if id3_len > 0 && id3_len + 4 <= prefix.len() && &prefix[id3_len..id3_len + 4] == b"fLaC" {
            let mut meta = parse_flac_prefix(prefix, id3_len, total_file_size)?;
            if meta.embedded_cover.is_none() || meta.title.is_none() {
                merge_id3v2_into_probed(&prefix[..id3_len], &mut meta);
            }
            return Some(meta);
        }
    }

    // 2. WAV (`RIFF....WAVE`)
    if &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WAVE" {
        return parse_wav_prefix(prefix, total_file_size);
    }

    // 3. Sony DSF (`DSD `)
    if &prefix[0..4] == b"DSD " {
        return parse_dsf_prefix(prefix);
    }

    // 4. Philips DSDIFF (`FRM8....DSD `)
    if prefix.len() >= 16 && &prefix[0..4] == b"FRM8" && &prefix[12..16] == b"DSD " {
        return parse_dff_prefix(prefix, total_file_size);
    }

    // 5. MP3 (`ID3` tag or MPEG frame sync)
    if ext == "mp3" || prefix.starts_with(b"ID3") {
        if let Some(meta) = parse_mp3_prefix(prefix, total_file_size) {
            return Some(meta);
        }
    }

    // 6. OGG / OPUS (`OggS`)
    if &prefix[0..4] == b"OggS" {
        if let Some(meta) = parse_ogg_prefix(prefix, total_file_size) {
            return Some(meta);
        }
    }

    // 7. M4A / ALAC / AAC / AIFF / APE / WV / fallback via `lofty` cursor probe
    if let Some(meta) = parse_lofty_prefix(prefix, total_file_size) {
        return Some(meta);
    }

    // Last-chance raw MPEG frame sync scan for extensionless MP3 streams
    if ext != "mp3" {
        if let Some(meta) = parse_mp3_prefix(prefix, total_file_size) {
            return Some(meta);
        }
    }

    None
}

fn id3v2_total_size(buf: &[u8]) -> Option<usize> {
    if buf.len() < 10 || &buf[0..3] != b"ID3" {
        return None;
    }
    if (buf[6] | buf[7] | buf[8] | buf[9]) & 0x80 != 0 {
        return None;
    }
    let body = ((buf[6] as usize) << 21)
        | ((buf[7] as usize) << 14)
        | ((buf[8] as usize) << 7)
        | (buf[9] as usize);
    let footer = if (buf[5] & 0x10) != 0 { 10 } else { 0 };
    10usize.checked_add(body)?.checked_add(footer)
}

fn merge_id3v2_into_probed(id3_slice: &[u8], meta: &mut ProbedStreamMeta) {
    let Some(tag) = parse_id3v2_tag_from_slice(id3_slice) else {
        return;
    };
    if meta.title.is_none() {
        meta.title = tag
            .title()
            .map(|s| sanitize_tag_text(s.as_ref()))
            .filter(|s| !s.is_empty());
    }
    if meta.artist.is_none() {
        meta.artist = tag
            .artist()
            .map(|s| sanitize_tag_text(s.as_ref()))
            .filter(|s| !s.is_empty());
    }
    if meta.album.is_none() {
        meta.album = tag
            .album()
            .map(|s| sanitize_tag_text(s.as_ref()))
            .filter(|s| !s.is_empty());
    }
    if meta.embedded_cover.is_none() {
        let pic_opt = tag
            .get_picture_type(PictureType::CoverFront)
            .or_else(|| tag.pictures().first());
        if let Some(pic) = pic_opt {
            if let Some(ext) = detect_valid_image_magic(pic.data()) {
                meta.embedded_cover = Some((pic.data().to_vec(), ext));
            }
        }
    }
}

fn parse_flac_prefix(
    prefix: &[u8],
    flac_offset: usize,
    total_file_size: u64,
) -> Option<ProbedStreamMeta> {
    let mut pos = flac_offset.checked_add(4)?;
    let mut meta = ProbedStreamMeta::default();
    let mut got_front_cover = false;
    let mut album_artist: Option<String> = None;

    while pos + 4 <= prefix.len() {
        let header_byte = prefix[pos];
        let is_last = (header_byte & 0x80) != 0;
        let block_type = header_byte & 0x7F;
        if block_type == 127 {
            break;
        }
        let block_len = ((prefix[pos + 1] as usize) << 16)
            | ((prefix[pos + 2] as usize) << 8)
            | (prefix[pos + 3] as usize);
        let data_start = pos + 4;
        let Some(block_end) = data_start.checked_add(block_len) else {
            break;
        };

        match block_type {
            // STREAMINFO
            0 => {
                if block_len >= 34 && block_end <= prefix.len() {
                    let block = &prefix[data_start..block_end];
                    let packed = u64::from_be_bytes(block[10..18].try_into().ok()?);
                    let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
                    let channels = (((packed >> 41) & 0x7) as u16) + 1;
                    let bit_depth = (((packed >> 36) & 0x1F) as u16) + 1;
                    let total_samples = packed & 0xF_FFFF_FFFF;

                    meta.sample_rate = sample_rate;
                    meta.channels = channels;
                    meta.bit_depth = bit_depth;

                    if sample_rate > 0 && total_samples > 0 {
                        let dur = (total_samples as f64) / (sample_rate as f64);
                        meta.duration_secs = dur;
                        if total_file_size > 0 && dur > 0.0 {
                            meta.bitrate_kbps =
                                (((total_file_size as f64) * 8.0) / dur / 1000.0).round() as u32;
                        }
                    }
                }
            }
            // VORBIS_COMMENT
            4 => {
                if block_end <= prefix.len() {
                    parse_vorbis_comment_block(
                        &prefix[data_start..block_end],
                        &mut meta,
                        &mut album_artist,
                    );
                }
            }
            // PICTURE
            6 => {
                if block_end <= prefix.len() {
                    if let Some((pic_type, img_bytes, img_ext)) =
                        parse_flac_picture_block(&prefix[data_start..block_end])
                    {
                        if pic_type == 3 || (!got_front_cover && meta.embedded_cover.is_none()) {
                            meta.embedded_cover = Some((img_bytes, img_ext));
                            if pic_type == 3 {
                                got_front_cover = true;
                            }
                        }
                    }
                } else {
                    if meta.embedded_cover.is_none()
                        && block_end <= MAX_EMBEDDED_COVER_PREFIX_BYTES
                        && meta.needed_cover_prefix_bytes.is_none()
                    {
                        meta.needed_cover_prefix_bytes = Some(block_end);
                    }
                    break;
                }
            }
            _ => {}
        }

        if is_last || block_end > prefix.len() {
            break;
        }
        pos = block_end;
    }

    if meta.artist.is_none() {
        meta.artist = album_artist;
    }

    if meta.sample_rate > 0 {
        Some(meta)
    } else {
        None
    }
}

fn parse_vorbis_comment_block(
    block: &[u8],
    meta: &mut ProbedStreamMeta,
    album_artist: &mut Option<String>,
) {
    if block.len() < 8 {
        return;
    }
    let vendor_len = u32::from_le_bytes([block[0], block[1], block[2], block[3]]) as usize;
    let Some(mut p) = 4usize.checked_add(vendor_len) else {
        return;
    };
    if p + 4 > block.len() {
        return;
    }
    let count = u32::from_le_bytes([block[p], block[p + 1], block[p + 2], block[p + 3]]) as usize;
    p += 4;

    for _ in 0..count.min(256) {
        if p + 4 > block.len() {
            break;
        }
        let clen = u32::from_le_bytes([block[p], block[p + 1], block[p + 2], block[p + 3]]) as usize;
        p += 4;
        let Some(end) = p.checked_add(clen) else {
            break;
        };
        if end > block.len() {
            break;
        }
        if let Ok(entry) = std::str::from_utf8(&block[p..end]) {
            if let Some((k, v)) = entry.split_once('=') {
                let val = sanitize_tag_text(v);
                if !val.is_empty() {
                    if k.eq_ignore_ascii_case("TITLE") && meta.title.is_none() {
                        meta.title = Some(val);
                    } else if k.eq_ignore_ascii_case("ARTIST") && meta.artist.is_none() {
                        meta.artist = Some(val);
                    } else if k.eq_ignore_ascii_case("ALBUMARTIST") && album_artist.is_none() {
                        *album_artist = Some(val);
                    } else if k.eq_ignore_ascii_case("ALBUM") && meta.album.is_none() {
                        meta.album = Some(val);
                    }
                }
            }
        }
        p = end;
    }
}

fn parse_flac_picture_block(block: &[u8]) -> Option<(u32, Vec<u8>, &'static str)> {
    if block.len() < 32 {
        return None;
    }
    let pic_type = u32::from_be_bytes(block[0..4].try_into().ok()?);
    let mime_len = u32::from_be_bytes(block[4..8].try_into().ok()?) as usize;
    let p = 8usize.checked_add(mime_len)?;
    if p + 4 > block.len() {
        return None;
    }
    let desc_len = u32::from_be_bytes(block[p..p + 4].try_into().ok()?) as usize;
    let p = p.checked_add(4)?.checked_add(desc_len)?.checked_add(16)?;
    if p + 4 > block.len() {
        return None;
    }
    let data_len = u32::from_be_bytes(block[p..p + 4].try_into().ok()?) as usize;
    let data_start = p + 4;
    let data_end = data_start.checked_add(data_len)?;
    if data_end > block.len() {
        return None;
    }
    let img_slice = &block[data_start..data_end];
    let ext = detect_valid_image_magic(img_slice)?;
    Some((pic_type, img_slice.to_vec(), ext))
}

fn parse_wav_prefix(prefix: &[u8], total_file_size: u64) -> Option<ProbedStreamMeta> {
    let mut pos = 12usize;
    let mut meta = ProbedStreamMeta::default();
    let mut byte_rate: u32 = 0;
    let mut data_size: u64 = 0;
    let mut data_offset: u64 = 0;

    while pos + 8 <= prefix.len() {
        let ck_id = &prefix[pos..pos + 4];
        let ck_size = u32::from_le_bytes(prefix[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;

        match ck_id {
            b"fmt " => {
                if ck_size >= 16 && data_start + 16 <= prefix.len() {
                    let fmt = &prefix[data_start..data_start + 16];
                    meta.channels = u16::from_le_bytes(fmt[2..4].try_into().ok()?).max(1);
                    meta.sample_rate = u32::from_le_bytes(fmt[4..8].try_into().ok()?);
                    byte_rate = u32::from_le_bytes(fmt[8..12].try_into().ok()?);
                    let mut bps = u16::from_le_bytes(fmt[14..16].try_into().ok()?);
                    if bps == 0 && byte_rate > 0 && meta.sample_rate > 0 && meta.channels > 0 {
                        bps = ((byte_rate as u64 * 8)
                            / (meta.sample_rate as u64 * meta.channels as u64))
                            as u16;
                    }
                    meta.bit_depth = bps;
                    if byte_rate > 0 {
                        meta.bitrate_kbps = ((byte_rate as u64 * 8) / 1000) as u32;
                    } else if meta.sample_rate > 0 && bps > 0 {
                        meta.bitrate_kbps = ((meta.sample_rate as u64
                            * bps as u64
                            * meta.channels as u64)
                            / 1000) as u32;
                    }
                }
            }
            b"data" => {
                data_size = ck_size as u64;
                data_offset = data_start as u64;
                // PCM audio payload starts here; stop scanning chunks in prefix.
                break;
            }
            b"id3 " | b"ID3 " => {
                if let Some(end) = data_start.checked_add(ck_size) {
                    if end <= prefix.len() {
                        merge_id3v2_into_probed(&prefix[data_start..end], &mut meta);
                    }
                }
            }
            b"LIST" => {
                if ck_size >= 4 {
                    if let Some(end) = data_start.checked_add(ck_size) {
                        if end <= prefix.len() && &prefix[data_start..data_start + 4] == b"INFO" {
                            parse_riff_info_subchunks(&prefix[data_start + 4..end], &mut meta);
                        }
                    }
                }
            }
            _ => {}
        }

        let padded = ck_size.saturating_add(ck_size & 1);
        let Some(next) = data_start.checked_add(padded) else {
            break;
        };
        if next <= pos || next > prefix.len() {
            break;
        }
        pos = next;
    }

    if meta.sample_rate == 0 {
        return None;
    }

    let eff_byte_rate: u64 = if byte_rate > 0 {
        byte_rate as u64
    } else if meta.bit_depth > 0 && meta.channels > 0 {
        (meta.sample_rate as u64) * (meta.channels as u64) * ((meta.bit_depth as u64) / 8)
    } else {
        0
    };

    let eff_data_size = if data_size > 0 && data_size < u32::MAX as u64 {
        data_size
    } else if data_offset > 0 && total_file_size > data_offset {
        total_file_size - data_offset
    } else if total_file_size > 44 {
        total_file_size - 44
    } else {
        0
    };

    if eff_byte_rate > 0 && eff_data_size > 0 {
        meta.duration_secs = (eff_data_size as f64) / (eff_byte_rate as f64);
    }

    Some(meta)
}

fn parse_riff_info_subchunks(info: &[u8], meta: &mut ProbedStreamMeta) {
    let mut p = 0usize;
    while p + 8 <= info.len() {
        let id = &info[p..p + 4];
        let sz = u32::from_le_bytes([info[p + 4], info[p + 5], info[p + 6], info[p + 7]]) as usize;
        let start = p + 8;
        let Some(end) = start.checked_add(sz) else {
            break;
        };
        if end > info.len() {
            break;
        }
        let text = sanitize_tag_text(&String::from_utf8_lossy(&info[start..end]));
        if !text.is_empty() {
            match id {
                b"INAM" if meta.title.is_none() => meta.title = Some(text),
                b"IART" if meta.artist.is_none() => meta.artist = Some(text),
                b"IPRD" if meta.album.is_none() => meta.album = Some(text),
                _ => {}
            }
        }
        let padded = sz.saturating_add(sz & 1);
        let Some(next) = start.checked_add(padded) else {
            break;
        };
        if next <= p {
            break;
        }
        p = next;
    }
}

fn parse_dsf_prefix(prefix: &[u8]) -> Option<ProbedStreamMeta> {
    if prefix.len() < 80 || &prefix[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes(prefix[4..12].try_into().ok()?) as usize;
    if dsd_chunk_size < 28 || dsd_chunk_size.checked_add(52)? > prefix.len() {
        return None;
    }
    let fmt = &prefix[dsd_chunk_size..dsd_chunk_size + 52];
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
    let duration_secs = (sample_count as f64) / (sample_rate as f64);
    let bitrate_kbps = ((sample_rate as u64)
        .saturating_mul(bits_per_sample as u64)
        .saturating_mul(channels as u64)
        / 1000) as u32;

    Some(ProbedStreamMeta {
        sample_rate,
        bit_depth: bits_per_sample.min(u16::MAX as u32) as u16,
        channels: channels.min(u16::MAX as u32) as u16,
        duration_secs,
        bitrate_kbps,
        ..Default::default()
    })
}

fn parse_dff_prefix(prefix: &[u8], total_file_size: u64) -> Option<ProbedStreamMeta> {
    if prefix.len() < 16 || &prefix[0..4] != b"FRM8" || &prefix[12..16] != b"DSD " {
        return None;
    }

    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 2;
    let mut dsd_data_bytes: u64 = 0;
    let mut is_dst = false;
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;

    let mut pos = 16usize;
    while pos + 12 <= prefix.len() {
        let id = &prefix[pos..pos + 4];
        let size = u64::from_be_bytes(prefix[pos + 4..pos + 12].try_into().ok()?);
        let data_start = pos + 12;

        match id {
            b"PROP" => {
                if size >= 4 && data_start + 4 <= prefix.len() {
                    if &prefix[data_start..data_start + 4] == b"SND " {
                        let prop_end = (data_start as u64)
                            .saturating_add(size)
                            .min(prefix.len() as u64) as usize;
                        let mut sub_pos = data_start + 4;
                        while sub_pos + 12 <= prop_end {
                            let sub_id = &prefix[sub_pos..sub_pos + 4];
                            let sub_sz =
                                u64::from_be_bytes(prefix[sub_pos + 4..sub_pos + 12].try_into().ok()?);
                            let sub_data = sub_pos + 12;
                            match sub_id {
                                b"FS  " if sub_sz >= 4 && sub_data + 4 <= prop_end => {
                                    sample_rate = u32::from_be_bytes(
                                        prefix[sub_data..sub_data + 4].try_into().ok()?,
                                    );
                                }
                                b"CHNL" if sub_sz >= 2 && sub_data + 2 <= prop_end => {
                                    let ch = u16::from_be_bytes(
                                        prefix[sub_data..sub_data + 2].try_into().ok()?,
                                    );
                                    if ch > 0 {
                                        channels = ch;
                                    }
                                }
                                b"CMPR" if sub_sz >= 4 && sub_data + 4 <= prop_end => {
                                    if &prefix[sub_data..sub_data + 4] == b"DST " {
                                        is_dst = true;
                                    }
                                }
                                _ => {}
                            }
                            let padded = sub_sz.saturating_add(sub_sz & 1);
                            let next = (sub_data as u64).saturating_add(padded);
                            if next <= sub_pos as u64 || next > prop_end as u64 {
                                break;
                            }
                            sub_pos = next as usize;
                        }
                    }
                }
            }
            b"DSD " => {
                dsd_data_bytes = size;
                break;
            }
            b"DIIN" => {
                let diin_end = (data_start as u64)
                    .saturating_add(size)
                    .min(prefix.len() as u64) as usize;
                let mut sub_pos = data_start;
                while sub_pos + 12 <= diin_end {
                    let sub_id = &prefix[sub_pos..sub_pos + 4];
                    let sub_sz =
                        u64::from_be_bytes(prefix[sub_pos + 4..sub_pos + 12].try_into().ok()?);
                    let sub_data = sub_pos + 12;
                    if (sub_id == b"DIAR" || sub_id == b"DITI")
                        && sub_sz >= 4
                        && sub_sz <= 1024
                        && sub_data + 4 <= diin_end
                    {
                        let str_len = (u32::from_be_bytes(
                            prefix[sub_data..sub_data + 4].try_into().ok()?,
                        ) as usize)
                            .min((sub_sz - 4) as usize);
                        if sub_data + 4 + str_len <= diin_end {
                            let text = sanitize_tag_text(&String::from_utf8_lossy(
                                &prefix[sub_data + 4..sub_data + 4 + str_len],
                            ));
                            if !text.is_empty() {
                                if sub_id == b"DIAR" {
                                    artist = Some(text);
                                } else {
                                    title = Some(text);
                                }
                            }
                        }
                    }
                    let padded = sub_sz.saturating_add(sub_sz & 1);
                    let next = (sub_data as u64).saturating_add(padded);
                    if next <= sub_pos as u64 || next > diin_end as u64 {
                        break;
                    }
                    sub_pos = next as usize;
                }
            }
            _ => {}
        }

        let padded = size.saturating_add(size & 1);
        let next = (data_start as u64).saturating_add(padded);
        if next <= pos as u64 || next > prefix.len() as u64 {
            break;
        }
        pos = next as usize;
    }

    if sample_rate == 0 {
        return None;
    }

    let eff_dsd_bytes = if dsd_data_bytes > 0 {
        dsd_data_bytes
    } else if total_file_size > 256 {
        total_file_size - 256
    } else {
        0
    };
    let duration_secs = if !is_dst && eff_dsd_bytes > 0 && channels > 0 {
        (eff_dsd_bytes as f64 * 8.0) / (channels as f64 * sample_rate as f64)
    } else {
        0.0
    };
    let bitrate_kbps = ((sample_rate as u64).saturating_mul(channels as u64) / 1000) as u32;

    Some(ProbedStreamMeta {
        sample_rate,
        bit_depth: 1,
        channels,
        duration_secs,
        bitrate_kbps,
        title,
        artist,
        album: None,
        embedded_cover: None,
        needed_cover_prefix_bytes: None,
    })
}

fn parse_mp3_prefix(prefix: &[u8], total_file_size: u64) -> Option<ProbedStreamMeta> {
    let mut meta = ProbedStreamMeta::default();
    let mut audio_start = 0usize;

    if prefix.starts_with(b"ID3") {
        if let Some(id3_len) = id3v2_total_size(prefix) {
            if id3_len <= prefix.len() {
                merge_id3v2_into_probed(&prefix[..id3_len], &mut meta);
                audio_start = id3_len;
            } else {
                if id3_len + 4096 <= MAX_EMBEDDED_COVER_PREFIX_BYTES {
                    meta.needed_cover_prefix_bytes = Some(id3_len + 4096);
                }
                // Try best-effort partial ID3 parse? No, return partial info with needed bytes if huge APIC.
                if meta.needed_cover_prefix_bytes.is_some() {
                    return Some(meta);
                }
                return None;
            }
        }
    }

    let scan_end = (audio_start + 16_384).min(prefix.len());
    let mut found_frame = false;
    let mut i = audio_start;
    while i + 4 <= scan_end {
        if prefix[i] == 0xFF && (prefix[i + 1] & 0xE0) == 0xE0 {
            if let Some((sr, br, ch, samples_per_frame, side_info_len)) =
                decode_mpeg_frame_header(&prefix[i..i + 4])
            {
                meta.sample_rate = sr;
                meta.channels = ch;
                meta.bitrate_kbps = br;
                let audio_bytes = total_file_size.saturating_sub(i as u64);

                // Check Xing / Info VBR header for exact frame count
                let xing_off = i + 4 + side_info_len;
                let mut vbr_duration: Option<f64> = None;
                if xing_off + 12 <= prefix.len()
                    && (&prefix[xing_off..xing_off + 4] == b"Xing"
                        || &prefix[xing_off..xing_off + 4] == b"Info")
                {
                    let flags = u32::from_be_bytes([
                        prefix[xing_off + 4],
                        prefix[xing_off + 5],
                        prefix[xing_off + 6],
                        prefix[xing_off + 7],
                    ]);
                    if (flags & 0x01) != 0 {
                        let frames = u32::from_be_bytes([
                            prefix[xing_off + 8],
                            prefix[xing_off + 9],
                            prefix[xing_off + 10],
                            prefix[xing_off + 11],
                        ]) as f64;
                        if frames > 0.0 && sr > 0 {
                            let dur = (frames * samples_per_frame as f64) / (sr as f64);
                            vbr_duration = Some(dur);
                            if audio_bytes > 0 && dur > 0.0 {
                                meta.bitrate_kbps =
                                    (((audio_bytes as f64) * 8.0) / dur / 1000.0).round() as u32;
                            }
                        }
                    }
                }

                if let Some(dur) = vbr_duration {
                    meta.duration_secs = dur;
                } else if br > 0 && audio_bytes > 0 {
                    meta.duration_secs = ((audio_bytes as f64) * 8.0) / ((br as f64) * 1000.0);
                }
                found_frame = true;
                break;
            }
        }
        i += 1;
    }

    if found_frame || meta.title.is_some() || meta.embedded_cover.is_some() {
        Some(meta)
    } else {
        None
    }
}

fn decode_mpeg_frame_header(hdr: &[u8]) -> Option<(u32, u32, u16, u32, usize)> {
    if hdr.len() < 4 || hdr[0] != 0xFF || (hdr[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version_bits = (hdr[1] >> 3) & 0x03; // 0=2.5, 1=reserved, 2=2, 3=1
    let layer_bits = (hdr[1] >> 1) & 0x03; // 0=reserved, 1=L3, 2=L2, 3=L1
    let bitrate_idx = ((hdr[2] >> 4) & 0x0F) as usize;
    let sr_idx = ((hdr[2] >> 2) & 0x03) as usize;
    let ch_mode = (hdr[3] >> 6) & 0x03;

    if version_bits == 1 || layer_bits == 0 || bitrate_idx == 0 || bitrate_idx == 15 || sr_idx == 3
    {
        return None;
    }

    let sample_rate: u32 = match version_bits {
        3 => [44_100, 48_000, 32_000][sr_idx],
        2 => [22_050, 24_000, 16_000][sr_idx],
        0 => [11_025, 12_000, 8_000][sr_idx],
        _ => return None,
    };

    const V1_L1: [u32; 15] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
    const V1_L2: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const V1_L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const V2_L1: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
    const V2_L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

    let bitrate_kbps = match (version_bits == 3, layer_bits) {
        (true, 3) => V1_L1[bitrate_idx],
        (true, 2) => V1_L2[bitrate_idx],
        (true, 1) => V1_L3[bitrate_idx],
        (false, 3) => V2_L1[bitrate_idx],
        (false, 2 | 1) => V2_L23[bitrate_idx],
        _ => return None,
    };

    let channels: u16 = if ch_mode == 3 { 1 } else { 2 };
    let samples_per_frame: u32 = match (version_bits == 3, layer_bits) {
        (_, 3) => 384,
        (true, 2 | 1) => 1152,
        (false, 2) => 1152,
        (false, 1) => 576,
        _ => 1152,
    };
    let side_info_len: usize = match (version_bits == 3, channels == 1) {
        (true, true) => 17,
        (true, false) => 32,
        (false, true) => 9,
        (false, false) => 17,
    };

    Some((sample_rate, bitrate_kbps, channels, samples_per_frame, side_info_len))
}

fn parse_ogg_prefix(prefix: &[u8], total_file_size: u64) -> Option<ProbedStreamMeta> {
    let mut meta = parse_lofty_prefix(prefix, total_file_size).unwrap_or_default();
    if prefix.len() >= 28 {
        let seg_count = prefix[26] as usize;
        let payload_start = 27 + seg_count;
        if payload_start + 16 <= prefix.len() {
            let payload = &prefix[payload_start..];
            if payload.len() >= 28 && payload.starts_with(b"\x01vorbis") {
                if meta.channels == 0 {
                    meta.channels = payload[11].max(1) as u16;
                }
                if meta.sample_rate == 0 {
                    meta.sample_rate =
                        u32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
                }
                if meta.bitrate_kbps == 0 {
                    let nom =
                        u32::from_le_bytes([payload[20], payload[21], payload[22], payload[23]]);
                    if nom > 0 && nom < 10_000_000 {
                        meta.bitrate_kbps = nom / 1000;
                    }
                }
            } else if payload.len() >= 19 && payload.starts_with(b"OpusHead") {
                if meta.channels == 0 {
                    meta.channels = payload[9].max(1) as u16;
                }
                if meta.sample_rate == 0 {
                    meta.sample_rate = 48_000;
                }
            }
        }
    }
    if meta.duration_secs <= 0.0 && meta.bitrate_kbps > 0 && total_file_size > 0 {
        meta.duration_secs =
            ((total_file_size as f64) * 8.0) / ((meta.bitrate_kbps as f64) * 1000.0);
    }
    if meta.sample_rate > 0 {
        Some(meta)
    } else {
        None
    }
}

fn parse_lofty_prefix(prefix: &[u8], total_file_size: u64) -> Option<ProbedStreamMeta> {
    let tagged = Probe::new(Cursor::new(prefix))
        .guess_file_type()
        .ok()?
        .options(ParseOptions::new().read_properties(true))
        .read()
        .ok()?;
    let props = tagged.properties();

    let mut meta = ProbedStreamMeta {
        sample_rate: props.sample_rate().unwrap_or(0),
        bit_depth: props.bit_depth().map(u16::from).unwrap_or(0),
        channels: props.channels().map(u16::from).unwrap_or(2),
        duration_secs: props.duration().as_secs_f64(),
        bitrate_kbps: props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0),
        ..Default::default()
    };

    if meta.bitrate_kbps == 0 && meta.duration_secs > 0.0 && total_file_size > 0 {
        meta.bitrate_kbps =
            (((total_file_size as f64) * 8.0) / meta.duration_secs / 1000.0).round() as u32;
    } else if meta.duration_secs <= 0.0 && meta.bitrate_kbps > 0 && total_file_size > 0 {
        meta.duration_secs =
            ((total_file_size as f64) * 8.0) / ((meta.bitrate_kbps as f64) * 1000.0);
    }

    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        meta.title = tag
            .title()
            .map(|s| sanitize_tag_text(s.as_ref()))
            .filter(|s| !s.is_empty());
        meta.artist = tag
            .artist()
            .map(|s| sanitize_tag_text(s.as_ref()))
            .filter(|s| !s.is_empty());
        meta.album = tag
            .album()
            .map(|s| sanitize_tag_text(s.as_ref()))
            .filter(|s| !s.is_empty());
        let pic_opt = tag
            .get_picture_type(PictureType::CoverFront)
            .or_else(|| tag.pictures().first());
        if let Some(pic) = pic_opt {
            if let Some(img_ext) = detect_valid_image_magic(pic.data()) {
                meta.embedded_cover = Some((pic.data().to_vec(), img_ext));
            }
        }
    }

    if meta.sample_rate > 0 || meta.bitrate_kbps > 0 || meta.embedded_cover.is_some() {
        Some(meta)
    } else {
        None
    }
}

/// Embedded ID3v2 metadata extracted from a Sony `.dsf` trailer.
#[derive(Debug, Clone, Default)]
pub struct DsfId3Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub embedded_cover: Option<(Vec<u8>, &'static str)>,
}

const MAX_DSF_ID3_BYTES: u64 = 32 * 1024 * 1024;

/// Read the ID3v2 trailer referenced by a Sony `.dsf` file's `metadata_pointer` (`bytes[20..28]`).
pub fn read_dsf_id3_tags(path: &Path, extract_cover: bool) -> Option<DsfId3Tags> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 28 {
        return None;
    }

    let mut header = [0u8; 28];
    f.read_exact(&mut header).ok()?;
    if &header[0..4] != b"DSD " {
        return None;
    }

    let metadata_pointer = u64::from_le_bytes(header[20..28].try_into().ok()?);
    if metadata_pointer < 28 || metadata_pointer >= file_len {
        return None;
    }

    let trailer_len = file_len - metadata_pointer;
    if trailer_len < 10 || trailer_len > MAX_DSF_ID3_BYTES {
        return None;
    }

    f.seek(SeekFrom::Start(metadata_pointer)).ok()?;
    let mut buf = vec![0u8; trailer_len as usize];
    f.read_exact(&mut buf).ok()?;
    if !buf.starts_with(b"ID3") {
        return None;
    }

    let tag = parse_id3v2_tag_from_slice(&buf)?;

    let title = tag
        .title()
        .map(|s| sanitize_tag_text(s.as_ref()))
        .filter(|s| !s.is_empty());
    let artist = tag
        .artist()
        .map(|s| sanitize_tag_text(s.as_ref()))
        .filter(|s| !s.is_empty());
    let album = tag
        .album()
        .map(|s| sanitize_tag_text(s.as_ref()))
        .filter(|s| !s.is_empty());
    let track_no = tag.track();
    let disc_no = tag.disk();
    let embedded_cover = if extract_cover {
        tag.pictures().first().and_then(|pic| {
            if pic.data().is_empty() {
                return None;
            }
            let pic_ext = match pic.mime_type() {
                Some(MimeType::Png) => "png",
                Some(MimeType::Bmp) => "bmp",
                Some(MimeType::Gif) => "gif",
                _ => "jpg",
            };
            Some((pic.data().to_vec(), pic_ext))
        })
    } else {
        None
    };

    Some(DsfId3Tags {
        title,
        artist,
        album,
        track_no,
        disc_no,
        embedded_cover,
    })
}

/// RAII cleanup guard ensuring any temporary staged tag/cover copy is removed on failure or drop.
struct AtomicAudioTempGuard {
    path: PathBuf,
    armed: bool,
}

impl AtomicAudioTempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AtomicAudioTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn clear_readonly_if_set(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

/// Atomically replace `dest_path` with `tmp_path` on the same volume so a failed or interrupted
/// tag/cover write NEVER leaves `dest_path` truncated, missing, or corrupted.
fn atomic_replace_file(tmp_path: &Path, dest_path: &Path) -> AppResult<()> {
    clear_readonly_if_set(dest_path);

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        let src_wide: Vec<u16> = tmp_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_wide: Vec<u16> = dest_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let ok = unsafe {
            MoveFileExW(
                src_wide.as_ptr(),
                dst_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            let os_err = std::io::Error::last_os_error();
            return Err(AppError::Io(format!(
                "原子替换音频文件失败 {}: {os_err}",
                dest_path.display()
            )));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::rename(tmp_path, dest_path).map_err(|e| {
            AppError::Io(format!(
                "原子替换音频文件失败 {}: {e}",
                dest_path.display()
            ))
        })
    }
}

/// Perform an audio tag/cover mutation on a sibling temporary copy `.{name}.hrd_tag_{uuid}.tmp.{ext}`,
/// sync it to disk, verify it is non-empty, and atomically replace `path` so failed writes never
/// corrupt user audio files.
fn atomic_mutate_audio_file<F>(path: &Path, ext: &str, mutator: F) -> AppResult<bool>
where
    F: FnOnce(&Path) -> AppResult<bool>,
{
    if !path.is_file() {
        return Err(AppError::NotFound(format!(
            "音频文件不存在: {}",
            path.display()
        )));
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("audio");
    let safe_stem: String = stem.chars().take(48).collect();
    let tmp_name = format!(
        ".{safe_stem}.hrd_tag_{}.tmp.{ext}",
        Uuid::new_v4().simple()
    );
    let tmp_path = parent.join(tmp_name);
    let mut tmp_guard = AtomicAudioTempGuard::new(tmp_path.clone());

    fs::copy(path, &tmp_path).map_err(|e| {
        AppError::Io(format!(
            "创建音频标签安全暂存副本失败 {}: {e}",
            path.display()
        ))
    })?;
    clear_readonly_if_set(&tmp_path);

    let modified = mutator(&tmp_path)?;
    if !modified {
        return Ok(false);
    }

    let synced_len = {
        let f = OpenOptions::new().read(true).write(true).open(&tmp_path).map_err(|e| {
            AppError::Io(format!("打开暂存音频文件刷盘失败 {}: {e}", tmp_path.display()))
        })?;
        f.sync_all().map_err(|e| {
            AppError::Io(format!("刷新暂存音频文件落盘失败 {}: {e}", tmp_path.display()))
        })?;
        f.metadata().map(|m| m.len()).unwrap_or(0)
    };
    if synced_len == 0 {
        return Err(AppError::Io(format!(
            "暂存音频文件写入异常为空，已中止替换以保护原文件: {}",
            path.display()
        )));
    }

    atomic_replace_file(&tmp_path, path)?;
    tmp_guard.disarm();
    Ok(true)
}

/// Write metadata tags into an audio file on disk via atomic sibling temp-file replacement.
/// Supports FLAC, WAV, MP3, M4A, ALAC, AIFF, APE, WV, OGG, OPUS via `lofty 0.22`,
/// plus Sony `.dsf` ID3v2 trailer read/modify/write.
/// Returns `Ok(false)` gracefully for `.dff` (Philips DSDIFF) or when `patch` has no fields.
pub fn write_audio_tags(path: &Path, patch: &AudioTagPatch) -> AppResult<bool> {
    if patch.is_empty() {
        return Ok(false);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "dff" => Ok(false),
        "dsf" => atomic_mutate_audio_file(path, &ext, |tmp| write_dsf_id3_tags(tmp, patch)),
        "flac" | "wav" | "mp3" | "m4a" | "alac" | "aiff" | "aif" | "ape" | "wv" | "ogg"
        | "opus" => atomic_mutate_audio_file(path, &ext, |tmp| write_lofty_tags(tmp, patch)),
        _ => Ok(false),
    }
}

fn parse_id3v2_tag_from_slice(id3_bytes: &[u8]) -> Option<Tag> {
    // Pad trailing zeroes so lofty's MPEG reader can safely probe ID3v1 tail offsets even on small tags.
    let mut parse_buf = Vec::with_capacity(id3_bytes.len() + 128);
    parse_buf.extend_from_slice(id3_bytes);
    parse_buf.resize(id3_bytes.len() + 128, 0u8);

    let tagged = Probe::with_file_type(Cursor::new(&parse_buf), FileType::Mpeg)
        .options(ParseOptions::new().read_properties(false))
        .read()
        .ok()?;

    tagged
        .tag(TagType::Id3v2)
        .cloned()
        .or_else(|| tagged.primary_tag().cloned())
        .or_else(|| tagged.first_tag().cloned())
}

fn apply_patch_to_tag(tag: &mut Tag, patch: &AudioTagPatch) {
    if let Some(title) = patch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        tag.set_title(title.to_string());
    }
    if let Some(artist) = patch
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tag.set_artist(artist.to_string());
    }
    if let Some(album) = patch.album.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        tag.set_album(album.to_string());
    }
    if let Some(track_no) = patch.track_no.filter(|&n| n > 0) {
        tag.set_track(track_no);
    }
    if let Some(disc_no) = patch.disc_no.filter(|&n| n > 0) {
        tag.set_disk(disc_no);
    }
}

fn write_lofty_tags(path: &Path, patch: &AudioTagPatch) -> AppResult<bool> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("flac"))
    {
        ensure_flac_has_trailing_padding(path)?;
    }

    let probe = Probe::open(path)
        .map_err(|e| AppError::Io(format!("无法打开音频文件 {}: {e}", path.display())))?
        .guess_file_type()
        .map_err(|e| AppError::Parse(format!("无法识别音频文件格式 {}: {e}", path.display())))?;

    let mut tagged = probe
        .read()
        .map_err(|e| AppError::Parse(format!("无法读取音频标签 {}: {e}", path.display())))?;

    if tagged.primary_tag().is_none() {
        let primary_type = tagged.primary_tag_type();
        tagged.insert_tag(Tag::new(primary_type));
    }

    let tag_types: Vec<TagType> = tagged.tags().iter().map(|t| t.tag_type()).collect();
    for tt in tag_types {
        if let Some(tag) = tagged.tag_mut(tt) {
            apply_patch_to_tag(tag, patch);
        }
    }

    tagged
        .save_to_path(path, WriteOptions::default())
        .map_err(|e| AppError::Io(format!("写入音频标签失败 {}: {e}", path.display())))?;

    Ok(true)
}

/// Work around a `lofty 0.22.4` bug in `flac/write.rs` where a bare FLAC file whose STREAMINFO
/// block has the `last-metadata-block` flag (`0x80`) set causes an out-of-bounds panic or frame
/// corruption when inserting VorbisComments. Inserts a tiny standards-compliant PADDING block
/// right after STREAMINFO while preserving every audio frame byte untouched.
fn ensure_flac_has_trailing_padding(path: &Path) -> AppResult<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut hdr = [0u8; 8];
    if file.read_exact(&mut hdr).is_err() {
        return Ok(());
    }
    if &hdr[0..4] != b"fLaC" {
        return Ok(());
    }
    let is_last = (hdr[4] & 0x80) != 0;
    let block_type = hdr[4] & 0x7F;
    if !is_last || block_type != 0 {
        return Ok(());
    }

    let streaminfo_len = ((hdr[5] as usize) << 16) | ((hdr[6] as usize) << 8) | (hdr[7] as usize);
    let insert_pos = 8usize + streaminfo_len;

    file.seek(SeekFrom::Start(0))?;
    let mut all_bytes = Vec::new();
    file.read_to_end(&mut all_bytes)?;
    if all_bytes.len() < insert_pos {
        return Ok(());
    }

    // Clear `last` bit on STREAMINFO and splice a 4-byte PADDING block marked as `last`.
    all_bytes[4] &= 0x7F;
    let padding_block: [u8; 8] = [0x81, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00];
    all_bytes.splice(insert_pos..insert_pos, padding_block);

    file.seek(SeekFrom::Start(0))?;
    file.write_all(&all_bytes)?;
    file.set_len(all_bytes.len() as u64)?;
    file.flush()?;
    Ok(())
}

fn write_dsf_id3_tags(path: &Path, patch: &AudioTagPatch) -> AppResult<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| AppError::Io(format!("无法打开 DSF 文件 {}: {e}", path.display())))?;

    let file_len = file
        .metadata()
        .map_err(|e| AppError::Io(format!("无法读取 DSF 文件大小 {}: {e}", path.display())))?
        .len();
    if file_len < 28 {
        return Err(AppError::Parse(format!(
            "无效的 DSF 文件头（文件过短）: {}",
            path.display()
        )));
    }

    let mut header = [0u8; 28];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"DSD " {
        return Err(AppError::Parse(format!(
            "文件不是有效的 Sony DSF 格式: {}",
            path.display()
        )));
    }

    let dsd_chunk_size = u64::from_le_bytes(
        header[4..12]
            .try_into()
            .map_err(|_| AppError::Parse("DSF header slice error".to_string()))?,
    );
    if dsd_chunk_size < 28 {
        return Err(AppError::Parse(format!(
            "无效的 DSF chunk 大小: {dsd_chunk_size}"
        )));
    }

    let metadata_pointer = u64::from_le_bytes(
        header[20..28]
            .try_into()
            .map_err(|_| AppError::Parse("DSF metadata pointer slice error".to_string()))?,
    );

    let (audio_end, existing_tag) =
        if metadata_pointer >= dsd_chunk_size && metadata_pointer < file_len {
            let trailer_len = file_len - metadata_pointer;
            if trailer_len <= MAX_DSF_ID3_BYTES {
                file.seek(SeekFrom::Start(metadata_pointer))?;
                let mut existing_buf = vec![0u8; trailer_len as usize];
                file.read_exact(&mut existing_buf)?;
                let parsed = if existing_buf.starts_with(b"ID3") {
                    parse_id3v2_tag_from_slice(&existing_buf)
                } else {
                    None
                };
                (metadata_pointer, parsed)
            } else {
                (file_len, None)
            }
        } else {
            (file_len, None)
        };

    let mut tag = existing_tag.unwrap_or_else(|| Tag::new(TagType::Id3v2));
    apply_patch_to_tag(&mut tag, patch);

    let mut id3_bytes = Vec::new();
    tag.dump_to(&mut id3_bytes, WriteOptions::default())
        .map_err(|e| AppError::Parse(format!("序列化 DSF ID3v2 标签失败: {e}")))?;

    let new_total_size = audio_end
        .checked_add(id3_bytes.len() as u64)
        .ok_or_else(|| AppError::Parse("DSF 文件总大小溢出".to_string()))?;

    // Write ID3v2 trailer directly after untouched DSD audio data, then update header offsets.
    file.seek(SeekFrom::Start(audio_end))?;
    file.write_all(&id3_bytes)?;
    file.set_len(new_total_size)?;

    file.seek(SeekFrom::Start(12))?;
    file.write_all(&new_total_size.to_le_bytes())?;
    file.write_all(&audio_end.to_le_bytes())?;
    file.flush()?;

    Ok(true)
}

fn detect_embedded_image_ext(bytes: &[u8], mime: Option<&MimeType>) -> &'static str {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return "png";
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return "jpg";
    }
    match mime {
        Some(MimeType::Png) => "png",
        Some(MimeType::Unknown(s)) if s.to_ascii_lowercase().contains("webp") => "webp",
        _ => "jpg",
    }
}

/// Write an embedded `CoverFront` picture into an audio file on disk using `lofty` via atomic
/// sibling temp-file replacement so failed writes never corrupt user audio files.
/// Removes any existing `CoverFront` pictures first to avoid duplicates.
/// Supports `.flac`, `.mp3`, `.m4a`, `.alac`, `.ogg`, `.opus`, `.wv`, `.ape`, `.aiff` (and `.aif`).
/// Gracefully returns `Ok(false)` for formats like `.dsf`, `.dff`, `.wav` where embedded cover
/// tagging is not reliably supported across players.
pub fn write_audio_cover(path: &Path, image_bytes: &[u8], mime: &str) -> AppResult<bool> {
    if image_bytes.is_empty() {
        return Ok(false);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let supported = matches!(
        ext.as_str(),
        "flac" | "mp3" | "m4a" | "alac" | "ogg" | "opus" | "wv" | "ape" | "aiff" | "aif"
    );
    if !supported {
        return Ok(false);
    }

    atomic_mutate_audio_file(path, &ext, |tmp_path| {
        if ext == "flac" {
            ensure_flac_has_trailing_padding(tmp_path)?;
        }

        let probe = Probe::open(tmp_path)
            .map_err(|e| AppError::Io(format!("无法打开音频文件 {}: {e}", path.display())))?
            .guess_file_type()
            .map_err(|e| AppError::Parse(format!("无法识别音频文件格式 {}: {e}", path.display())))?;

        let mut tagged = probe
            .read()
            .map_err(|e| AppError::Parse(format!("无法读取音频标签 {}: {e}", path.display())))?;

        if tagged.primary_tag().is_none() {
            let primary_type = tagged.primary_tag_type();
            tagged.insert_tag(Tag::new(primary_type));
        }

        let Some(tag) = tagged.primary_tag_mut() else {
            return Ok(false);
        };

        tag.remove_picture_type(PictureType::CoverFront);
        let picture = Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::from_str(mime)),
            None,
            image_bytes.to_vec(),
        );
        tag.push_picture(picture);

        tagged
            .save_to_path(tmp_path, WriteOptions::default())
            .map_err(|e| AppError::Io(format!("写入音频内嵌封面失败 {}: {e}", path.display())))?;

        Ok(true)
    })
}

/// Extract embedded `CoverFront` (or first available picture) from an audio file via `lofty`
/// (with `.dsf` ID3v2 trailer support), returning `(image_bytes, ext)` where `ext` is
/// `"jpg" | "png" | "webp"`.
pub fn extract_audio_cover(path: &Path) -> AppResult<Option<(Vec<u8>, &'static str)>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dsf" {
        if let Some(dsf) = read_dsf_id3_tags(path, true) {
            if let Some((bytes, _)) = dsf.embedded_cover {
                if !bytes.is_empty() {
                    let img_ext = detect_embedded_image_ext(&bytes, None);
                    return Ok(Some((bytes, img_ext)));
                }
            }
        }
        return Ok(None);
    }

    let Ok(probe) = Probe::open(path) else {
        return Ok(None);
    };
    let Ok(probe) = probe.guess_file_type() else {
        return Ok(None);
    };
    let Ok(tagged) = probe.read() else {
        return Ok(None);
    };

    let primary_or_first = tagged.primary_tag().or_else(|| tagged.first_tag());
    let chosen = primary_or_first
        .and_then(|tag| tag.get_picture_type(PictureType::CoverFront))
        .or_else(|| {
            tagged
                .tags()
                .iter()
                .find_map(|tag| tag.get_picture_type(PictureType::CoverFront))
        })
        .or_else(|| primary_or_first.and_then(|tag| tag.pictures().first()))
        .or_else(|| tagged.tags().iter().find_map(|tag| tag.pictures().first()));

    if let Some(pic) = chosen {
        if !pic.data().is_empty() {
            let data = pic.data().to_vec();
            let img_ext = detect_embedded_image_ext(&data, pic.mime_type());
            return Ok(Some((data, img_ext)));
        }
    }

    Ok(None)
}

/// Sanitize raw metadata tag text by stripping embedded NUL (`\0`) bytes and non-whitespace
/// ASCII control characters, then trimming leading/trailing whitespace.
pub fn sanitize_tag_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\0' && (!c.is_ascii_control() || c.is_whitespace()))
        .collect();
    cleaned.trim().to_string()
}

#[cfg(test)]
mod cover_tests {
    use super::*;
    use std::fs;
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
    fn write_and_extract_flac_cover_and_skip_unsupported_formats() {
        let tmp = TempDir::new().unwrap();
        let flac = tmp.path().join("01 - Test.flac");
        make_minimal_flac(&flac);

        let mut png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png_bytes.resize(2048, 0xAB);

        assert!(write_audio_cover(&flac, &png_bytes, "image/png").unwrap());
        let (extracted, ext) = extract_audio_cover(&flac)
            .unwrap()
            .expect("cover must be extracted from flac");
        assert_eq!(ext, "png");
        assert_eq!(extracted, png_bytes);

        // Overwriting CoverFront must replace rather than duplicate
        let mut jpg_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpg_bytes.resize(1536, 0xCD);
        assert!(write_audio_cover(&flac, &jpg_bytes, "image/jpeg").unwrap());
        let (extracted2, ext2) = extract_audio_cover(&flac).unwrap().unwrap();
        assert_eq!(ext2, "jpg");
        assert_eq!(extracted2, jpg_bytes);

        let tagged = Probe::open(&flac).unwrap().read().unwrap();
        let cover_front_count = tagged
            .primary_tag()
            .unwrap()
            .pictures()
            .iter()
            .filter(|p| p.pic_type() == PictureType::CoverFront)
            .count();
        assert_eq!(cover_front_count, 1);

        // Unsupported formats return Ok(false) gracefully
        let wav = tmp.path().join("track.wav");
        let dsf = tmp.path().join("track.dsf");
        let dff = tmp.path().join("track.dff");
        fs::write(&wav, b"RIFF").unwrap();
        fs::write(&dsf, b"DSD ").unwrap();
        fs::write(&dff, b"FRM8").unwrap();
        assert!(!write_audio_cover(&wav, &jpg_bytes, "image/jpeg").unwrap());
        assert!(!write_audio_cover(&dsf, &jpg_bytes, "image/jpeg").unwrap());
        assert!(!write_audio_cover(&dff, &jpg_bytes, "image/jpeg").unwrap());
    }

    #[test]
    fn sanitize_tag_text_strips_nul_and_control_chars_while_preserving_whitespace() {
        assert_eq!(sanitize_tag_text("  Miles Davis\0\0\x01  "), "Miles Davis");
        assert_eq!(sanitize_tag_text("\x07Taylor\0 Swift\x1F\x7F"), "Taylor Swift");
        assert_eq!(sanitize_tag_text("  Line 1\nLine 2\t\r\n"), "Line 1\nLine 2");
        assert_eq!(sanitize_tag_text("陈奕迅\0\x02 - H3M"), "陈奕迅 - H3M");
        assert_eq!(sanitize_tag_text("\0\x01\x02   "), "");
    }

    #[test]
    fn failed_tag_or_cover_write_preserves_original_audio_bytes_and_cleans_temp_files() {
        let tmp = TempDir::new().unwrap();
        let bad_flac = tmp.path().join("corrupt_header.flac");
        let original_bytes = b"fLaC\x80\x00\x00\x22truncated_streaminfo".to_vec();
        fs::write(&bad_flac, &original_bytes).unwrap();

        let patch = AudioTagPatch {
            title: Some("Should Fail Cleanly".to_string()),
            ..Default::default()
        };
        assert!(write_audio_tags(&bad_flac, &patch).is_err());
        assert_eq!(fs::read(&bad_flac).unwrap(), original_bytes);

        let jpg_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        assert!(write_audio_cover(&bad_flac, &jpg_bytes, "image/jpeg").is_err());
        assert_eq!(fs::read(&bad_flac).unwrap(), original_bytes);

        // Verify zero leftover `.tmp` files remain in parent directory
        let remaining_files: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(remaining_files.len(), 1);
    }
}
