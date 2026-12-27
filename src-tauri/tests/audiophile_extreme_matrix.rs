//! HiResDesk v7.0 — Extreme Synthetic Audiophile Sample Matrix Integration Suite.
//!
//! Exercises all 5 audiophile domains end-to-end against `hires_desk_lib` in isolated
//! `TempDir` sandboxes with zero external fixture dependencies and zero compiler warnings:
//! - Matrix 1: PCM Full Spec (`16/44.1k`..`32/384k` WAV & FLAC), RF64 `>4GB` `ds64`, odd-length RIFF chunks, embedded high-res cover.
//! - Matrix 2: `DSD64/128/256` `.dsf` (`0x00` tail padding -> `0x69` zero-DC silence) & `.dff`, DoP v1.1 `200 OK` + odd-frame `206` `Range` seek, Scarlet Book SACD `.iso` (Stereo + Multichannel TOC, `SacdLoopbackServer`, `.dsf` export), and headless `libmpv-2.dll` C ABI FFI.
//! - Matrix 3: Complex `.cue` encodings (`UTF-8`, `UTF-8 BOM`, `GBK/CP936`, `Shift-JIS`), `INDEX 00` pre-gap, escaped quotes, `.wav -> .flac` mismatch resolution, `1/75s` (`588`-frame) sector precision, and whole-image deduplication.
//! - Matrix 4: Forensic Master Purity & Effective Bit Depth (`24/96k` true master, `16k`/`19.8k` brickwall fake lossless, `96k` fake upsample, `16->24` LSB zero-padded WAV & Verbatim FLAC `wasted_bits == 0`, solo cello/piano natural harmonic decay, native 1-bit `DSD64`).
//! - Matrix 5: Bundled `7z.exe` encrypted `.7z` extraction & wrong-password zero-data-loss preservation, nested folder flattening, `GBK` Chinese `.zip`, missing `.7z.002`/`.part2.rar` pre-flight preservation, `Zip-Slip` (`../`, `C:\`, `:ads`) rejection, and corrupt `.flac`/`.wav` panic-free resilience.

use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use encoding_rs::{GBK, SHIFT_JIS};
use tempfile::TempDir;

use hires_desk_lib::audio::cue::{
    decode_cue_bytes, parse_cue_str, parse_cue_timestamp, resolve_cue_audio_file,
};
use hires_desk_lib::audio::dop_stream::{dop_marker_for_frame, dop_pcm_sample_rate, DopStreamServer};
use hires_desk_lib::audio::mpv::{MpvEngine, MpvLibrary};
use hires_desk_lib::audio::purity::inspect_track_purity;
use hires_desk_lib::audio::sacd_export::{extract_sacd_iso_to_dsf, SacdExportControl};
use hires_desk_lib::audio::sacd_iso::{inspect_sacd_iso, is_sacd_iso_file, SacdLoopbackServer};
use hires_desk_lib::audio::scanner::{probe_audio_file, LibraryService};
use hires_desk_lib::db::Database;
use hires_desk_lib::error::AppError;
use hires_desk_lib::pipeline::{
    extract_and_organize, find_7z_executable, inspect_and_validate_archive,
    validate_archive_entry_path, ExtractionOptions,
};

// =============================================================================
// Deterministic Binary Audio & Container Synthesizers
// =============================================================================

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn encode_flac_utf8_number(val: u64) -> Vec<u8> {
    if val < 0x80 {
        vec![val as u8]
    } else if val < 0x800 {
        vec![
            0xC0 | ((val >> 6) as u8 & 0x1F),
            0x80 | (val as u8 & 0x3F),
        ]
    } else {
        vec![
            0xE0 | ((val >> 12) as u8 & 0x0F),
            0x80 | ((val >> 6) as u8 & 0x3F),
            0x80 | (val as u8 & 0x3F),
        ]
    }
}

/// Build a valid RFC 9639 stereo Verbatim FLAC (`wasted_bits_flag == 0`) with optional
/// `METADATA_BLOCK_PICTURE` (`CoverFront = 3`) block.
/// `stereo_frames` length must be a non-zero multiple of `block_size` (`192` or `1024`).
fn build_rfc9639_verbatim_flac(
    sample_rate: u32,
    bits_per_sample: u16,
    block_size: usize,
    stereo_frames: &[(i32, i32)],
    picture_png: Option<&[u8]>,
) -> Vec<u8> {
    assert!(!stereo_frames.is_empty() && stereo_frames.len() % block_size == 0);
    let bs_code: u8 = match block_size {
        192 => 1,
        1024 => 10, // 256 << (10 - 8) = 1024
        other => panic!("unsupported synthetic FLAC block_size: {other}"),
    };
    let sr_code: u8 = match sample_rate {
        88_200 => 1,
        176_400 => 2,
        192_000 => 3,
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        _ => 0, // 0 = read exact 20-bit sample_rate from STREAMINFO (supports 384_000 Hz!)
    };
    let ss_code: u8 = match bits_per_sample {
        16 => 4,
        24 => 6,
        32 => 7,
        _ => 0,
    };

    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");

    // Metadata block 0: STREAMINFO (34 bytes)
    let streaminfo_header_byte = if picture_png.is_some() { 0x00 } else { 0x80 };
    out.extend_from_slice(&[streaminfo_header_byte, 0x00, 0x00, 34]);
    let mut si = [0u8; 34];
    si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
    si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
    let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
        | (1u64 << 41) // 2 channels (channels - 1 = 1)
        | (((bits_per_sample as u64 - 1) & 0x1F) << 36)
        | (stereo_frames.len() as u64 & 0xF_FFFF_FFFF);
    si[10..18].copy_from_slice(&packed.to_be_bytes());
    si[18..34].copy_from_slice(&[0x5A; 16]); // non-zero MD5 signature
    out.extend_from_slice(&si);

    // Optional metadata block 6: PICTURE (CoverFront = 3, image/png, 1400x1400)
    if let Some(png_bytes) = picture_png {
        let mime = b"image/png";
        let desc = b"High-Res Front Cover";
        let mut pic = Vec::new();
        pic.extend_from_slice(&3u32.to_be_bytes()); // CoverFront
        pic.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        pic.extend_from_slice(mime);
        pic.extend_from_slice(&(desc.len() as u32).to_be_bytes());
        pic.extend_from_slice(desc);
        pic.extend_from_slice(&1400u32.to_be_bytes()); // width
        pic.extend_from_slice(&1400u32.to_be_bytes()); // height
        pic.extend_from_slice(&24u32.to_be_bytes()); // color depth
        pic.extend_from_slice(&0u32.to_be_bytes()); // indexed colors
        pic.extend_from_slice(&(png_bytes.len() as u32).to_be_bytes());
        pic.extend_from_slice(png_bytes);

        let pic_len = pic.len() as u32;
        out.push(0x80 | 6); // last-metadata-block = 1, type = 6 (PICTURE)
        out.push(((pic_len >> 16) & 0xFF) as u8);
        out.push(((pic_len >> 8) & 0xFF) as u8);
        out.push((pic_len & 0xFF) as u8);
        out.extend_from_slice(&pic);
    }

    let mask: u64 = if bits_per_sample == 32 {
        u32::MAX as u64
    } else {
        (1u64 << bits_per_sample) - 1
    };

    for (frame_no, chunk) in stereo_frames.chunks_exact(block_size).enumerate() {
        let mut frame = Vec::new();
        frame.push(0xFF);
        frame.push(0xF8);
        frame.push((bs_code << 4) | sr_code);
        frame.push((1u8 << 4) | (ss_code << 1)); // 2ch independent
        frame.extend_from_slice(&encode_flac_utf8_number(frame_no as u64));
        let crc8 = flac_crc8(&frame);
        frame.push(crc8);

        let mut bit_acc: u64 = 0;
        let mut bit_len: u32 = 0;
        let push_bits = |val: u64, nbits: u32, dst: &mut Vec<u8>, acc: &mut u64, len: &mut u32| {
            for shift in (0..nbits).rev() {
                let bit = (val >> shift) & 1;
                *acc = (*acc << 1) | bit;
                *len += 1;
                if *len == 8 {
                    dst.push(*acc as u8);
                    *acc = 0;
                    *len = 0;
                }
            }
        };

        for ch in 0..2 {
            // Verbatim subframe (`0 | 000001 | 0` = `0x02`, wasted_bits_flag = 0)
            push_bits(0x02, 8, &mut frame, &mut bit_acc, &mut bit_len);
            for &(l, r) in chunk {
                let sample = if ch == 0 { l } else { r };
                let raw = (sample as i64 as u64) & mask;
                push_bits(raw, bits_per_sample as u32, &mut frame, &mut bit_acc, &mut bit_len);
            }
        }
        if bit_len > 0 {
            frame.push((bit_acc << (8 - bit_len)) as u8);
        }
        let crc16 = flac_crc16(&frame);
        frame.extend_from_slice(&crc16.to_be_bytes());
        out.extend_from_slice(&frame);
    }

    out
}

/// Write a standard PCM RIFF WAV (`16`, `24`, or `32`-bit signed integer LE stereo).
fn write_pcm_wav(
    path: &Path,
    sample_rate: u32,
    bits_per_sample: u16,
    stereo_frames: &[(i32, i32)],
    odd_junk_chunk: Option<&[u8]>,
) {
    let channels: u16 = 2;
    let bytes_per_sample = (bits_per_sample / 8) as usize;
    let block_align = (channels as usize * bytes_per_sample) as u16;
    let byte_rate = sample_rate * (block_align as u32);

    let mut pcm = Vec::with_capacity(stereo_frames.len() * (block_align as usize));
    for &(l, r) in stereo_frames {
        for sample in [l, r] {
            match bits_per_sample {
                16 => pcm.extend_from_slice(&(sample as i16).to_le_bytes()),
                24 => {
                    let b = sample.to_le_bytes();
                    pcm.extend_from_slice(&b[0..3]);
                }
                32 => pcm.extend_from_slice(&sample.to_le_bytes()),
                other => panic!("unsupported WAV bit depth: {other}"),
            }
        }
    }

    let junk_wire_len = odd_junk_chunk
        .map(|j| 8 + j.len() + (j.len() & 1))
        .unwrap_or(0);
    let data_len = pcm.len() as u32;
    let data_pad = (pcm.len() & 1) as u32;
    let riff_size = 4u32 + (junk_wire_len as u32) + 24u32 + 8u32 + data_len + data_pad;

    let mut out = Vec::with_capacity((riff_size + 8) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    if let Some(junk) = odd_junk_chunk {
        out.extend_from_slice(b"JUNK");
        out.extend_from_slice(&(junk.len() as u32).to_le_bytes());
        out.extend_from_slice(junk);
        if (junk.len() & 1) != 0 {
            out.push(0x00); // 1-byte RIFF word-alignment pad
        }
    }

    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());

    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&pcm);
    if data_pad != 0 {
        out.push(0x00);
    }

    fs::write(path, out).expect("write synthetic WAV");
}

/// Build a minimal valid PNG payload (signature + `IHDR` 1400x1400 + `IEND`).
fn build_synthetic_high_res_png() -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    // IHDR chunk (13 bytes)
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1400u32.to_be_bytes());
    ihdr.extend_from_slice(&1400u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&ihdr);
    let mut crc_in = b"IHDR".to_vec();
    crc_in.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc32_ieee(&crc_in).to_be_bytes());
    // IEND chunk
    png.extend_from_slice(&0u32.to_be_bytes());
    png.extend_from_slice(b"IEND");
    png.extend_from_slice(&crc32_ieee(b"IEND").to_be_bytes());
    png
}

/// Build a Sony `.dsf` stereo file with explicit `0x00` tail block padding past `sample_count`
/// inside the 4096-byte per-channel DSF block (testing strict `0x69` zero-DC silence sanitization).
fn write_dsf_with_zero_tail_padding(
    path: &Path,
    dsd_sample_rate: u32,
    valid_bytes_per_channel: usize,
    active_lsb_byte: u8,
) {
    assert!(valid_bytes_per_channel > 0 && valid_bytes_per_channel < 4096);
    let block_size: usize = 4096;
    let channels: u32 = 2;
    let sample_count: u64 = (valid_bytes_per_channel as u64) * 8;
    let data_payload_len = block_size * (channels as usize);
    let data_chunk_size = 12u64 + (data_payload_len as u64);
    let total_file_size = 28u64 + 52u64 + data_chunk_size;

    let mut out = Vec::with_capacity(total_file_size as usize);
    // "DSD " chunk (28 bytes)
    out.extend_from_slice(b"DSD ");
    out.extend_from_slice(&28u64.to_le_bytes());
    out.extend_from_slice(&total_file_size.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes());

    // "fmt " chunk (52 bytes)
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&52u64.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // format version = 1
    out.extend_from_slice(&0u32.to_le_bytes()); // format id = 0 (DSD raw)
    out.extend_from_slice(&2u32.to_le_bytes()); // channel type = 2 (stereo)
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&dsd_sample_rate.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // bits_per_sample = 1 (LSB-first)
    out.extend_from_slice(&sample_count.to_le_bytes());
    out.extend_from_slice(&(block_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    // "data" chunk: valid_bytes_per_channel filled with `active_lsb_byte`, remaining tail filled with `0x00`!
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_chunk_size.to_le_bytes());
    for _ch in 0..channels {
        let mut blk = vec![0x00u8; block_size]; // intentional 0x00 DC-spike padding past sample_count
        for slot in &mut blk[..valid_bytes_per_channel] {
            *slot = active_lsb_byte;
        }
        out.extend_from_slice(&blk);
    }

    fs::write(path, out).expect("write synthetic DSF");
}

/// Build an uncompressed stereo Philips DSDIFF (`.dff`) file (`FRM8`/`DSD `).
fn write_stereo_dff(
    path: &Path,
    dsd_sample_rate: u32,
    bytes_per_channel: usize,
    active_msb_byte: u8,
) {
    let mut prop_body = Vec::new();
    prop_body.extend_from_slice(b"SND ");
    // FS subchunk
    prop_body.extend_from_slice(b"FS  ");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(&dsd_sample_rate.to_be_bytes());
    // CHNL subchunk (2 channels: SLFT, SRGT)
    prop_body.extend_from_slice(b"CHNL");
    prop_body.extend_from_slice(&10u64.to_be_bytes());
    prop_body.extend_from_slice(&2u16.to_be_bytes());
    prop_body.extend_from_slice(b"SLFTSRGT");
    // CMPR subchunk ("DSD ")
    prop_body.extend_from_slice(b"CMPR");
    prop_body.extend_from_slice(&10u64.to_be_bytes());
    prop_body.extend_from_slice(b"DSD ");
    prop_body.push(5);
    prop_body.extend_from_slice(b"DSD  ");

    let dsd_interleaved_len = bytes_per_channel * 2;
    let dsd_payload = vec![active_msb_byte; dsd_interleaved_len];
    let frm8_size = 4u64 + (12 + prop_body.len() as u64) + (12 + dsd_payload.len() as u64);

    let mut out = Vec::new();
    out.extend_from_slice(b"FRM8");
    out.extend_from_slice(&frm8_size.to_be_bytes());
    out.extend_from_slice(b"DSD ");

    out.extend_from_slice(b"PROP");
    out.extend_from_slice(&(prop_body.len() as u64).to_be_bytes());
    out.extend_from_slice(&prop_body);

    out.extend_from_slice(b"DSD ");
    out.extend_from_slice(&(dsd_payload.len() as u64).to_be_bytes());
    out.extend_from_slice(&dsd_payload);

    fs::write(path, out).expect("write synthetic DFF");
}

/// Build a Scarlet Book SACD `.iso` (2048-byte sectors) containing Master TOC (`SACDMTOC` at LSN 510),
/// `SACDText` (LSN 511), Stereo Area TOC (`TWOCHTOC` at LSN 544..548), Multichannel Area TOC
/// (`MULCHTOC` at LSN 570), and uncompressed stereo DSD64 audio sectors.
fn write_scarlet_book_sacd_iso(path: &Path) {
    const SECTOR: usize = 2048;
    const MASTER_TOC_LSN: usize = 510;
    const AREA1_LSN: usize = 544;
    const MULCH_LSN: usize = 570;
    const TRACK1_LSN: usize = 580;
    const TRACK1_LEN: usize = 4;
    const TRACK2_LSN: usize = 584;
    const TRACK2_LEN: usize = 4;
    const TOTAL_SECTORS: usize = 592;
    const MAX_TRACKS: usize = 255;

    let mut image = vec![0u8; TOTAL_SECTORS * SECTOR];
    let put_sector = |img: &mut [u8], lsn: usize, payload: &[u8; SECTOR]| {
        let start = lsn * SECTOR;
        img[start..start + SECTOR].copy_from_slice(payload);
    };

    // 1. SACDMTOC at LSN 510 (referencing BOTH Stereo Area 1 at 544 and Multichannel Area 2 at 570)
    let mut mtoc = [0u8; SECTOR];
    mtoc[0..8].copy_from_slice(b"SACDMTOC");
    mtoc[8] = 1;
    mtoc[9] = 20;
    let cat = b"SIGL-7001";
    mtoc[24..24 + cat.len()].copy_from_slice(cat);
    mtoc[64..68].copy_from_slice(&(AREA1_LSN as u32).to_be_bytes());
    mtoc[72..76].copy_from_slice(&(MULCH_LSN as u32).to_be_bytes());
    mtoc[82..84].copy_from_slice(&8u16.to_be_bytes());
    mtoc[118..120].copy_from_slice(&2026u16.to_be_bytes());
    mtoc[126] = 1;
    mtoc[136] = 1; // UTF-8 / ISO-646
    put_sector(&mut image, MASTER_TOC_LSN, &mtoc);

    // 2. SACDText at LSN 511
    let mut mtext = [0u8; SECTOR];
    mtext[0..8].copy_from_slice(b"SACDText");
    let album_title = b"Scarlet Book Reference Suite";
    let album_artist = b"HiResDesk Philharmonic";
    let mut cur = 48usize;
    mtext[16..18].copy_from_slice(&(cur as u16).to_be_bytes());
    mtext[cur..cur + album_title.len()].copy_from_slice(album_title);
    cur += album_title.len() + 1;
    mtext[18..20].copy_from_slice(&(cur as u16).to_be_bytes());
    mtext[cur..cur + album_artist.len()].copy_from_slice(album_artist);
    put_sector(&mut image, MASTER_TOC_LSN + 1, &mtext);

    // 3. TWOCHTOC at LSN 544 (uncompressed DSD64: sample_rate=2_822_400, frame_format=3)
    let mut twoch = [0u8; SECTOR];
    twoch[0..8].copy_from_slice(b"TWOCHTOC");
    twoch[10..12].copy_from_slice(&6u16.to_be_bytes());
    twoch[16..20].copy_from_slice(&2_822_400u32.to_be_bytes());
    twoch[20] = 0x04; // 64 * 44.1 kHz
    twoch[21] = 0x03; // uncompressed DSD 3-in-16
    twoch[32] = 2; // 2 channels
    twoch[69] = 2; // 2 stereo tracks
    twoch[90] = 1;
    twoch[128..130].copy_from_slice(&3u16.to_be_bytes());
    put_sector(&mut image, AREA1_LSN, &twoch);

    // 4. SACDTRL1 at LSN 545
    let mut trl1 = [0u8; SECTOR];
    trl1[0..8].copy_from_slice(b"SACDTRL1");
    for (i, (s_lsn, l_lsn)) in [
        (TRACK1_LSN as u32, TRACK1_LEN as u32),
        (TRACK2_LSN as u32, TRACK2_LEN as u32),
    ]
    .into_iter()
    .enumerate()
    {
        let s_off = 8 + i * 4;
        let l_off = 8 + MAX_TRACKS * 4 + i * 4;
        trl1[s_off..s_off + 4].copy_from_slice(&s_lsn.to_be_bytes());
        trl1[l_off..l_off + 4].copy_from_slice(&l_lsn.to_be_bytes());
    }
    put_sector(&mut image, AREA1_LSN + 1, &trl1);

    // 5. SACDTRL2 at LSN 546
    let mut trl2 = [0u8; SECTOR];
    trl2[0..8].copy_from_slice(b"SACDTRL2");
    for i in 0..2 {
        let d_off = 8 + MAX_TRACKS * 4 + i * 4;
        trl2[d_off] = 0;
        trl2[d_off + 1] = 1;
        trl2[d_off + 2] = 15;
    }
    put_sector(&mut image, AREA1_LSN + 2, &trl2);

    // 6. SACDTTxt at LSN 547
    let mut ttxt = [0u8; SECTOR];
    ttxt[0..8].copy_from_slice(b"SACDTTxt");
    let mut tcur = 16usize;
    for (i, (title, perf)) in [
        (&b"Overture in DSD"[..], &b"HiResDesk Philharmonic"[..]),
        (&b"Adagio Sostenuto"[..], &b"HiResDesk Philharmonic"[..]),
    ]
    .into_iter()
    .enumerate()
    {
        let p_off = 8 + i * 2;
        ttxt[p_off..p_off + 2].copy_from_slice(&(tcur as u16).to_be_bytes());
        ttxt[tcur..tcur + 4].copy_from_slice(&[0x00, 0x00, 0x00, 0x02]);
        tcur += 4;
        ttxt[tcur] = 0x01;
        ttxt[tcur + 1] = 0x00;
        tcur += 2;
        ttxt[tcur..tcur + title.len()].copy_from_slice(title);
        tcur += title.len() + 1;
        ttxt[tcur] = 0x02;
        ttxt[tcur + 1] = 0x00;
        tcur += 2;
        ttxt[tcur..tcur + perf.len()].copy_from_slice(perf);
        tcur += perf.len() + 1;
        tcur = (tcur + 3) & !3;
    }
    put_sector(&mut image, AREA1_LSN + 3, &ttxt);

    // 7. SACD_IGL at LSN 548
    let mut igl = [0u8; SECTOR];
    igl[0..8].copy_from_slice(b"SACD_IGL");
    igl[8..20].copy_from_slice(b"JPR502600001");
    igl[20..32].copy_from_slice(b"JPR502600002");
    put_sector(&mut image, AREA1_LSN + 4, &igl);

    // 8. MULCHTOC at LSN 570 (5.1ch area TOC)
    let mut mch = [0u8; SECTOR];
    mch[0..8].copy_from_slice(b"MULCHTOC");
    mch[32] = 6;
    put_sector(&mut image, MULCH_LSN, &mch);

    // 9. Audio sectors filled with deterministic balanced DSD pattern (`0x69` / `0x96`)
    let mut sec_t1 = [0x69u8; SECTOR];
    sec_t1[0] = 0xA5;
    let mut sec_t2 = [0x96u8; SECTOR];
    sec_t2[0] = 0x5A;
    for rel in 0..TRACK1_LEN {
        put_sector(&mut image, TRACK1_LSN + rel, &sec_t1);
    }
    for rel in 0..TRACK2_LEN {
        put_sector(&mut image, TRACK2_LSN + rel, &sec_t2);
    }

    fs::write(path, image).expect("write synthetic Scarlet Book SACD ISO");
}

/// Issue a raw HTTP/1.1 loopback request (`GET`/`HEAD`) with optional `Range` header.
fn http_loopback_get(url: &str, range: Option<&str>) -> (String, Vec<u8>) {
    let rest = url.strip_prefix("http://").expect("http:// loopback url");
    let (host_port, rel_path) = rest.split_once('/').expect("url path");
    let mut stream = TcpStream::connect(host_port).expect("connect to loopback server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");

    let mut req = format!("GET /{rel_path} HTTP/1.1\r\nHost: {host_port}\r\n");
    if let Some(r) = range {
        req.push_str(&format!("Range: {r}\r\n"));
    }
    req.push_str("Connection: close\r\n\r\n");

    stream.write_all(req.as_bytes()).expect("send HTTP request");
    stream.flush().expect("flush HTTP request");

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read HTTP response");

    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header separator");
    let headers = String::from_utf8_lossy(&raw[..sep]).into_owned();
    let body = raw[sep + 4..].to_vec();
    (headers, body)
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Build a minimal uncompressed ZIP archive with raw `entry_name_bytes` (e.g. legacy GBK CP936
/// bytes without UTF-8 flag bit 11, or crafted Zip-Slip paths).
fn write_raw_zip_with_bytes_name(zip_path: &Path, entry_name_bytes: &[u8], payload: &[u8]) {
    let crc = crc32_ieee(payload);
    let size = payload.len() as u32;
    let name_len = entry_name_bytes.len() as u16;

    let mut buf = Vec::new();
    // Local file header
    buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // flags = 0 (non-UTF-8!)
    buf.extend_from_slice(&0u16.to_le_bytes()); // store
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(entry_name_bytes);
    buf.extend_from_slice(payload);

    let cd_offset = buf.len() as u32;
    // Central directory header
    buf.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes());
    buf.extend_from_slice(&20u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(entry_name_bytes);

    let cd_size = (buf.len() as u32) - cd_offset;
    // End of central directory
    buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes());

    fs::write(zip_path, buf).expect("write raw synthetic ZIP");
}

// =============================================================================
// Matrix 1: PCM Full Spec (16/44.1k .. 32/384k), RF64 >4GB ds64, Odd Chunk & Cover
// =============================================================================

#[test]
fn matrix_1_pcm_full_spec_rf64_odd_chunks_and_embedded_cover_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let album_dir = tmp.path().join("Matrix1_HiRes_PCM_Suite");
    fs::create_dir_all(&album_dir).unwrap();

    let specs: &[(u16, u32, &str)] = &[
        (16, 44_100, "01_RedBook_16_44k"),
        (24, 48_000, "02_Studio_24_48k"),
        (24, 96_000, "03_Master_24_96k"),
        (24, 192_000, "04_Ultra_24_192k"),
        (32, 384_000, "05_DXD_32_384k"),
    ];

    let high_res_png = build_synthetic_high_res_png();

    for (idx, &(bits, sr, stem)) in specs.iter().enumerate() {
        let frames_count = 192 * 4; // 768 frames
        let mut frames = Vec::with_capacity(frames_count);
        let peak: f64 = match bits {
            16 => 30_000.0,
            24 => 7_500_000.0,
            32 => 1_900_000_000.0,
            _ => unreachable!(),
        };
        for i in 0..frames_count {
            let phase = (i as f64) * 0.09;
            let l = (phase.sin() * peak).round() as i32 | 1;
            let r = (phase.cos() * peak).round() as i32 | 3;
            frames.push((l, r));
        }

        // 1a. Synthesize WAV (track 3 includes an odd-length 7-byte JUNK chunk + 1-byte RIFF pad!)
        let wav_path = album_dir.join(format!("{stem}.wav"));
        let odd_junk = if idx == 2 {
            Some(&b"ODD7PAD"[..]) // 7 bytes -> 1-byte RIFF pad
        } else {
            None
        };
        write_pcm_wav(&wav_path, sr, bits, &frames, odd_junk);

        let wav_meta = probe_audio_file(&wav_path, false);
        assert_eq!(wav_meta.format, "WAV");
        assert_eq!(wav_meta.sample_rate, sr, "WAV sample_rate mismatch for {stem}");
        assert_eq!(wav_meta.bit_depth, bits, "WAV bit_depth mismatch for {stem}");
        assert_eq!(wav_meta.channels, 2);
        assert!(wav_meta.duration_secs > 0.0);

        // 1b. Synthesize RFC 9639 FLAC (track 4 embeds 1400x1400 high-res CoverFront PNG!)
        let flac_path = album_dir.join(format!("{stem}.flac"));
        let cover_opt = if idx == 3 {
            Some(high_res_png.as_slice())
        } else {
            None
        };
        let flac_bytes = build_rfc9639_verbatim_flac(sr, bits, 192, &frames, cover_opt);
        fs::write(&flac_path, flac_bytes).unwrap();

        let flac_meta = probe_audio_file(&flac_path, true);
        assert_eq!(flac_meta.format, "FLAC");
        assert_eq!(flac_meta.sample_rate, sr, "FLAC sample_rate mismatch for {stem}");
        assert_eq!(flac_meta.bit_depth, bits, "FLAC bit_depth mismatch for {stem}");
        assert_eq!(flac_meta.channels, 2);
        if idx == 3 {
            let (cov_bytes, cov_ext) = flac_meta
                .embedded_cover
                .expect("embedded high-res FLAC cover must be extracted");
            assert_eq!(cov_ext, "png");
            assert_eq!(cov_bytes, high_res_png);
        }
    }

    // 1c. Synthesize RF64 WAV with `ds64` >4GB logical `data_size` (1,000,000,000 frames @ 24/96k = 6.0 GB)
    //     plus an odd-length 9-byte JUNK chunk (+ 1 alignment pad byte) before `fmt `.
    let rf64_path = album_dir.join("06_RF64_Over4GB_24_96k.wav");
    let frames_64: u64 = 1_000_000_000;
    let data_bytes_64: u64 = frames_64 * 6; // 6,000,000,000 bytes (> 4 GiB)
    let riff_size_64: u64 = data_bytes_64 + 90;
    let mut rf64 = Vec::new();
    rf64.extend_from_slice(b"RF64");
    rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64.extend_from_slice(b"WAVE");
    rf64.extend_from_slice(b"ds64");
    rf64.extend_from_slice(&28u32.to_le_bytes());
    rf64.extend_from_slice(&riff_size_64.to_le_bytes());
    rf64.extend_from_slice(&data_bytes_64.to_le_bytes());
    rf64.extend_from_slice(&frames_64.to_le_bytes());
    rf64.extend_from_slice(&0u32.to_le_bytes());
    rf64.extend_from_slice(b"JUNK");
    rf64.extend_from_slice(&9u32.to_le_bytes());
    rf64.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 0]); // 9-byte odd chunk + 1 pad byte
    rf64.extend_from_slice(b"fmt ");
    rf64.extend_from_slice(&16u32.to_le_bytes());
    rf64.extend_from_slice(&1u16.to_le_bytes());
    rf64.extend_from_slice(&2u16.to_le_bytes());
    rf64.extend_from_slice(&96_000u32.to_le_bytes());
    rf64.extend_from_slice(&(96_000u32 * 6).to_le_bytes());
    rf64.extend_from_slice(&6u16.to_le_bytes());
    rf64.extend_from_slice(&24u16.to_le_bytes());
    rf64.extend_from_slice(b"data");
    rf64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    rf64.extend_from_slice(&[0u8; 48]);
    fs::write(&rf64_path, rf64).unwrap();

    let rf64_meta = probe_audio_file(&rf64_path, false);
    assert_eq!(rf64_meta.format, "WAV");
    assert_eq!(rf64_meta.sample_rate, 96_000);
    assert_eq!(rf64_meta.bit_depth, 24);
    assert_eq!(rf64_meta.channels, 2);
    let expected_rf64_dur = (frames_64 as f64) / 96_000.0;
    assert!(
        (rf64_meta.duration_secs - expected_rf64_dur).abs() < 1e-2,
        "RF64 >4GB logical duration mismatch: got {}, expected {}",
        rf64_meta.duration_secs,
        expected_rf64_dur
    );

    // 1d. Scan full album folder through `LibraryService::scan_album_folder` in isolated sandbox
    let db = Database::new_in_memory().unwrap();
    let covers_cache = tmp.path().join("covers_cache");
    fs::create_dir_all(&covers_cache).unwrap();
    let library = LibraryService::with_covers_dir(db.clone(), covers_cache);

    let albums = library.scan_album_folder(&album_dir).unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].track_count, 11); // 5 WAV + 5 FLAC + 1 RF64 WAV
    assert!(
        albums[0]
            .cover_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file()),
        "embedded high-res cover must be cached and linked on scanned LocalAlbum"
    );

    let tracks = db.get_album_tracks(&albums[0].id).unwrap();
    assert_eq!(tracks.len(), 11);
    assert!(tracks.iter().any(|t| t.sample_rate == 384_000 && t.bit_depth == 32));
    assert!(tracks.iter().any(|t| t.sample_rate == 192_000 && t.bit_depth == 24));
    assert!(tracks.iter().any(|t| t.sample_rate == 44_100 && t.bit_depth == 16));
}

// =============================================================================
// Matrix 2: DSD64/128/256 + DoP v1.1 Zero-DC + SACD .iso + Headless libmpv FFI
// =============================================================================

#[test]
fn matrix_2_dsd_dop_zero_dc_scarlet_book_sacd_iso_and_headless_libmpv_ffi() {
    let tmp = TempDir::new().unwrap();
    let dop_server = DopStreamServer::new().unwrap();

    // 2a. DSD64, DSD128, DSD256 in BOTH `.dsf` (with `0x00` tail block padding past `sample_count`)
    //     and `.dff` (with odd-byte channel count to verify half-frame `0x69` zero-DC tail padding).
    let dsd_tiers: &[(u32, u32, &str)] = &[
        (2_822_400, 176_400, "DSD64"),
        (5_644_800, 352_800, "DSD128"),
        (11_289_600, 705_600, "DSD256"),
    ];

    for &(dsd_sr, expected_dop_sr, label) in dsd_tiers {
        assert_eq!(dop_pcm_sample_rate(dsd_sr).unwrap(), expected_dop_sr);

        // `.dsf`: 17 valid bytes per channel (= 8.5 DoP frames -> 9 valid DoP frames, where the
        // second byte of frame 8 and ALL remaining 4079 bytes of the 4096-byte DSF block are `0x00` on disk!).
        // note: active_lsb_byte = 0xD2 -> reverse_bits() = 0x4B in MSB-first DoP payload.
        let dsf_path = tmp.path().join(format!("{label}_padded.dsf"));
        write_dsf_with_zero_tail_padding(&dsf_path, dsd_sr, 17, 0xD2);

        let dsf_meta = probe_audio_file(&dsf_path, false);
        assert_eq!(dsf_meta.format, label);
        assert_eq!(dsf_meta.sample_rate, dsd_sr);
        assert_eq!(dsf_meta.bit_depth, 1);

        let prep_dsf = dop_server.register_dsd_file(&dsf_path).unwrap();
        assert_eq!(prep_dsf.dop_pcm_sample_rate, expected_dop_sr);
        assert_eq!(prep_dsf.dsd_sample_rate, dsd_sr);
        assert_eq!(prep_dsf.channels, 2);

        // Full 200 OK DoP stream check
        let (hdr_200, body_200) = http_loopback_get(&prep_dsf.url, None);
        assert!(hdr_200.starts_with("HTTP/1.1 200 OK"), "unexpected DoP header: {hdr_200}");
        assert_eq!(body_200.len() as u64, prep_dsf.total_virtual_bytes);
        assert_eq!(&body_200[0..4], b"RIFF");
        assert_eq!(&body_200[8..12], b"WAVE");
        let wav_sr = u32::from_le_bytes(body_200[24..28].try_into().unwrap());
        let wav_bits = u16::from_le_bytes(body_200[34..36].try_into().unwrap());
        assert_eq!(wav_sr, expected_dop_sr);
        assert_eq!(wav_bits, 24);

        let pcm = &body_200[44..];
        assert_eq!(pcm.len() % 6, 0);
        let total_frames = pcm.len() / 6;
        assert!(total_frames >= 9);

        for (f_idx, frame) in pcm.chunks_exact(6).enumerate() {
            let expected_marker = dop_marker_for_frame(f_idx as u64);
            assert_eq!(frame[2], expected_marker, "{label} L marker mismatch at frame {f_idx}");
            assert_eq!(frame[5], expected_marker, "{label} R marker mismatch at frame {f_idx}");

            if f_idx < 8 {
                // First 16 valid DSD bytes -> reversed 0xD2 == 0x4B
                assert_eq!(frame[1], 0x4B);
                assert_eq!(frame[0], 0x4B);
                assert_eq!(frame[4], 0x4B);
                assert_eq!(frame[3], 0x4B);
            } else if f_idx == 8 {
                // 17th byte is valid (older byte in frame[1]/frame[4] = 0x4B),
                // 18th byte is past sample_count -> MUST be sanitized from `0x00` to `0x69` zero-DC silence!
                assert_eq!(frame[1], 0x4B);
                assert_eq!(frame[0], 0x69, "{label} DSF tail byte must be 0x69 zero-DC silence, never 0x00!");
                assert_eq!(frame[4], 0x4B);
                assert_eq!(frame[3], 0x69, "{label} DSF tail byte must be 0x69 zero-DC silence, never 0x00!");
            } else {
                // Any trailing padding frames must strictly contain `0x69` zero-DC silence (0 `0x00` bytes!)
                assert_eq!(frame[0], 0x69);
                assert_eq!(frame[1], 0x69);
                assert_eq!(frame[3], 0x69);
                assert_eq!(frame[4], 0x69);
            }
        }

        // Odd-frame `206 Partial Content` HTTP `Range` seek (frame 3 -> byte offset 44 + 3*6 = 62 -> marker MUST start at 0xFA!)
        let odd_offset = 44 + 3 * 6;
        let (hdr_206, body_206) =
            http_loopback_get(&prep_dsf.url, Some(&format!("bytes={odd_offset}-{}", odd_offset + 23)));
        assert!(hdr_206.starts_with("HTTP/1.1 206 Partial Content"), "expected 206: {hdr_206}");
        assert_eq!(body_206.len(), 24); // 4 frames: 3 (0xFA), 4 (0x05), 5 (0xFA), 6 (0x05)
        assert_eq!(body_206[2], 0xFA);
        assert_eq!(body_206[5], 0xFA);
        assert_eq!(body_206[8], 0x05);
        assert_eq!(body_206[14], 0xFA);
        assert_eq!(body_206[20], 0x05);
        assert_eq!(&body_206[..], &body_200[odd_offset..odd_offset + 24]);

        // `.dff` with odd 19 bytes/channel (= 9.5 DoP frames -> frame 9 newer byte padded with 0x69!)
        let dff_path = tmp.path().join(format!("{label}_odd.dff"));
        write_stereo_dff(&dff_path, dsd_sr, 19, 0x3C);

        let dff_meta = probe_audio_file(&dff_path, false);
        assert_eq!(dff_meta.format, label);
        assert_eq!(dff_meta.sample_rate, dsd_sr);

        let prep_dff = dop_server.register_dsd_file(&dff_path).unwrap();
        let (dff_hdr, dff_body) = http_loopback_get(&prep_dff.url, None);
        assert!(dff_hdr.starts_with("HTTP/1.1 200 OK"));
        let dff_pcm = &dff_body[44..];
        assert_eq!(dff_pcm.len(), 10 * 6);
        let last_frame = &dff_pcm[9 * 6..10 * 6];
        assert_eq!(last_frame[2], 0xFA); // frame 9 is odd -> 0xFA
        assert_eq!(last_frame[1], 0x3C); // 19th byte valid
        assert_eq!(last_frame[0], 0x69); // 20th byte padded with 0x69 zero-DC silence!
    }

    // 2b. Synthesize Scarlet Book SACD `.iso` with Stereo + Multichannel TOC -> verify parsing,
    //     `SacdLoopbackServer` HTTP `Range` streaming, and `extract_sacd_iso_to_dsf` export!
    let iso_path = tmp.path().join("ScarletBook_Hybrid.iso");
    write_scarlet_book_sacd_iso(&iso_path);
    assert!(is_sacd_iso_file(&iso_path));

    let sacd_info = inspect_sacd_iso(&iso_path).unwrap();
    assert_eq!(sacd_info.album_title, "Scarlet Book Reference Suite");
    assert_eq!(sacd_info.artist, "HiResDesk Philharmonic");
    assert_eq!(sacd_info.catalog_number, "SIGL-7001");
    assert_eq!(sacd_info.year, Some(2026));
    assert_eq!(sacd_info.sample_rate, 2_822_400);
    assert!(!sacd_info.is_dst_compressed);
    assert!(sacd_info.has_multichannel_area, "MULCHTOC multichannel area must be detected");
    assert_eq!(sacd_info.tracks.len(), 2);
    assert_eq!(sacd_info.tracks[0].title, "Overture in DSD");
    assert_eq!(sacd_info.tracks[0].isrc.as_deref(), Some("JPR502600001"));
    assert_eq!(sacd_info.tracks[1].title, "Adagio Sostenuto");

    let sacd_server = SacdLoopbackServer::new().unwrap();
    let sacd_dop_url = sacd_server.register_track_dop_wav(&iso_path, 1).unwrap();
    let (sacd_200_hdr, sacd_200_body) = http_loopback_get(&sacd_dop_url, None);
    assert!(sacd_200_hdr.starts_with("HTTP/1.1 200 OK"));
    assert_eq!(&sacd_200_body[0..4], b"RIFF");
    assert_eq!(sacd_200_body[44 + 2], 0x05);
    assert_eq!(sacd_200_body[44 + 6 + 2], 0xFA);

    // Odd-frame Range seek on SACD DoP stream (frame 5 -> offset 44 + 30 = 74)
    let (sacd_206_hdr, sacd_206_body) = http_loopback_get(&sacd_dop_url, Some("bytes=74-91"));
    assert!(sacd_206_hdr.starts_with("HTTP/1.1 206 Partial Content"));
    assert_eq!(sacd_206_body.len(), 18); // frames 5, 6, 7
    assert_eq!(sacd_206_body[2], 0xFA);
    assert_eq!(sacd_206_body[8], 0x05);
    assert_eq!(sacd_206_body[14], 0xFA);
    assert_eq!(&sacd_206_body[..], &sacd_200_body[74..92]);

    let sacd_dsf_url = sacd_server.register_track_dsf(&iso_path, 2).unwrap();
    let (dsf_206_hdr, dsf_206_body) = http_loopback_get(&sacd_dsf_url, Some("bytes=0-91"));
    assert!(dsf_206_hdr.starts_with("HTTP/1.1 206 Partial Content"));
    assert_eq!(&dsf_206_body[0..4], b"DSD ");
    assert_eq!(&dsf_206_body[28..32], b"fmt ");
    assert_eq!(&dsf_206_body[80..84], b"data");

    // Export SACD `.iso` tracks to standalone `.dsf` files
    let export_dir = tmp.path().join("sacd_exported_dsf");
    let export_ctl = SacdExportControl::new();
    let export_res =
        extract_sacd_iso_to_dsf(&iso_path, Some(&export_dir), None, &export_ctl, |_| {}).unwrap();
    assert!(!export_res.cancelled);
    assert_eq!(export_res.tracks_exported, 2);
    assert_eq!(export_res.files_written.len(), 2);
    for written in &export_res.files_written {
        let p = Path::new(written);
        assert!(p.is_file());
        let exported_meta = probe_audio_file(p, false);
        assert_eq!(exported_meta.format, "DSD64");
        assert_eq!(exported_meta.sample_rate, 2_822_400);
        assert_eq!(exported_meta.bit_depth, 1);
    }

    // 2c. Real bundled `src-tauri/resources/libmpv-2.dll` headless (`ao=null`) C ABI FFI verification
    let mpv_lib = MpvLibrary::load().expect("bundled libmpv-2.dll must load cleanly");
    assert!(mpv_lib.loaded_path.is_file(), "loaded_path must exist on disk");

    // Direct raw C ABI lifecycle with `ao=null` before `mpv_initialize`
    unsafe {
        let raw_handle = (mpv_lib.mpv_create)();
        assert!(!raw_handle.is_null(), "mpv_create() must return valid handle");
        assert_eq!(
            (mpv_lib.mpv_set_option_string)(raw_handle, c"ao".as_ptr(), c"null".as_ptr()),
            0
        );
        assert_eq!(
            (mpv_lib.mpv_set_option_string)(raw_handle, c"vid".as_ptr(), c"no".as_ptr()),
            0
        );
        assert_eq!(
            (mpv_lib.mpv_set_option_string)(raw_handle, c"idle".as_ptr(), c"yes".as_ptr()),
            0
        );
        assert_eq!(
            (mpv_lib.mpv_initialize)(raw_handle),
            0,
            "mpv_initialize() with ao=null must succeed"
        );
        let ver_ptr = (mpv_lib.mpv_get_property_string)(raw_handle, c"mpv-version".as_ptr());
        assert!(!ver_ptr.is_null());
        let ver_str = CStr::from_ptr(ver_ptr).to_string_lossy().into_owned();
        (mpv_lib.mpv_free)(ver_ptr.cast());
        assert!(ver_str.to_ascii_lowercase().contains("mpv"), "unexpected mpv-version: {ver_str}");
        (mpv_lib.mpv_terminate_destroy)(raw_handle);
    }

    // High-level `MpvEngine` wrapper: headless `ao=null`, interior-NUL property safety, WAV load & clean Drop
    let engine = MpvEngine::with_library(mpv_lib, false, None)
        .expect("MpvEngine::with_library must initialize");
    engine
        .set_property_string("ao", "null")
        .expect("switching MpvEngine to headless ao=null must succeed");

    // Interior-NUL safety: `sanitize_cstring` strips interior `\0` bytes in-place without panic!
    let _ = engine.set_property_string("title\0", "HiRes\0SafeTitle");
    assert!(
        engine.get_property_string("mpv-version\0unknown_suffix").is_none(),
        "unknown property with interior NUL must safely return None without FFI panic"
    );
    let ver_safe = engine
        .get_property_string("mpv-\0version")
        .expect("interior-NUL stripped 'mpv-\\0version' -> 'mpv-version' must return Some");
    assert!(ver_safe.to_ascii_lowercase().contains("mpv"));

    let headless_wav = tmp.path().join("headless_ffi_probe.wav");
    let short_frames: Vec<(i32, i32)> = (0..2400).map(|i| ((i * 7) % 12000, -(i * 7) % 12000)).collect();
    write_pcm_wav(&headless_wav, 48_000, 16, &short_frames, None);
    let wav_arg = headless_wav.to_string_lossy().into_owned();
    engine
        .command(&["loadfile", &wav_arg, "replace"])
        .expect("headless loadfile must succeed");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_mpv_activity = false;
    while Instant::now() < deadline {
        let events = engine.drain_events();
        if !events.is_empty() {
            saw_mpv_activity = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(saw_mpv_activity, "headless libmpv must emit start/load events for WAV");
    let _ = engine.command(&["stop"]);
    drop(engine); // exercises `mpv_terminate_destroy` cleanly
}

// =============================================================================
// Matrix 3: Complex CUE Encodings, `.wav -> .flac` Mismatch & Whole-Image Dedup
// =============================================================================

#[test]
fn matrix_3_complex_cue_encodings_wav_to_flac_mismatch_and_whole_image_dedup() {
    let tmp = TempDir::new().unwrap();

    // Verify exact 1/75s (588 stereo frames @ 44.1 kHz) Red Book sector math
    let ts_37 = parse_cue_timestamp("01:02:37").expect("valid MM:SS:FF");
    assert!((ts_37 - (62.0 + 37.0 / 75.0)).abs() < 1e-12);
    assert_eq!((ts_37 * 44_100.0).round() as u64, 62 * 44_100 + 37 * 588);

    // Build a 12-second 44.1 kHz / 16-bit FLAC backing image (`CDImage.flac`) while every CUE
    // sheet intentionally declares `FILE "CDImage.wav" WAVE`!
    let total_44k_frames = 44_100 * 12; // 529,200 frames = exact multiple of 192 (192 * 2756.25 -> use 529,152 = 192 * 2756)
    let flac_frames_count = 192 * 2756; // ~11.9989s
    let backing_frames: Vec<(i32, i32)> = (0..flac_frames_count)
        .map(|i| {
            let s = (((i as f64) * 0.05).sin() * 18_000.0) as i32;
            (s, -s)
        })
        .collect();
    let _ = total_44k_frames;
    let backing_flac_bytes = build_rfc9639_verbatim_flac(44_100, 16, 192, &backing_frames, None);

    struct CueCase<'a> {
        folder: &'a str,
        encoding: &'a str,
        album_title: &'a str,
        performer: &'a str,
        t1_title: &'a str,
        t2_title: &'a str,
        t3_title: &'a str,
        add_redundant_flac_cue: bool,
    }

    let cases = [
        CueCase {
            folder: "01_UTF8_Plain",
            encoding: "utf8",
            album_title: "Symphony \"No. 9\" Master",
            performer: "Herbert von Karajan",
            t1_title: "Allegro \"Ma Non Troppo\"",
            t2_title: "Molto Vivace",
            t3_title: "Adagio Molto",
            add_redundant_flac_cue: true,
        },
        CueCase {
            folder: "02_UTF8_BOM",
            encoding: "utf8-bom",
            album_title: "Goldberg Variations (1981 Studio)",
            performer: "Glenn Gould",
            t1_title: "Aria \"Da Capo\"",
            t2_title: "Variation 1",
            t3_title: "Variation 2",
            add_redundant_flac_cue: false,
        },
        CueCase {
            folder: "03_GBK_CP936",
            encoding: "gbk",
            album_title: "渡口·发烧人声母带",
            performer: "蔡琴",
            t1_title: "渡口 \"经典版\"",
            t2_title: "你的眼神",
            t3_title: "被遗忘的时光",
            add_redundant_flac_cue: false,
        },
        CueCase {
            folder: "04_Shift_JIS",
            encoding: "shift-jis",
            album_title: "春の海・尺八と箏",
            performer: "久石譲",
            t1_title: "春の海 \"第一楽章\"",
            t2_title: "千と千尋",
            t3_title: "風のとおり道",
            add_redundant_flac_cue: false,
        },
    ];

    let db = Database::new_in_memory().unwrap();
    let covers_dir = tmp.path().join("cue_covers_cache");
    fs::create_dir_all(&covers_dir).unwrap();
    let library = LibraryService::with_covers_dir(db.clone(), covers_dir);

    for case in &cases {
        let dir = tmp.path().join(case.folder);
        fs::create_dir_all(&dir).unwrap();

        let flac_image_path = dir.join("CDImage.flac");
        fs::write(&flac_image_path, &backing_flac_bytes).unwrap();

        let esc_album = case.album_title.replace('"', "\\\"");
        let esc_t1 = case.t1_title.replace('"', "\\\"");
        let cue_text = format!(
            "REM GENRE Classical\r\n\
             REM DATE 1985\r\n\
             PERFORMER \"{}\"\r\n\
             TITLE \"{}\"\r\n\
             FILE \"CDImage.wav\" WAVE\r\n\
               TRACK 01 AUDIO\r\n\
                 TITLE \"{}\"\r\n\
                 PERFORMER \"{}\"\r\n\
                 INDEX 00 00:00:00\r\n\
                 INDEX 01 00:00:37\r\n\
               TRACK 02 AUDIO\r\n\
                 TITLE \"{}\"\r\n\
                 INDEX 00 00:03:50\r\n\
                 INDEX 01 00:04:13\r\n\
               TRACK 03 AUDIO\r\n\
                 TITLE \"{}\"\r\n\
                 INDEX 00 00:07:60\r\n\
                 INDEX 01 00:08:02\r\n",
            case.performer, esc_album, esc_t1, case.performer, case.t2_title, case.t3_title
        );

        let raw_cue_bytes: Vec<u8> = match case.encoding {
            "utf8" => cue_text.as_bytes().to_vec(),
            "utf8-bom" => {
                let mut v = vec![0xEF, 0xBB, 0xBF];
                v.extend_from_slice(cue_text.as_bytes());
                v
            }
            "gbk" => {
                let (cow, _, _) = GBK.encode(&cue_text);
                cow.into_owned()
            }
            "shift-jis" => {
                let (cow, _, _) = SHIFT_JIS.encode(&cue_text);
                cow.into_owned()
            }
            _ => unreachable!(),
        };

        let cue_path = dir.join("CDImage.wav.cue");
        fs::write(&cue_path, &raw_cue_bytes).unwrap();

        if case.add_redundant_flac_cue {
            let dup_text = cue_text.replace("CDImage.wav", "CDImage.flac");
            fs::write(dir.join("CDImage.flac.cue"), dup_text.as_bytes()).unwrap();
        }

        // Direct CUE parser & `.wav -> .flac` fallback check
        let decoded = decode_cue_bytes(&raw_cue_bytes);
        let resolved_backing = resolve_cue_audio_file(&dir, &cue_path, "CDImage.wav");
        assert_eq!(resolved_backing, flac_image_path);

        let sheet = parse_cue_str(&decoded, &cue_path, &dir).unwrap();
        assert_eq!(sheet.album_title.as_deref(), Some(case.album_title));
        assert_eq!(sheet.album_performer.as_deref(), Some(case.performer));
        assert_eq!(sheet.tracks.len(), 3);

        // Verify exact 1/75s (588-frame) sector accuracy & INDEX 00 pre-gap handling
        // Track 1 starts at INDEX 01 = 00:00:37 (37/75s) with INDEX 00 = 00:00:00 and ends at Track 2's INDEX 00 = 00:03:50!
        assert_eq!(sheet.tracks[0].index00_secs, Some(0.0));
        assert!((sheet.tracks[0].start_secs - (37.0 / 75.0)).abs() < 1e-9);
        assert_eq!(
            (sheet.tracks[0].start_secs * 44_100.0).round() as u64,
            37 * 588
        );
        assert!((sheet.tracks[0].end_secs.unwrap() - (3.0 + 50.0 / 75.0)).abs() < 1e-9);
        assert!((sheet.tracks[1].index00_secs.unwrap() - (3.0 + 50.0 / 75.0)).abs() < 1e-9);

        assert!((sheet.tracks[1].start_secs - (4.0 + 13.0 / 75.0)).abs() < 1e-9);
        assert_eq!(
            (sheet.tracks[1].start_secs * 44_100.0).round() as u64,
            (4 * 75 + 13) * 588
        );
        assert!((sheet.tracks[2].start_secs - (8.0 + 2.0 / 75.0)).abs() < 1e-9);

        // Full `LibraryService::scan_album_folder` verification: MUST index ONLY the 3 virtual CUE
        // tracks and NEVER duplicate `CDImage.flac` as a 4th whole-image standalone track!
        let scanned_albums = library.scan_album_folder(&dir).unwrap();
        assert_eq!(scanned_albums.len(), 1, "expected 1 album for {}", case.folder);
        assert_eq!(
            scanned_albums[0].track_count, 3,
            "CDImage.flac and redundant .cue must NEVER create duplicate tracks in {}",
            case.folder
        );
        assert_eq!(scanned_albums[0].title, case.album_title);

        let db_tracks = db.get_album_tracks(&scanned_albums[0].id).unwrap();
        assert_eq!(db_tracks.len(), 3);
        assert!(
            db_tracks.iter().all(|t| t.cue_path.is_some()),
            "every indexed track in {} must be a virtual CUE slice, zero standalone CDImage.flac",
            case.folder
        );
        assert_eq!(db_tracks[0].title, case.t1_title);
        assert_eq!(db_tracks[1].title, case.t2_title);
        assert_eq!(db_tracks[2].title, case.t3_title);
        assert!((db_tracks[0].start_secs - (37.0 / 75.0)).abs() < 1e-6);
    }
}

// =============================================================================
// Matrix 4: Forensic Master Purity, Fake Lossless, LSB Padding & Acoustic Decay
// =============================================================================

#[test]
fn matrix_4_forensic_master_purity_and_effective_bit_depth() {
    let tmp = TempDir::new().unwrap();
    let tau = std::f64::consts::TAU;

    // 4a. Genuine `24-bit / 96 kHz` wide-band master (harmonics + ultrasonic energy up to 42 kHz + active LSBs)
    let len = 16_384usize;
    let mut lcg = 0x9E37_79B9_7F4A_7C15u64;
    let mut true_24_96_frames = Vec::with_capacity(len);
    for n in 0..len {
        let t = (n as f64) / 96_000.0;
        let mut s = 0.0_f64;
        let mut freq = 300.0_f64;
        let mut k = 1u32;
        while freq <= 42_000.0 {
            let amp = 0.16 / (1.0 + freq / 6_500.0);
            s += amp * (tau * freq * t + (k as f64) * 0.43).sin();
            freq += 650.0;
            k += 1;
        }
        lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
        let dither = (((lcg >> 33) as f64) / (u32::MAX as f64) - 0.5) * 4e-6;
        let l = ((s + dither).clamp(-0.95, 0.95) * 8_388_607.0).round() as i32 | 1;
        let r = ((-s + dither).clamp(-0.95, 0.95) * 8_388_607.0).round() as i32 | 2;
        true_24_96_frames.push((l, r));
    }
    let true_master_flac = tmp.path().join("01_true_master_24_96.flac");
    fs::write(
        &true_master_flac,
        build_rfc9639_verbatim_flac(96_000, 24, 1024, &true_24_96_frames, None),
    )
    .unwrap();

    let rep_true = inspect_track_purity(&true_master_flac).unwrap();
    assert!(rep_true.integrity_ok);
    assert_eq!(rep_true.container_bit_depth, 24);
    assert_eq!(rep_true.effective_bit_depth, 24);
    assert_eq!(rep_true.purity_verdict, "trueMaster");
    assert_eq!(
        rep_true.spectrum.as_ref().map(|s| s.verdict.as_str()),
        Some("nativeHiRes")
    );

    // 4b. `16 kHz` brickwall fake lossless (128k MP3 -> 44.1k WAV) AND `19.8 kHz` brickwall (320k MP3 -> 44.1k FLAC)
    //     PLUS `96 kHz` fake upsample brickwalled at `20.2 kHz`!
    //     (Scaled so peak < 0.80 — avoiding hard-clipping distortion harmonics above the brickwall cutoff!)
    let mut brick_16k_frames = Vec::with_capacity(len);
    let mut brick_19k8_frames = Vec::with_capacity(len);
    for n in 0..len {
        let t = (n as f64) / 44_100.0;
        let mut s16k = 0.0_f64;
        let mut f = 220.0_f64;
        let mut idx = 1u32;
        while f <= 15_700.0 {
            s16k += (0.022 / (1.0 + f / 4_000.0)) * (tau * f * t + (idx as f64) * 0.61).sin();
            f += 180.0;
            idx += 1;
        }
        let v16 = (s16k.clamp(-0.98, 0.98) * 32_767.0).round() as i32;
        brick_16k_frames.push((v16, v16));

        let mut s19k8 = 0.0_f64;
        let mut f2 = 250.0_f64;
        let mut idx2 = 1u32;
        while f2 <= 19_700.0 {
            s19k8 += (0.022 / (1.0 + f2 / 4_000.0)) * (tau * f2 * t + (idx2 as f64) * 0.73).sin();
            f2 += 180.0;
            idx2 += 1;
        }
        let v19 = (s19k8.clamp(-0.98, 0.98) * 32_767.0).round() as i32;
        brick_19k8_frames.push((v19, v19));
    }

    let fake_16k_wav = tmp.path().join("02_fake_16khz_brickwall.wav");
    write_pcm_wav(&fake_16k_wav, 44_100, 16, &brick_16k_frames, None);
    let rep_16k = inspect_track_purity(&fake_16k_wav).unwrap();
    assert_eq!(
        rep_16k.spectrum.as_ref().map(|s| s.verdict.as_str()),
        Some("lossyTranscode"),
        "16 kHz brickwall WAV must be caught as lossyTranscode: {:?}",
        rep_16k.spectrum
    );

    let fake_19k8_flac = tmp.path().join("03_fake_19k8_mp3_320.flac");
    fs::write(
        &fake_19k8_flac,
        build_rfc9639_verbatim_flac(44_100, 16, 1024, &brick_19k8_frames, None),
    )
    .unwrap();
    let rep_19k8 = inspect_track_purity(&fake_19k8_flac).unwrap();
    assert_eq!(
        rep_19k8.spectrum.as_ref().map(|s| s.verdict.as_str()),
        Some("lossyTranscode"),
        "19.8 kHz brickwall FLAC must be caught as lossyTranscode: {:?}",
        rep_19k8.spectrum
    );

    let mut upsampled_96k_frames = Vec::with_capacity(len);
    for n in 0..len {
        let t = (n as f64) / 96_000.0;
        let mut s = 0.0_f64;
        let mut f = 250.0_f64;
        let mut idx = 1u32;
        while f <= 20_200.0 {
            s += (0.022 / (1.0 + f / 4_500.0)) * (tau * f * t + (idx as f64) * 0.57).sin();
            f += 220.0;
            idx += 1;
        }
        let v = (s.clamp(-0.98, 0.98) * 8_388_607.0).round() as i32 | 1;
        upsampled_96k_frames.push((v, v));
    }
    let fake_upsample_wav = tmp.path().join("04_fake_upsample_24_96.wav");
    write_pcm_wav(&fake_upsample_wav, 96_000, 24, &upsampled_96k_frames, None);
    let rep_upsample = inspect_track_purity(&fake_upsample_wav).unwrap();
    assert_eq!(
        rep_upsample.spectrum.as_ref().map(|s| s.verdict.as_str()),
        Some("suspectedUpsample"),
        "44.1k->96k brickwalled upsample must be caught as suspectedUpsample: {:?}",
        rep_upsample.spectrum
    );

    // 4c. `16-bit -> 24-bit` LSB Zero-Padded WAV & Verbatim FLAC (`wasted_bits_flag == 0`!)
    let mut padded_16_to_24 = Vec::with_capacity(len);
    for n in 0..len {
        let s16 = (0.72 * ((n as f64) * 0.11).sin() * 32_767.0).round() as i32;
        padded_16_to_24.push((s16 << 8, (-s16) << 8)); // lowest 8 bits strictly 0x00!
    }

    let padded_wav = tmp.path().join("05_padded_16_in_24.wav");
    write_pcm_wav(&padded_wav, 96_000, 24, &padded_16_to_24, None);
    let rep_pad_wav = inspect_track_purity(&padded_wav).unwrap();
    assert!(rep_pad_wav.integrity_ok);
    assert_eq!(rep_pad_wav.container_bit_depth, 24);
    assert_eq!(rep_pad_wav.effective_bit_depth, 16);
    assert_eq!(rep_pad_wav.purity_verdict, "paddedContainer");

    let padded_flac = tmp.path().join("06_padded_16_in_24_wasted0.flac");
    fs::write(
        &padded_flac,
        build_rfc9639_verbatim_flac(96_000, 24, 1024, &padded_16_to_24, None),
    )
    .unwrap();
    let rep_pad_flac = inspect_track_purity(&padded_flac).unwrap();
    assert!(rep_pad_flac.integrity_ok);
    assert_eq!(rep_pad_flac.container_bit_depth, 24);
    assert_eq!(rep_pad_flac.effective_bit_depth, 16);
    assert_eq!(rep_pad_flac.purity_verdict, "paddedContainer");

    // 4d. Natural smooth solo cello (44.1k) & solo piano (96k) acoustic harmonic decay
    //     (with 20% intro & 20% outro silence) -> MUST NEVER be false-flagged as `lossyTranscode`!
    let active = (len / 5)..(len * 4 / 5);
    let mut cello_44k = vec![(0i32, 0i32); len];
    for (n, slot) in cello_44k.iter_mut().enumerate() {
        if !active.contains(&n) {
            continue;
        }
        let t = (n as f64) / 44_100.0;
        let mut s = 0.0_f64;
        let mut h = 1u32;
        while (220 * h) < 21_500 {
            let freq = (220 * h) as f64;
            let amp = 0.42 / (h as f64).powf(2.15);
            s += amp * (tau * freq * t + (h as f64) * 0.37).sin();
            h += 1;
        }
        lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
        let dither = (((lcg >> 33) as f64) / (u32::MAX as f64) - 0.5) * 3e-5;
        let v = ((s + dither).clamp(-0.98, 0.98) * 32_767.0).round() as i32;
        *slot = (v, v);
    }
    let cello_wav = tmp.path().join("07_solo_cello_natural_44k.wav");
    write_pcm_wav(&cello_wav, 44_100, 16, &cello_44k, None);
    let rep_cello = inspect_track_purity(&cello_wav).unwrap();
    let cello_spec_verdict = rep_cello
        .spectrum
        .as_ref()
        .map(|s| s.verdict.as_str())
        .unwrap_or("");
    assert_ne!(
        cello_spec_verdict, "lossyTranscode",
        "natural solo cello harmonic decay must NEVER be false-flagged as lossyTranscode: {:?}",
        rep_cello.spectrum
    );
    assert_eq!(cello_spec_verdict, "redBook44k");

    let mut piano_96k = vec![(0i32, 0i32); len];
    for (n, slot) in piano_96k.iter_mut().enumerate() {
        if !active.contains(&n) {
            continue;
        }
        let t = (n as f64) / 96_000.0;
        let mut s = 0.0_f64;
        let mut h = 1u32;
        while (262 * h) < 42_000 {
            let freq = (262 * h) as f64;
            let amp = 0.45 / (h as f64).powf(2.25);
            s += amp * (tau * freq * t + (h as f64) * 0.51).sin();
            h += 1;
        }
        lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
        let floor = (((lcg >> 33) as f64) / (u32::MAX as f64) - 0.5) * 3.5e-5;
        let v = ((s + floor).clamp(-0.98, 0.98) * 8_388_607.0).round() as i32 | 1;
        *slot = (v, v);
    }
    let piano_flac = tmp.path().join("08_solo_piano_natural_24_96.flac");
    fs::write(
        &piano_flac,
        build_rfc9639_verbatim_flac(96_000, 24, 1024, &piano_96k, None),
    )
    .unwrap();
    let rep_piano = inspect_track_purity(&piano_flac).unwrap();
    assert_eq!(rep_piano.purity_verdict, "trueMaster");
    assert_eq!(
        rep_piano.spectrum.as_ref().map(|s| s.verdict.as_str()),
        Some("nativeHiRes"),
        "natural solo piano decay at 96kHz must NEVER be false-flagged: {:?}",
        rep_piano.spectrum
    );

    // 4e. Native 1-bit DSD64 `.dsf` -> `"dsd1Bit"`
    let dsd64_path = tmp.path().join("09_native_dsd64.dsf");
    write_dsf_with_zero_tail_padding(&dsd64_path, 2_822_400, 2048, 0x69);
    let rep_dsd = inspect_track_purity(&dsd64_path).unwrap();
    assert!(rep_dsd.integrity_ok);
    assert_eq!(rep_dsd.container_bit_depth, 1);
    assert_eq!(rep_dsd.effective_bit_depth, 1);
    assert_eq!(rep_dsd.purity_verdict, "dsd1Bit");
}

// =============================================================================
// Matrix 5: Bundled 7z.exe Encryption, Multi-Volume, GBK .zip, Zip-Slip & Corrupt Audio
// =============================================================================

#[test]
fn matrix_5_archive_encryption_multivolume_gbk_zip_zipslip_and_corrupt_audio() {
    let seven_z = find_7z_executable(None).expect("bundled src-tauri/resources/7z.exe must exist");
    assert!(seven_z.is_file());
    let tmp = TempDir::new().unwrap();

    // Synthesize a valid Hi-Res FLAC payload to pack inside archives
    let sample_frames: Vec<(i32, i32)> = (0..384)
        .map(|i| (((i * 97) % 50_000) << 8 | 3, -(((i * 97) % 50_000) << 8) | 1))
        .collect();
    let valid_flac_payload = build_rfc9639_verbatim_flac(96_000, 24, 192, &sample_frames, None);

    // 5a. Password-encrypted `.7z` (`-mhe=on`) with nested wrapper folders:
    //     1) Wrong password MUST return `AppError::WrongPassword` and preserve `.7z` (0 data loss!)
    //     2) Correct password extracts, flattens nested folders, and cleans source archive safely.
    let pack_src = tmp.path().join("pack_nested_src");
    let nested_leaf = pack_src.join("OuterWrapper").join("InnerAlbumFolder");
    fs::create_dir_all(&nested_leaf).unwrap();
    fs::write(nested_leaf.join("01 - Sanctuary.flac"), &valid_flac_payload).unwrap();
    fs::write(nested_leaf.join("cover.jpg"), b"\xFF\xD8\xFF\xE0jpeg_cover").unwrap();

    let enc_dl_dir = tmp.path().join("dl_encrypted_7z");
    fs::create_dir_all(&enc_dl_dir).unwrap();
    let enc_7z_path = enc_dl_dir.join("EncryptedMaster.7z");

    let pack_status = Command::new(&seven_z)
        .current_dir(&pack_src)
        .args([
            "a",
            "-t7z",
            "-pHiResSecret2026!",
            "-mhe=on",
            enc_7z_path.to_str().unwrap(),
            "OuterWrapper",
        ])
        .output()
        .expect("invoke 7z.exe pack");
    assert!(pack_status.status.success(), "7z encrypted pack failed");
    assert!(enc_7z_path.is_file());

    let library_out = tmp.path().join("LibraryOut");
    fs::create_dir_all(&library_out).unwrap();

    // Attempt 1: Wrong password with `auto_delete_archives: true` -> MUST preserve `EncryptedMaster.7z`!
    let wrong_pwd_err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: enc_dl_dir.clone(),
            target_root_dir: library_out.clone(),
            folder_template: "{artist} - {album}".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Bitches Brew".to_string(),
            format_badge: "FLAC 24-96".to_string(),
            password: Some("WrongPassword999".to_string()),
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect_err("wrong password must fail extraction");
    assert!(
        matches!(wrong_pwd_err, AppError::WrongArchivePassword(_)),
        "expected WrongArchivePassword, got: {wrong_pwd_err:?}"
    );
    assert!(
        enc_7z_path.is_file(),
        "Redline #2: wrong password MUST preserve source archive without data loss!"
    );

    // Attempt 2: Correct password -> extracts, flattens `OuterWrapper/InnerAlbumFolder`, and deletes `.7z`
    let ok_extract = extract_and_organize(
        &ExtractionOptions {
            archive_dir: enc_dl_dir.clone(),
            target_root_dir: library_out.clone(),
            folder_template: "{artist} - {album}".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Bitches Brew".to_string(),
            format_badge: "FLAC 24-96".to_string(),
            password: Some("HiResSecret2026!".to_string()),
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect("correct password extraction must succeed");
    assert_eq!(ok_extract.audio_file_count, 1);
    assert!(ok_extract.output_dir.join("01 - Sanctuary.flac").is_file());
    assert!(ok_extract.output_dir.join("cover.jpg").is_file());
    assert!(
        !ok_extract.output_dir.join("OuterWrapper").exists(),
        "nested redundant wrapper directories must be flattened cleanly"
    );
    assert!(!enc_7z_path.exists(), "verified extraction with auto_delete_archives should clean archive");

    // 5b. GBK (CP936) Chinese filename `.zip` (non-UTF-8 legacy ZIP entry bytes)
    let gbk_dl_dir = tmp.path().join("dl_gbk_zip");
    fs::create_dir_all(&gbk_dl_dir).unwrap();
    let gbk_zip_path = gbk_dl_dir.join("ChineseLegacy.zip");
    let (gbk_entry_bytes, _, _) = GBK.encode("陈奕迅 - 认了吧/01 - 淘汰.flac");
    write_raw_zip_with_bytes_name(&gbk_zip_path, &gbk_entry_bytes, &valid_flac_payload);

    let gbk_res = extract_and_organize(
        &ExtractionOptions {
            archive_dir: gbk_dl_dir,
            target_root_dir: library_out.clone(),
            folder_template: "{artist} - {album}".to_string(),
            artist: "陈奕迅".to_string(),
            album: "认了吧".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: false,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect("GBK CP936 .zip extraction must succeed");
    assert_eq!(gbk_res.audio_file_count, 1);
    assert!(
        gbk_res.output_dir.join("01 - 淘汰.flac").is_file(),
        "GBK Chinese filename inside .zip must extract as clean UTF-8 filename without mojibake"
    );

    // 5c. Missing multi-volume `.7z.002` and `.part2.rar` pre-check rejection preserving all archives!
    let gap_7z_dir = tmp.path().join("gap_7z");
    fs::create_dir_all(&gap_7z_dir).unwrap();
    let v001 = gap_7z_dir.join("Album.7z.001");
    let v003 = gap_7z_dir.join("Album.7z.003");
    fs::write(&v001, b"\x37\x7A\xBC\xAF\x27\x1Cpart1").unwrap();
    fs::write(&v003, b"part3").unwrap();

    let gap_7z_err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: gap_7z_dir,
            target_root_dir: library_out.clone(),
            folder_template: "{artist} - {album}".to_string(),
            artist: "Test".to_string(),
            album: "Missing7z002".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect_err("missing .7z.002 must abort pre-flight");
    assert!(matches!(gap_7z_err, AppError::InvalidInput(_)));
    assert!(v001.is_file() && v003.is_file(), "source .7z volumes must be preserved on missing .7z.002");

    let gap_rar_dir = tmp.path().join("gap_rar");
    fs::create_dir_all(&gap_rar_dir).unwrap();
    let r1 = gap_rar_dir.join("Concert.part1.rar");
    let r3 = gap_rar_dir.join("Concert.part3.rar");
    fs::write(&r1, b"Rar!\x1A\x07\x01\x00vol1").unwrap();
    fs::write(&r3, b"Rar!\x1A\x07\x01\x00vol3").unwrap();

    let gap_rar_err = extract_and_organize(
        &ExtractionOptions {
            archive_dir: gap_rar_dir,
            target_root_dir: library_out.clone(),
            folder_template: "{artist} - {album}".to_string(),
            artist: "Test".to_string(),
            album: "MissingPart2Rar".to_string(),
            format_badge: "FLAC".to_string(),
            password: None,
            auto_delete_archives: true,
            resource_dir: None,
            selected_track_names: None,
            merge_existing_output: false,
        },
        |_, _| {},
    )
    .expect_err("missing .part2.rar must abort pre-flight");
    assert!(matches!(gap_rar_err, AppError::InvalidInput(_)));
    assert!(r1.is_file() && r3.is_file(), "source .rar volumes must be preserved on missing .part2.rar");

    // 5d. `Zip-Slip` (`../`, `C:\`, `:ads` NTFS Alternate Data Stream) rejection
    for malicious_entry in [
        "../../evil_escape.flac",
        r"C:\Windows\Temp\evil_drive.flac",
        "01 - Track.flac:Zone.Identifier",
        "01 - Track.flac:$DATA",
    ] {
        assert!(
            validate_archive_entry_path(malicious_entry).is_err(),
            "validate_archive_entry_path must reject {malicious_entry}"
        );

        let slip_dir = tmp.path().join(format!(
            "slip_{}",
            malicious_entry.replace(['/', '\\', ':', '.'], "_")
        ));
        fs::create_dir_all(&slip_dir).unwrap();
        let slip_zip = slip_dir.join("malicious.zip");
        write_raw_zip_with_bytes_name(&slip_zip, malicious_entry.as_bytes(), &valid_flac_payload);

        let inspect_err = inspect_and_validate_archive(&seven_z, &slip_zip, None)
            .expect_err("real 7z pre-inspection must reject Zip-Slip archive");
        assert!(
            matches!(inspect_err, AppError::SecurityViolation(_)),
            "expected SecurityViolation for {malicious_entry}, got: {inspect_err:?}"
        );
    }

    // 5e. Truncated / corrupt `.flac` and `.wav` graceful handling without panic!
    let corrupt_dir = tmp.path().join("Corrupt_Audio_Sandbox");
    fs::create_dir_all(&corrupt_dir).unwrap();

    let corrupt_samples: &[(&str, &[u8])] = &[
        ("01_empty.flac", b""),
        ("02_truncated_magic.flac", b"fLaC\x80"),
        ("03_corrupt_frames.flac", b"fLaC\x80\x00\x00\x22\x00\x10\x00\x10\x00\x00\x00\x00\x00\x00\x0B\xB8\x02\x70\x00\x00\x10\x00\xFF\xFF\xFF\xFF"),
        ("04_empty.wav", b""),
        ("05_truncated_riff.wav", b"RIFF\x24\x00\x00\x00WA"),
        ("06_zero_channels_fmt.wav", b"RIFF\x24\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x18\x00data\x00\x00\x00\x00"),
    ];

    for &(name, bytes) in corrupt_samples {
        let p = corrupt_dir.join(name);
        let mut f = File::create(&p).unwrap();
        f.write_all(bytes).unwrap();
        drop(f);

        // Must NEVER panic in `probe_audio_file` or `inspect_track_purity`
        let _probed = probe_audio_file(&p, true);
        let purity = inspect_track_purity(&p).unwrap();
        assert!(
            !purity.integrity_ok || purity.purity_verdict == "corrupted",
            "corrupt sample {name} must report !integrity_ok or corrupted: {purity:?}"
        );
    }

    // Add one valid track alongside the 6 corrupt files and verify `LibraryService::scan_album_folder`
    // completes cleanly without panicking!
    fs::write(corrupt_dir.join("07_valid_survivor.flac"), &valid_flac_payload).unwrap();
    let db = Database::new_in_memory().unwrap();
    let lib = LibraryService::with_covers_dir(db, tmp.path().join("corrupt_covers_cache"));
    let scanned = lib
        .scan_album_folder(&corrupt_dir)
        .expect("scanning folder with corrupt .flac/.wav must never panic or abort");
    assert_eq!(scanned.len(), 1);
    assert!(scanned[0].track_count >= 1);
}
