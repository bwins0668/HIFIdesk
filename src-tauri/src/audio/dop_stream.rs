//! Pure bit-exact DoP v1.1 (DSD over PCM) virtual WAV streamer and loopback HTTP range server.
//!
//! Design guarantees (Redline #0 — Zero EQ / Zero Coloration):
//! - Zero PCM conversion, zero DSP, zero volume scaling, zero dithering.
//! - Packs raw 1-bit DSD bytes directly into 24-bit little-endian PCM frames with
//!   strictly alternating `0x05` / `0xFA` MSB markers per DoP Open Standard v1.1:
//!   `[b_lsb_next, b_msb_first, marker]`.
//! - Marker parity is derived deterministically from absolute frame index
//!   (`if (frame_idx & 1) == 0 { 0x05 } else { 0xFA }`), so arbitrary byte-range seeks
//!   anywhere in a track never lose DoP lock.
//! - Streams on the fly directly from the source `.dsf` / `.dff` file with zero
//!   temporary files on disk.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// DoP v1.1 alternating MSB marker for even PCM frame indices (`frame_idx & 1 == 0`).
pub const DOP_MARKER_EVEN: u8 = 0x05;

/// DoP v1.1 alternating MSB marker for odd PCM frame indices (`frame_idx & 1 == 1`).
pub const DOP_MARKER_ODD: u8 = 0xFA;

/// Bits per PCM sample inside the DoP v1.1 container (16 DSD bits + 8 marker bits).
pub const DOP_BITS_PER_SAMPLE: u16 = 24;

/// Bytes per 24-bit little-endian DoP sample.
pub const DOP_BYTES_PER_SAMPLE: u16 = 3;

/// Size in bytes of a standard RIFF `WAVE` PCM header (`<= 4 GiB`).
pub const STANDARD_WAV_HEADER_BYTES: usize = 44;

/// Size in bytes of an EBU Tech 3306 RF64 `WAVE` header (`> 4 GiB`).
pub const RF64_WAV_HEADER_BYTES: usize = 80;

/// Zero-DC 50%-duty-cycle DSD silence byte in MSB-first bit order (`0110_1001`).
pub const DSD_SILENCE_MSB: u8 = 0x69;

/// Zero-DC 50%-duty-cycle DSD silence byte in LSB-first bit order (`1001_0110` = `0x69.reverse_bits()`).
pub const DSD_SILENCE_LSB: u8 = 0x96;

const MAX_CHANNELS: u16 = 32;
const MAX_DSF_BLOCK_SIZE: u32 = 16 * 1024 * 1024;
const MAX_DSF_SUPERBLOCK_BYTES: u64 = 64 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_HEADER_READ_DEADLINE: Duration = Duration::from_secs(5);
const MAX_REGISTERED_STREAMS: usize = 32;
const DEFAULT_BATCH_FRAMES: u64 = 4096;
const TCP_WRITE_POLL_TIMEOUT: Duration = Duration::from_millis(250);

#[inline]
fn le_u32(slice: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
    ])
}

#[inline]
fn le_u64(slice: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
        slice[offset + 4],
        slice[offset + 5],
        slice[offset + 6],
        slice[offset + 7],
    ])
}

#[inline]
fn be_u64(slice: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
        slice[offset + 4],
        slice[offset + 5],
        slice[offset + 6],
        slice[offset + 7],
    ])
}

#[inline]
fn fourcc(slice: &[u8], offset: usize) -> [u8; 4] {
    [
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
    ]
}

/// Mask any trailing unused bits/bytes beyond `valid_samples_per_channel` (in MSB-first domain)
/// with `DSD_SILENCE_MSB` (`0x69`) so `0x00` DSF block padding never emits a DC spike.
#[inline]
fn sanitize_dsd_msb_byte(msb_byte: u8, byte_idx: u64, valid_samples_per_channel: u64) -> u8 {
    let bit_start = byte_idx.saturating_mul(8);
    if bit_start >= valid_samples_per_channel {
        return DSD_SILENCE_MSB;
    }
    let rem = valid_samples_per_channel - bit_start;
    if rem >= 8 {
        return msb_byte;
    }
    let keep_mask = 0xFFu8 << (8 - (rem as u32));
    (msb_byte & keep_mask) | (DSD_SILENCE_MSB & !keep_mask)
}

/// Safety interlock deciding whether to engage raw DoP v1.1 streaming.
///
/// Returns `true` ONLY when:
/// - `dsd_output_mode` is `"native"` or `"dop"` (ASCII case-insensitive), AND
/// - `wasapi_exclusive` is `true`, AND
/// - `bit_perfect_mode` is `true`, AND
/// - either `is_usb_dac` is `true`, or `active_device_id` names an explicit non-`"auto"` device.
///
/// This protects shared OS mixers and generic speakers from reproducing raw DoP marker
/// carriers as full-scale white-noise hiss.
pub fn should_engage_dop(
    dsd_output_mode: &str,
    wasapi_exclusive: bool,
    bit_perfect_mode: bool,
    active_device_id: &str,
    is_usb_dac: bool,
) -> bool {
    let mode = dsd_output_mode.trim();
    let wants_dop = mode.eq_ignore_ascii_case("native") || mode.eq_ignore_ascii_case("dop");
    if !wants_dop || !wasapi_exclusive || !bit_perfect_mode {
        return false;
    }

    let device = active_device_id.trim();
    let has_explicit_device = !device.is_empty() && !device.eq_ignore_ascii_case("auto");
    is_usb_dac || has_explicit_device
}

/// Map a 1-bit DSD sample rate (Hz) to its DoP v1.1 24-bit PCM carrier rate (`dsd_rate / 16`).
///
/// Supports DSD64 (`2_822_400 -> 176_400`), DSD128 (`5_644_800 -> 352_800`), and
/// DSD256 (`11_289_600 -> 705_600`), along with their 48 kHz-family equivalents
/// (`3_072_000 -> 192_000`, `6_144_000 -> 384_000`, `12_288_000 -> 768_000`).
/// Unsupported rates (including PCM rates or DSD512 exceeding DoP carrier bounds) are rejected.
pub fn dop_pcm_sample_rate(dsd_sample_rate: u32) -> AppResult<u32> {
    match dsd_sample_rate {
        2_822_400 => Ok(176_400),
        5_644_800 => Ok(352_800),
        11_289_600 => Ok(705_600),
        3_072_000 => Ok(192_000),
        6_144_000 => Ok(384_000),
        12_288_000 => Ok(768_000),
        other => Err(AppError::InvalidInput(format!(
            "Unsupported DSD sample rate for DoP v1.1: {} Hz (supported: DSD64/DSD128/DSD256)",
            other
        ))),
    }
}

/// Deterministic DoP v1.1 MSB marker byte for the given absolute PCM frame index.
#[inline]
pub const fn dop_marker_for_frame(frame_idx: u64) -> u8 {
    if (frame_idx & 1) == 0 {
        DOP_MARKER_EVEN
    } else {
        DOP_MARKER_ODD
    }
}

/// Underlying uncompressed DSD file container format supported for DoP packing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DsdContainerFormat {
    /// Sony DSF (`.dsf`) block-interleaved container.
    Dsf,
    /// Philips DSDIFF (`.dff`) byte-interleaved uncompressed container.
    Dff,
}

/// Parsed structural metadata for a DSF or uncompressed DFF source file.
#[derive(Debug, Clone, PartialEq)]
pub struct DopSourceInfo {
    pub path: PathBuf,
    pub container: DsdContainerFormat,
    pub channels: u16,
    pub dsd_sample_rate: u32,
    pub dop_pcm_sample_rate: u32,
    pub bits_per_sample: u16,
    pub lsb_first: bool,
    pub block_size_per_channel: u32,
    pub data_offset: u64,
    pub data_bytes: u64,
    pub valid_samples_per_channel: u64,
    pub total_dop_frames: u64,
    pub block_align: u16,
    pub pcm_data_bytes: u64,
    pub duration_secs: f64,
}

impl DopSourceInfo {
    /// Parse a `.dsf` or uncompressed `.dff` file from disk.
    pub fn from_path(path: &Path) -> AppResult<Self> {
        parse_dsd_source(path)
    }
}

/// Virtual DoP v1.1 WAV stream handle capable of deterministic random-access byte-range synthesis.
#[derive(Debug, Clone)]
pub struct DopStreamHandle {
    source: DopSourceInfo,
    wav_header: Vec<u8>,
    total_virtual_bytes: u64,
}

impl DopStreamHandle {
    /// Open and validate a `.dsf` or uncompressed `.dff` source for DoP v1.1 streaming.
    pub fn open(path: &Path) -> AppResult<Self> {
        let source = parse_dsd_source(path)?;
        Self::from_source(source)
    }

    /// Construct a `DopStreamHandle` from pre-parsed `DopSourceInfo`.
    pub fn from_source(source: DopSourceInfo) -> AppResult<Self> {
        let wav_header = build_dop_wav_header(
            source.channels,
            source.dop_pcm_sample_rate,
            source.total_dop_frames,
        )?;
        let total_virtual_bytes = (wav_header.len() as u64)
            .checked_add(source.pcm_data_bytes)
            .ok_or_else(|| {
                AppError::InvalidInput("Virtual DoP WAV stream size overflows u64".into())
            })?;

        Ok(Self {
            source,
            wav_header,
            total_virtual_bytes,
        })
    }

    /// Underlying DSD source metadata.
    pub fn source(&self) -> &DopSourceInfo {
        &self.source
    }

    /// Pre-built 44-byte RIFF `WAVE` (or 80-byte RF64) PCM header.
    pub fn wav_header(&self) -> &[u8] {
        &self.wav_header
    }

    /// Total length in bytes of the virtual DoP WAV stream (`header + packed PCM data`).
    pub fn total_virtual_bytes(&self) -> u64 {
        self.total_virtual_bytes
    }

    /// Compute and return an arbitrary inclusive virtual byte range `[start..=end_inclusive]`.
    pub fn read_range(&self, start: u64, end_inclusive: u64) -> AppResult<Vec<u8>> {
        if self.total_virtual_bytes == 0
            || start > end_inclusive
            || end_inclusive >= self.total_virtual_bytes
        {
            return Err(AppError::InvalidInput(format!(
                "Invalid virtual WAV byte range {}..={} for stream of {} bytes",
                start, end_inclusive, self.total_virtual_bytes
            )));
        }

        let len_u64 = (end_inclusive - start) + 1;
        let len = usize::try_from(len_u64).map_err(|_| {
            AppError::InvalidInput(format!("Requested range length {} exceeds memory", len_u64))
        })?;
        let mut out = Vec::with_capacity(len);
        self.stream_range(start, end_inclusive, &mut out)?;
        Ok(out)
    }

    /// Stream an arbitrary inclusive virtual byte range `[start..=end_inclusive]` into `writer`
    /// on the fly from the source file without creating temporary files on disk.
    pub fn stream_range<W: Write>(
        &self,
        start: u64,
        end_inclusive: u64,
        writer: &mut W,
    ) -> AppResult<u64> {
        if self.total_virtual_bytes == 0
            || start > end_inclusive
            || end_inclusive >= self.total_virtual_bytes
        {
            return Err(AppError::InvalidInput(format!(
                "Invalid virtual WAV byte range {}..={} for stream of {} bytes",
                start, end_inclusive, self.total_virtual_bytes
            )));
        }

        let mut written: u64 = 0;
        let mut cursor = start;
        let header_len = self.wav_header.len() as u64;

        if cursor < header_len {
            let hdr_start = cursor as usize;
            let hdr_end_excl = end_inclusive.saturating_add(1).min(header_len) as usize;
            let slice = &self.wav_header[hdr_start..hdr_end_excl];
            writer.write_all(slice)?;
            let n = slice.len() as u64;
            written += n;
            cursor += n;
        }

        if cursor > end_inclusive {
            return Ok(written);
        }

        let data_start = cursor - header_len;
        let data_end_excl = (end_inclusive - header_len) + 1;
        let frame_bytes = self.source.block_align as u64;
        let first_frame = data_start / frame_bytes;
        let last_frame_excl = (data_end_excl - 1) / frame_bytes + 1;

        let mut file = File::open(&self.source.path)?;
        let mut raw_buf: Vec<u8> = Vec::new();
        let mut pcm_buf: Vec<u8> = Vec::new();

        let max_batch_frames = self.choose_batch_frames();
        let mut batch_start = first_frame;

        while batch_start < last_frame_excl {
            let remaining_frames = last_frame_excl - batch_start;
            let batch_frames = remaining_frames.min(max_batch_frames) as usize;
            let batch_end = batch_start + batch_frames as u64;

            self.pack_frames_into(
                &mut file,
                batch_start,
                batch_frames,
                &mut raw_buf,
                &mut pcm_buf,
            )?;

            let batch_data_start = batch_start * frame_bytes;
            let batch_data_end_excl = batch_end * frame_bytes;
            let slice_start = data_start.saturating_sub(batch_data_start) as usize;
            let slice_end = (data_end_excl.min(batch_data_end_excl) - batch_data_start) as usize;

            let out_slice = &pcm_buf[slice_start..slice_end];
            writer.write_all(out_slice)?;
            written += out_slice.len() as u64;

            batch_start = batch_end;
        }

        Ok(written)
    }

    fn choose_batch_frames(&self) -> u64 {
        let channels = (self.source.channels as u64).max(1);
        match self.source.container {
            DsdContainerFormat::Dff => (65_536 / (channels * 2)).clamp(64, DEFAULT_BATCH_FRAMES),
            DsdContainerFormat::Dsf => {
                let block_size = (self.source.block_size_per_channel as u64).max(1);
                let superblock_bytes = channels.saturating_mul(block_size).max(1);
                if superblock_bytes <= 65_536 {
                    let target_sbs = (65_536 / superblock_bytes).max(1);
                    target_sbs
                        .saturating_mul(block_size)
                        .saturating_div(2)
                        .clamp(1, DEFAULT_BATCH_FRAMES)
                } else {
                    (block_size / 2).clamp(1, DEFAULT_BATCH_FRAMES)
                }
            }
        }
    }

    fn pack_frames_into(
        &self,
        file: &mut File,
        start_frame: u64,
        frame_count: usize,
        raw_buf: &mut Vec<u8>,
        pcm_out: &mut Vec<u8>,
    ) -> AppResult<()> {
        let channels = self.source.channels as usize;
        pcm_out.clear();
        pcm_out.reserve(frame_count * channels * (DOP_BYTES_PER_SAMPLE as usize));

        let valid_samples = self.source.valid_samples_per_channel;

        match self.source.container {
            DsdContainerFormat::Dsf => {
                let block_size = self.source.block_size_per_channel as u64;
                let block_size_usize = self.source.block_size_per_channel as usize;
                let superblock_bytes = (channels as u64) * block_size;
                let superblock_bytes_usize = channels * block_size_usize;

                let first_dsd_byte = start_frame * 2;
                let last_dsd_byte = (start_frame + frame_count as u64) * 2 - 1;
                let first_sb = first_dsd_byte / block_size;
                let last_sb = last_dsd_byte / block_size;
                let sb_count = (last_sb - first_sb + 1) as usize;

                let lsb_first = self.source.lsb_first;
                let raw_pad = if lsb_first {
                    DSD_SILENCE_LSB
                } else {
                    DSD_SILENCE_MSB
                };

                let read_offset = self.source.data_offset + first_sb * superblock_bytes;
                let data_end = self.source.data_offset.saturating_add(self.source.data_bytes);
                let read_len = sb_count * superblock_bytes_usize;
                raw_buf.resize(read_len, raw_pad);
                read_bounded_with_pad(file, read_offset, data_end, raw_buf, raw_pad)?;

                for i in 0..frame_count {
                    let frame_idx = start_frame + i as u64;
                    let marker = dop_marker_for_frame(frame_idx);
                    let byte0 = frame_idx * 2;
                    let byte1 = byte0 + 1;

                    let sb0 = (byte0 / block_size - first_sb) as usize;
                    let off0 = (byte0 % block_size) as usize;
                    let sb1 = (byte1 / block_size - first_sb) as usize;
                    let off1 = (byte1 % block_size) as usize;

                    let sb0_base = sb0 * superblock_bytes_usize;
                    let sb1_base = sb1 * superblock_bytes_usize;

                    for ch in 0..channels {
                        let ch_offset = ch * block_size_usize;
                        let mut b_msb_first = raw_buf[sb0_base + ch_offset + off0];
                        let mut b_lsb_next = raw_buf[sb1_base + ch_offset + off1];
                        if lsb_first {
                            b_msb_first = b_msb_first.reverse_bits();
                            b_lsb_next = b_lsb_next.reverse_bits();
                        }
                        b_msb_first = sanitize_dsd_msb_byte(b_msb_first, byte0, valid_samples);
                        b_lsb_next = sanitize_dsd_msb_byte(b_lsb_next, byte1, valid_samples);
                        pcm_out.push(b_lsb_next);
                        pcm_out.push(b_msb_first);
                        pcm_out.push(marker);
                    }
                }
            }
            DsdContainerFormat::Dff => {
                let dsd_bytes_per_frame = channels * 2;
                let read_offset =
                    self.source.data_offset + start_frame * (dsd_bytes_per_frame as u64);
                let aligned_valid_bytes =
                    (valid_samples / 8).saturating_mul(channels as u64);
                let data_end = self
                    .source
                    .data_offset
                    .saturating_add(aligned_valid_bytes.min(self.source.data_bytes));
                let read_len = frame_count * dsd_bytes_per_frame;

                raw_buf.resize(read_len, DSD_SILENCE_MSB);
                read_bounded_with_pad(file, read_offset, data_end, raw_buf, DSD_SILENCE_MSB)?;

                for i in 0..frame_count {
                    let frame_idx = start_frame + i as u64;
                    let marker = dop_marker_for_frame(frame_idx);
                    let base = i * dsd_bytes_per_frame;
                    let byte0 = frame_idx * 2;
                    let byte1 = byte0 + 1;

                    for ch in 0..channels {
                        let b_msb_first =
                            sanitize_dsd_msb_byte(raw_buf[base + ch], byte0, valid_samples);
                        let b_lsb_next = sanitize_dsd_msb_byte(
                            raw_buf[base + channels + ch],
                            byte1,
                            valid_samples,
                        );
                        pcm_out.push(b_lsb_next);
                        pcm_out.push(b_msb_first);
                        pcm_out.push(marker);
                    }
                }
            }
        }

        Ok(())
    }
}

/// Build an exact 44-byte RIFF `WAVE` PCM header (`format_tag = 1`, `bits_per_sample = 24`,
/// `block_align = channels * 3`), automatically upgrading to an 80-byte EBU Tech 3306 RF64
/// header (`ds64` chunk) if the virtual WAV stream exceeds the 4 GiB RIFF limit.
pub fn build_dop_wav_header(
    channels: u16,
    dop_pcm_sample_rate: u32,
    total_dop_frames: u64,
) -> AppResult<Vec<u8>> {
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(AppError::InvalidInput(format!(
            "Invalid channel count for DoP WAV header: {}",
            channels
        )));
    }
    if dop_pcm_sample_rate == 0 {
        return Err(AppError::InvalidInput(
            "DoP PCM sample rate must be non-zero".into(),
        ));
    }
    if total_dop_frames == 0 {
        return Err(AppError::InvalidInput(
            "DoP stream must contain at least one PCM frame".into(),
        ));
    }

    let block_align = channels.checked_mul(DOP_BYTES_PER_SAMPLE).ok_or_else(|| {
        AppError::InvalidInput("DoP WAV block_align overflow".into())
    })?;
    let data_bytes = total_dop_frames
        .checked_mul(block_align as u64)
        .ok_or_else(|| AppError::InvalidInput("DoP WAV data size overflow".into()))?;
    let byte_rate_u64 = (dop_pcm_sample_rate as u64)
        .checked_mul(block_align as u64)
        .ok_or_else(|| AppError::InvalidInput("DoP WAV byte_rate overflow".into()))?;
    let byte_rate = u32::try_from(byte_rate_u64).unwrap_or(u32::MAX);

    if let Some(riff_size_u64) = data_bytes.checked_add(36) {
        if riff_size_u64 <= u32::MAX as u64 {
            let mut hdr = Vec::with_capacity(STANDARD_WAV_HEADER_BYTES);
            hdr.extend_from_slice(b"RIFF");
            hdr.extend_from_slice(&(riff_size_u64 as u32).to_le_bytes());
            hdr.extend_from_slice(b"WAVE");
            hdr.extend_from_slice(b"fmt ");
            hdr.extend_from_slice(&16u32.to_le_bytes());
            hdr.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
            hdr.extend_from_slice(&channels.to_le_bytes());
            hdr.extend_from_slice(&dop_pcm_sample_rate.to_le_bytes());
            hdr.extend_from_slice(&byte_rate.to_le_bytes());
            hdr.extend_from_slice(&block_align.to_le_bytes());
            hdr.extend_from_slice(&DOP_BITS_PER_SAMPLE.to_le_bytes());
            hdr.extend_from_slice(b"data");
            hdr.extend_from_slice(&(data_bytes as u32).to_le_bytes());
            return Ok(hdr);
        }
    }

    // EBU Tech 3306 RF64 container for streams > 4 GiB.
    let riff_size_64 = data_bytes
        .checked_add(72)
        .ok_or_else(|| AppError::InvalidInput("DoP RF64 total size overflows u64".into()))?;

    let mut hdr = Vec::with_capacity(RF64_WAV_HEADER_BYTES);
    hdr.extend_from_slice(b"RF64");
    hdr.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    hdr.extend_from_slice(b"WAVE");
    hdr.extend_from_slice(b"ds64");
    hdr.extend_from_slice(&28u32.to_le_bytes());
    hdr.extend_from_slice(&riff_size_64.to_le_bytes());
    hdr.extend_from_slice(&data_bytes.to_le_bytes());
    hdr.extend_from_slice(&total_dop_frames.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes()); // tableLength = 0
    hdr.extend_from_slice(b"fmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    hdr.extend_from_slice(&channels.to_le_bytes());
    hdr.extend_from_slice(&dop_pcm_sample_rate.to_le_bytes());
    hdr.extend_from_slice(&byte_rate.to_le_bytes());
    hdr.extend_from_slice(&block_align.to_le_bytes());
    hdr.extend_from_slice(&DOP_BITS_PER_SAMPLE.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    Ok(hdr)
}

/// Parse either a Sony `.dsf` or uncompressed Philips `.dff` file into `DopSourceInfo`.
pub fn parse_dsd_source(path: &Path) -> AppResult<DopSourceInfo> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 16 {
        return Err(AppError::InvalidInput(format!(
            "DSD file '{}' is too small ({} bytes)",
            path.display(),
            file_len
        )));
    }

    let mut magic = [0u8; 4];
    read_exact_at(&mut file, 0, &mut magic)?;

    match &magic {
        b"DSD " => parse_dsf_source(path, &mut file, file_len),
        b"FRM8" => parse_dff_source(path, &mut file, file_len),
        _ => Err(AppError::InvalidInput(format!(
            "Unsupported DSD container in '{}': expected Sony DSF ('DSD ') or Philips DFF ('FRM8')",
            path.display()
        ))),
    }
}

fn parse_dsf_source(path: &Path, file: &mut File, file_len: u64) -> AppResult<DopSourceInfo> {
    if file_len < 92 {
        return Err(AppError::InvalidInput(format!(
            "Truncated DSF header in '{}' ({} bytes)",
            path.display(),
            file_len
        )));
    }

    let mut dsd_chunk = [0u8; 28];
    read_exact_at(file, 0, &mut dsd_chunk)?;
    if &dsd_chunk[0..4] != b"DSD " {
        return Err(AppError::InvalidInput("Invalid DSF 'DSD ' magic".into()));
    }
    let dsd_chunk_size = le_u64(&dsd_chunk, 4);
    if dsd_chunk_size < 28 || dsd_chunk_size >= file_len {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF chunk size: {}",
            dsd_chunk_size
        )));
    }

    let fmt_offset = dsd_chunk_size;
    let mut fmt_chunk = [0u8; 52];
    read_exact_at(file, fmt_offset, &mut fmt_chunk)?;
    if &fmt_chunk[0..4] != b"fmt " {
        return Err(AppError::InvalidInput(
            "DSF missing 'fmt ' chunk at expected offset".into(),
        ));
    }
    let fmt_chunk_size = le_u64(&fmt_chunk, 4);
    if fmt_chunk_size < 52 {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF 'fmt ' chunk size: {}",
            fmt_chunk_size
        )));
    }

    let format_id = le_u32(&fmt_chunk, 16);
    if format_id != 0 {
        return Err(AppError::InvalidInput(format!(
            "Unsupported DSF format_id {} (only raw DSD format_id 0 is supported)",
            format_id
        )));
    }

    let channels_u32 = le_u32(&fmt_chunk, 24);
    if channels_u32 == 0 || channels_u32 > MAX_CHANNELS as u32 {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF channel count: {}",
            channels_u32
        )));
    }
    let channels = channels_u32 as u16;

    let dsd_sample_rate = le_u32(&fmt_chunk, 28);
    let dop_rate = dop_pcm_sample_rate(dsd_sample_rate)?;

    let bits_per_sample_u32 = le_u32(&fmt_chunk, 32);
    let lsb_first = match bits_per_sample_u32 {
        1 => true,
        8 => false,
        other => {
            return Err(AppError::InvalidInput(format!(
                "Unsupported DSF bits_per_sample {} (expected 1 LSB-first or 8 MSB-first)",
                other
            )));
        }
    };

    let sample_count = le_u64(&fmt_chunk, 36);
    let block_size_per_channel = le_u32(&fmt_chunk, 44);
    if block_size_per_channel == 0 || block_size_per_channel > MAX_DSF_BLOCK_SIZE {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF block_size_per_channel: {}",
            block_size_per_channel
        )));
    }

    let superblock_bytes = (channels as u64)
        .checked_mul(block_size_per_channel as u64)
        .ok_or_else(|| AppError::InvalidInput("DSF superblock size overflow".into()))?;
    if superblock_bytes > MAX_DSF_SUPERBLOCK_BYTES {
        return Err(AppError::InvalidInput(format!(
            "DSF superblock size {} exceeds safety bound",
            superblock_bytes
        )));
    }

    let data_chunk_offset = fmt_offset
        .checked_add(fmt_chunk_size)
        .ok_or_else(|| AppError::InvalidInput("DSF data chunk offset overflow".into()))?;
    let mut data_hdr = [0u8; 12];
    read_exact_at(file, data_chunk_offset, &mut data_hdr)?;
    if &data_hdr[0..4] != b"data" {
        return Err(AppError::InvalidInput(
            "DSF missing 'data' chunk after 'fmt '".into(),
        ));
    }
    let data_chunk_size = le_u64(&data_hdr, 4);
    if data_chunk_size < 12 {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF 'data' chunk size: {}",
            data_chunk_size
        )));
    }

    let data_offset = data_chunk_offset
        .checked_add(12)
        .ok_or_else(|| AppError::InvalidInput("DSF data payload offset overflow".into()))?;
    let declared_payload = data_chunk_size - 12;
    let available_payload = file_len.saturating_sub(data_offset);
    let data_bytes = declared_payload.min(available_payload);

    let complete_superblocks = data_bytes / superblock_bytes;
    let max_bytes_per_channel = complete_superblocks
        .checked_mul(block_size_per_channel as u64)
        .ok_or_else(|| AppError::InvalidInput("DSF byte count overflow".into()))?;
    let max_samples_from_data = max_bytes_per_channel.saturating_mul(8);
    let frames_from_data = max_bytes_per_channel.div_ceil(2);
    let valid_samples_per_channel = if sample_count > 0 {
        sample_count.min(max_samples_from_data)
    } else {
        max_samples_from_data
    };
    let total_dop_frames = if sample_count > 0 {
        valid_samples_per_channel.div_ceil(16).min(frames_from_data)
    } else {
        max_bytes_per_channel / 2
    };

    if total_dop_frames == 0 {
        return Err(AppError::InvalidInput(format!(
            "DSF '{}' contains zero complete DoP frames",
            path.display()
        )));
    }

    let block_align = channels * DOP_BYTES_PER_SAMPLE;
    let pcm_data_bytes = total_dop_frames
        .checked_mul(block_align as u64)
        .ok_or_else(|| AppError::InvalidInput("DSF virtual PCM byte count overflow".into()))?;
    let duration_secs = (total_dop_frames as f64) / (dop_rate as f64);

    Ok(DopSourceInfo {
        path: path.to_path_buf(),
        container: DsdContainerFormat::Dsf,
        channels,
        dsd_sample_rate,
        dop_pcm_sample_rate: dop_rate,
        bits_per_sample: bits_per_sample_u32 as u16,
        lsb_first,
        block_size_per_channel,
        data_offset,
        data_bytes,
        valid_samples_per_channel,
        total_dop_frames,
        block_align,
        pcm_data_bytes,
        duration_secs,
    })
}

fn parse_dff_source(path: &Path, file: &mut File, file_len: u64) -> AppResult<DopSourceInfo> {
    let mut top = [0u8; 16];
    read_exact_at(file, 0, &mut top)?;
    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return Err(AppError::InvalidInput(format!(
            "Invalid Philips DSDIFF header in '{}'",
            path.display()
        )));
    }

    let frm8_size = be_u64(&top, 4);
    let frm8_end = 12u64.saturating_add(frm8_size).min(file_len);

    let mut sample_rate: Option<u32> = None;
    let mut channels: Option<u16> = None;
    let mut compression: Option<[u8; 4]> = None;
    let mut dsd_data_offset: Option<u64> = None;
    let mut dsd_data_bytes: Option<u64> = None;

    let mut pos: u64 = 16;
    while frm8_end.saturating_sub(pos) >= 12 {
        let mut ck = [0u8; 12];
        if read_exact_at(file, pos, &mut ck).is_err() {
            break;
        }
        let id: [u8; 4] = fourcc(&ck, 0);
        let size = be_u64(&ck, 4);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(frm8_end);

        match &id {
            b"PROP" => {
                if size >= 4 && data_end.saturating_sub(data_start) >= 4 {
                    let mut ptype = [0u8; 4];
                    if read_exact_at(file, data_start, &mut ptype).is_ok() && &ptype == b"SND " {
                        let mut sub_pos = data_start + 4;
                        while data_end.saturating_sub(sub_pos) >= 12 {
                            let mut sub_ck = [0u8; 12];
                            if read_exact_at(file, sub_pos, &mut sub_ck).is_err() {
                                break;
                            }
                            let sub_id: [u8; 4] = fourcc(&sub_ck, 0);
                            let sub_sz = be_u64(&sub_ck, 4);
                            let sub_data = sub_pos + 12;

                            match &sub_id {
                                b"FS  "
                                    if sub_sz >= 4 && data_end.saturating_sub(sub_data) >= 4 =>
                                {
                                    let mut b = [0u8; 4];
                                    if read_exact_at(file, sub_data, &mut b).is_ok() {
                                        sample_rate = Some(u32::from_be_bytes(b));
                                    }
                                }
                                b"CHNL"
                                    if sub_sz >= 2 && data_end.saturating_sub(sub_data) >= 2 =>
                                {
                                    let mut b = [0u8; 2];
                                    if read_exact_at(file, sub_data, &mut b).is_ok() {
                                        channels = Some(u16::from_be_bytes(b));
                                    }
                                }
                                b"CMPR"
                                    if sub_sz >= 4 && data_end.saturating_sub(sub_data) >= 4 =>
                                {
                                    let mut b = [0u8; 4];
                                    if read_exact_at(file, sub_data, &mut b).is_ok() {
                                        if &b == b"DST " {
                                            return Err(AppError::InvalidInput(
                                                "DST-compressed DFF streams are not supported for direct DoP bit-packing"
                                                    .into(),
                                            ));
                                        }
                                        compression = Some(b);
                                    }
                                }
                                _ => {}
                            }

                            let padded = sub_sz.saturating_add(sub_sz & 1);
                            let next_sub = sub_data.saturating_add(padded);
                            if next_sub <= sub_pos || next_sub > data_end {
                                break;
                            }
                            sub_pos = next_sub;
                        }
                    }
                }
            }
            b"DST " => {
                return Err(AppError::InvalidInput(
                    "DST-compressed DFF streams are not supported for direct DoP bit-packing"
                        .into(),
                ));
            }
            b"DSD " => {
                dsd_data_offset = Some(data_start);
                dsd_data_bytes = Some(data_end.saturating_sub(data_start));
            }
            _ => {}
        }

        let padded = size.saturating_add(size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos || next_pos > frm8_end {
            break;
        }
        pos = next_pos;
    }

    if let Some(cmpr) = compression {
        if &cmpr != b"DSD " {
            let label = String::from_utf8_lossy(&cmpr);
            return Err(AppError::InvalidInput(format!(
                "Unsupported DFF compression '{}' (only uncompressed 'DSD ' is supported for DoP)",
                label
            )));
        }
    }

    let dsd_sample_rate = sample_rate.ok_or_else(|| {
        AppError::InvalidInput(format!("DFF '{}' missing 'FS  ' sample rate", path.display()))
    })?;
    let dop_rate = dop_pcm_sample_rate(dsd_sample_rate)?;

    let channels = channels.ok_or_else(|| {
        AppError::InvalidInput(format!("DFF '{}' missing 'CHNL' chunk", path.display()))
    })?;
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(AppError::InvalidInput(format!(
            "Invalid DFF channel count: {}",
            channels
        )));
    }

    let data_offset = dsd_data_offset.ok_or_else(|| {
        AppError::InvalidInput(format!(
            "DFF '{}' missing uncompressed 'DSD ' audio data chunk",
            path.display()
        ))
    })?;
    let data_bytes = dsd_data_bytes.unwrap_or(0);
    let channel_bytes = data_bytes / (channels as u64);
    let valid_samples_per_channel = channel_bytes.saturating_mul(8);
    let total_dop_frames = channel_bytes.div_ceil(2);
    if total_dop_frames == 0 {
        return Err(AppError::InvalidInput(format!(
            "DFF '{}' contains zero complete DoP frames",
            path.display()
        )));
    }

    let block_align = channels * DOP_BYTES_PER_SAMPLE;
    let pcm_data_bytes = total_dop_frames
        .checked_mul(block_align as u64)
        .ok_or_else(|| AppError::InvalidInput("DFF virtual PCM byte count overflow".into()))?;
    let duration_secs = (total_dop_frames as f64) / (dop_rate as f64);

    Ok(DopSourceInfo {
        path: path.to_path_buf(),
        container: DsdContainerFormat::Dff,
        channels,
        dsd_sample_rate,
        dop_pcm_sample_rate: dop_rate,
        bits_per_sample: 1,
        lsb_first: false,
        block_size_per_channel: 0,
        data_offset,
        data_bytes,
        valid_samples_per_channel,
        total_dop_frames,
        block_align,
        pcm_data_bytes,
        duration_secs,
    })
}

fn read_exact_at(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)?;
    Ok(())
}

/// Read up to `buf.len()` bytes starting at `offset`, clamped strictly to `max_end`, and fill
/// any trailing shortfall with `pad_byte` (`0x69` MSB / `0x96` LSB zero-DC DSD silence).
fn read_bounded_with_pad(
    file: &mut File,
    offset: u64,
    max_end: u64,
    buf: &mut [u8],
    pad_byte: u8,
) -> AppResult<()> {
    if buf.is_empty() {
        return Ok(());
    }
    if offset >= max_end {
        buf.fill(pad_byte);
        return Ok(());
    }
    let avail = (max_end - offset).min(buf.len() as u64) as usize;
    file.seek(SeekFrom::Start(offset))?;
    let mut filled = 0usize;
    while filled < avail {
        match file.read(&mut buf[filled..avail]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(AppError::from(e)),
        }
    }
    if filled < buf.len() {
        buf[filled..].fill(pad_byte);
    }
    Ok(())
}

/// Prepared DoP v1.1 loopback stream metadata returned to the playback engine.
#[derive(Debug, Clone, PartialEq)]
pub struct DopPreparedStream {
    pub url: String,
    pub dop_pcm_sample_rate: u32,
    pub dsd_sample_rate: u32,
    pub channels: u16,
    pub total_virtual_bytes: u64,
    pub duration_secs: f64,
}

#[derive(Clone)]
struct RegisteredDopEntry {
    handle: Arc<DopStreamHandle>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct RegistryState {
    entries: HashMap<String, RegisteredDopEntry>,
    order: VecDeque<String>,
}

struct DopStreamServerInner {
    listen_addr: SocketAddr,
    registry: Arc<RwLock<RegistryState>>,
    shutdown: Arc<AtomicBool>,
    token_seq: AtomicU64,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
    worker_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Drop for DopStreamServerInner {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in guard.entries.values() {
                entry.cancelled.store(true, Ordering::SeqCst);
            }
            guard.entries.clear();
            guard.order.clear();
        }
        // Wake the blocking TcpListener::accept() cleanly.
        let _ = TcpStream::connect_timeout(&self.listen_addr, Duration::from_millis(100));
        if let Ok(mut guard) = self.accept_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        let workers = {
            let mut guard = self
                .worker_threads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for worker in workers {
            let _ = worker.join();
        }
    }
}

/// Lightweight in-process loopback HTTP/1.1 byte-range server for live DoP v1.1 streaming.
///
/// Serves `/dop/<token>.wav` over `127.0.0.1:<ephemeral>` with `GET`, `HEAD`, `200 OK`,
/// `206 Partial Content`, `Accept-Ranges: bytes`, and `Content-Range` so `libmpv` can
/// play and instantaneously seek DSD tracks without writing temporary files to disk.
#[derive(Clone)]
pub struct DopStreamServer {
    inner: Arc<DopStreamServerInner>,
}

impl std::fmt::Debug for DopStreamServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DopStreamServer")
            .field("listen_addr", &self.inner.listen_addr)
            .finish()
    }
}

impl DopStreamServer {
    /// Bind an ephemeral loopback listener (`127.0.0.1:0`) and start the background accept loop.
    pub fn new() -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let listen_addr = listener.local_addr()?;
        let registry = Arc::new(RwLock::new(RegistryState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));

        let accept_registry = Arc::clone(&registry);
        let accept_shutdown = Arc::clone(&shutdown);
        let accept_workers = Arc::clone(&worker_threads);

        let handle = thread::Builder::new()
            .name("hiresdesk-dop-http".to_string())
            .spawn(move || {
                run_accept_loop(listener, accept_registry, accept_shutdown, accept_workers);
            })
            .map_err(|e| AppError::Io(format!("Failed to spawn DoP HTTP thread: {}", e)))?;

        debug!("DopStreamServer bound on http://{}", listen_addr);

        Ok(Self {
            inner: Arc::new(DopStreamServerInner {
                listen_addr,
                registry,
                shutdown,
                token_seq: AtomicU64::new(1),
                accept_thread: Mutex::new(Some(handle)),
                worker_threads,
            }),
        })
    }

    /// Parse and register a `.dsf` or uncompressed `.dff` file for DoP v1.1 streaming.
    pub fn register_dsd_file(&self, path: &Path) -> AppResult<DopPreparedStream> {
        let stream_handle = Arc::new(DopStreamHandle::open(path)?);
        let src = stream_handle.source();
        let total_virtual_bytes = stream_handle.total_virtual_bytes();
        let dop_pcm_sample_rate = src.dop_pcm_sample_rate;
        let dsd_sample_rate = src.dsd_sample_rate;
        let channels = src.channels;
        let duration_secs = src.duration_secs;

        let seq = self.inner.token_seq.fetch_add(1, Ordering::Relaxed);
        let token = format!("{}-{}", seq, Uuid::new_v4().simple());

        {
            let mut guard = self
                .inner
                .registry
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.entries.insert(
                token.clone(),
                RegisteredDopEntry {
                    handle: stream_handle,
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            );
            guard.order.push_back(token.clone());
            while guard.order.len() > MAX_REGISTERED_STREAMS {
                if let Some(evicted) = guard.order.pop_front() {
                    if let Some(old_entry) = guard.entries.remove(&evicted) {
                        old_entry.cancelled.store(true, Ordering::SeqCst);
                    }
                }
            }
        }

        let url = format!(
            "http://127.0.0.1:{}/dop/{}.wav",
            self.inner.listen_addr.port(),
            token
        );

        Ok(DopPreparedStream {
            url,
            dop_pcm_sample_rate,
            dsd_sample_rate,
            channels,
            total_virtual_bytes,
            duration_secs,
        })
    }

    /// Remove all registered DoP streams from the loopback server, abort any stalled readers,
    /// and reap finished connection worker threads.
    pub fn clear(&self) {
        {
            let mut guard = self
                .inner
                .registry
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in guard.entries.values() {
                entry.cancelled.store(true, Ordering::SeqCst);
            }
            guard.entries.clear();
            guard.order.clear();
        }
        reap_finished_workers(&self.inner.worker_threads);
    }
}

fn reap_finished_workers(workers: &Mutex<Vec<JoinHandle<()>>>) {
    let mut guard = workers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut i = 0usize;
    while i < guard.len() {
        if guard[i].is_finished() {
            let finished = guard.swap_remove(i);
            let _ = finished.join();
        } else {
            i += 1;
        }
    }
}

fn run_accept_loop(
    listener: TcpListener,
    registry: Arc<RwLock<RegistryState>>,
    shutdown: Arc<AtomicBool>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
) {
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shutdown.load(Ordering::SeqCst) {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    break;
                }
                reap_finished_workers(&workers);
                let conn_registry = Arc::clone(&registry);
                let conn_shutdown = Arc::clone(&shutdown);
                match thread::Builder::new()
                    .name("hiresdesk-dop-conn".to_string())
                    .spawn(move || handle_http_connection(stream, conn_registry, conn_shutdown))
                {
                    Ok(worker) => {
                        let mut guard = workers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.push(worker);
                    }
                    Err(err) => {
                        warn!("Failed to spawn DoP HTTP connection handler: {}", err);
                    }
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                warn!("DopStreamServer accept error: {}", err);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRangeParse {
    Full,
    Partial { start: u64, end_inclusive: u64 },
    Unsatisfiable,
}

fn parse_http_range_header(header: Option<&str>, total_len: u64) -> ByteRangeParse {
    let Some(raw) = header else {
        return ByteRangeParse::Full;
    };
    if total_len == 0 {
        return ByteRangeParse::Unsatisfiable;
    }

    let trimmed = raw.trim();
    let Some(spec) = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bytes="))
        .map(|_| trimmed[6..].trim())
    else {
        return ByteRangeParse::Full;
    };

    if spec.contains(',') {
        return ByteRangeParse::Unsatisfiable;
    }

    let Some((start_str, end_str)) = spec.split_once('-') else {
        return ByteRangeParse::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    match (start_str.is_empty(), end_str.is_empty()) {
        (true, true) => ByteRangeParse::Unsatisfiable,
        (true, false) => {
            let Ok(suffix) = end_str.parse::<u64>() else {
                return ByteRangeParse::Unsatisfiable;
            };
            if suffix == 0 {
                return ByteRangeParse::Unsatisfiable;
            }
            let start = total_len.saturating_sub(suffix);
            ByteRangeParse::Partial {
                start,
                end_inclusive: total_len - 1,
            }
        }
        (false, true) => {
            let Ok(start) = start_str.parse::<u64>() else {
                return ByteRangeParse::Unsatisfiable;
            };
            if start >= total_len {
                return ByteRangeParse::Unsatisfiable;
            }
            ByteRangeParse::Partial {
                start,
                end_inclusive: total_len - 1,
            }
        }
        (false, false) => {
            let (Ok(start), Ok(end)) = (start_str.parse::<u64>(), end_str.parse::<u64>()) else {
                return ByteRangeParse::Unsatisfiable;
            };
            if start >= total_len || start > end {
                return ByteRangeParse::Unsatisfiable;
            }
            ByteRangeParse::Partial {
                start,
                end_inclusive: end.min(total_len - 1),
            }
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos);
    }
    buf.windows(2).position(|w| w == b"\n\n")
}

#[derive(Debug, PartialEq, Eq)]
enum HttpHeaderReadOutcome {
    Headers(String),
    TooLarge,
    IncompleteOrTimeout,
}

fn read_http_request_headers(stream: &mut TcpStream) -> HttpHeaderReadOutcome {
    read_http_request_headers_with_deadline(stream, MAX_HTTP_HEADER_READ_DEADLINE)
}

fn read_http_request_headers_with_deadline(
    stream: &mut TcpStream,
    total_deadline: Duration,
) -> HttpHeaderReadOutcome {
    let deadline = Instant::now() + total_deadline;
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 1024];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return HttpHeaderReadOutcome::IncompleteOrTimeout;
        }
        let _ = stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))));

        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(end) = find_header_end(&buf) {
                    if end > MAX_HTTP_HEADER_BYTES {
                        return HttpHeaderReadOutcome::TooLarge;
                    }
                    return HttpHeaderReadOutcome::Headers(
                        String::from_utf8_lossy(&buf[..end]).into_owned(),
                    );
                }
                if buf.len() > MAX_HTTP_HEADER_BYTES {
                    return HttpHeaderReadOutcome::TooLarge;
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return HttpHeaderReadOutcome::IncompleteOrTimeout,
        }
    }

    match find_header_end(&buf) {
        Some(end) if end > MAX_HTTP_HEADER_BYTES => HttpHeaderReadOutcome::TooLarge,
        Some(end) => {
            HttpHeaderReadOutcome::Headers(String::from_utf8_lossy(&buf[..end]).into_owned())
        }
        None if buf.len() > MAX_HTTP_HEADER_BYTES => HttpHeaderReadOutcome::TooLarge,
        None => HttpHeaderReadOutcome::IncompleteOrTimeout,
    }
}

fn write_simple_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut resp = format!("HTTP/1.1 {}\r\n", status);
    for (k, v) in extra_headers {
        resp.push_str(k);
        resp.push_str(": ");
        resp.push_str(v);
        resp.push_str("\r\n");
    }
    resp.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

struct InterruptibleTcpWriter<'a> {
    stream: &'a mut TcpStream,
    shutdown: &'a AtomicBool,
    cancelled: &'a AtomicBool,
}

impl Write for InterruptibleTcpWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.shutdown.load(Ordering::Relaxed) || self.cancelled.load(Ordering::Relaxed) {
                return Err(std::io::Error::new(
                    ErrorKind::ConnectionAborted,
                    "DoP loopback stream cancelled",
                ));
            }
            match self.stream.write(buf) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        ErrorKind::WriteZero,
                        "DoP HTTP client closed socket",
                    ));
                }
                Ok(n) => return Ok(n),
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(ref e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        loop {
            if self.shutdown.load(Ordering::Relaxed) || self.cancelled.load(Ordering::Relaxed) {
                return Err(std::io::Error::new(
                    ErrorKind::ConnectionAborted,
                    "DoP loopback stream cancelled",
                ));
            }
            match self.stream.flush() {
                Ok(()) => return Ok(()),
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(ref e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn handle_http_connection(
    mut stream: TcpStream,
    registry: Arc<RwLock<RegistryState>>,
    shutdown: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(MAX_HTTP_HEADER_READ_DEADLINE));
    let _ = stream.set_write_timeout(Some(TCP_WRITE_POLL_TIMEOUT));
    let _ = stream.set_nodelay(true);

    let raw_headers = match read_http_request_headers(&mut stream) {
        HttpHeaderReadOutcome::Headers(headers) => headers,
        HttpHeaderReadOutcome::TooLarge => {
            let _ = write_simple_response(
                &mut stream,
                "431 Request Header Fields Too Large",
                &[],
            );
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut drain = [0u8; 1024];
            let mut drained = 0usize;
            while drained < 64 * 1024 {
                match stream.read(&mut drain) {
                    Ok(0) => break,
                    Ok(n) => drained += n,
                    Err(_) => break,
                }
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        HttpHeaderReadOutcome::IncompleteOrTimeout => {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
    };

    let mut lines = raw_headers.lines();
    let Some(request_line) = lines.next().map(str::trim) else {
        let _ = write_simple_response(&mut stream, "400 Bad Request", &[]);
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");

    if method != "GET" && method != "HEAD" {
        let _ = write_simple_response(
            &mut stream,
            "405 Method Not Allowed",
            &[("Allow", "GET, HEAD")],
        );
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    }

    let path_only = raw_target.split('?').next().unwrap_or("");
    let Some(token) = path_only
        .strip_prefix("/dop/")
        .and_then(|rest| rest.strip_suffix(".wav"))
        .filter(|t| !t.is_empty() && !t.contains('/'))
    else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };

    let entry = {
        let guard = registry
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entries.get(token).cloned()
    };

    let Some(entry) = entry else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };

    let handle = entry.handle;
    let cancelled = entry.cancelled;

    let mut range_header: Option<&str> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range_header = Some(value.trim());
                break;
            }
        }
    }

    let total = handle.total_virtual_bytes();
    let is_head = method == "HEAD";

    match parse_http_range_header(range_header, total) {
        ByteRangeParse::Unsatisfiable => {
            let content_range = format!("bytes */{}", total);
            let _ = write_simple_response(
                &mut stream,
                "416 Range Not Satisfiable",
                &[("Content-Range", &content_range)],
            );
        }
        ByteRangeParse::Full => {
            let resp_headers = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: audio/wav\r\n\
                 Accept-Ranges: bytes\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-store\r\n\
                 Connection: close\r\n\
                 \r\n",
                total
            );
            let mut writer = InterruptibleTcpWriter {
                stream: &mut stream,
                shutdown: &shutdown,
                cancelled: &cancelled,
            };
            if writer.write_all(resp_headers.as_bytes()).is_ok() {
                if !is_head && total > 0 {
                    if let Err(err) = handle.stream_range(0, total - 1, &mut writer) {
                        debug!("DoP HTTP full stream ended early: {}", err);
                    }
                }
                let _ = writer.flush();
            }
        }
        ByteRangeParse::Partial {
            start,
            end_inclusive,
        } => {
            let content_len = (end_inclusive - start) + 1;
            let resp_headers = format!(
                "HTTP/1.1 206 Partial Content\r\n\
                 Content-Type: audio/wav\r\n\
                 Accept-Ranges: bytes\r\n\
                 Content-Range: bytes {}-{}/{}\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-store\r\n\
                 Connection: close\r\n\
                 \r\n",
                start, end_inclusive, total, content_len
            );
            let mut writer = InterruptibleTcpWriter {
                stream: &mut stream,
                shutdown: &shutdown,
                cancelled: &cancelled,
            };
            if writer.write_all(resp_headers.as_bytes()).is_ok() {
                if !is_head {
                    if let Err(err) = handle.stream_range(start, end_inclusive, &mut writer) {
                        debug!("DoP HTTP partial stream ended early: {}", err);
                    }
                }
                let _ = writer.flush();
            }
        }
    }

    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "hiresdesk_dop_test_{}_{}",
                prefix,
                Uuid::new_v4().simple()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Build a standards-compliant Sony `.dsf` test file with arbitrary `block_size_per_channel`.
    fn write_synthetic_dsf(
        path: &Path,
        sample_rate: u32,
        bits_per_sample: u32,
        block_size: u32,
        sample_count: u64,
        channel_bytes: &[&[u8]],
    ) {
        let channels = channel_bytes.len() as u32;
        let block_usize = block_size as usize;
        let max_len = channel_bytes.iter().map(|c| c.len()).max().unwrap_or(0);
        let num_superblocks = max_len.div_ceil(block_usize).max(1);

        let mut payload = Vec::with_capacity(num_superblocks * (channels as usize) * block_usize);
        for sb in 0..num_superblocks {
            for ch in channel_bytes {
                let start = sb * block_usize;
                for i in 0..block_usize {
                    let b = ch.get(start + i).copied().unwrap_or(0x69);
                    payload.push(b);
                }
            }
        }

        let data_chunk_size = 12u64 + payload.len() as u64;
        let total_file_size = 28u64 + 52u64 + data_chunk_size;

        let mut out = Vec::with_capacity(total_file_size as usize);
        // DSD chunk (28 bytes)
        out.extend_from_slice(b"DSD ");
        out.extend_from_slice(&28u64.to_le_bytes());
        out.extend_from_slice(&total_file_size.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());

        // fmt chunk (52 bytes)
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&52u64.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // format version
        out.extend_from_slice(&0u32.to_le_bytes()); // format_id = 0 (raw DSD)
        out.extend_from_slice(&channels.to_le_bytes()); // channel_type
        out.extend_from_slice(&channels.to_le_bytes()); // channel_num
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(&sample_count.to_le_bytes());
        out.extend_from_slice(&block_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved

        // data chunk
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_chunk_size.to_le_bytes());
        out.extend_from_slice(&payload);

        fs::write(path, &out).expect("write synthetic DSF");
    }

    /// Build a standards-compliant Philips `.dff` (DSDIFF) test file (with odd-sized CMPR chunk).
    fn write_synthetic_dff(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        compression: &[u8; 4],
        interleaved_dsd_bytes: &[u8],
    ) {
        let mut prop_payload = Vec::new();
        prop_payload.extend_from_slice(b"SND ");

        // FS sub-chunk
        prop_payload.extend_from_slice(b"FS  ");
        prop_payload.extend_from_slice(&4u64.to_be_bytes());
        prop_payload.extend_from_slice(&sample_rate.to_be_bytes());

        // CMPR sub-chunk (19 bytes = odd size to exercise IFF 2-byte alignment padding)
        let cmpr_name = b"not compressed";
        let cmpr_size = 4u64 + 1 + cmpr_name.len() as u64; // 19 bytes (odd)
        prop_payload.extend_from_slice(b"CMPR");
        prop_payload.extend_from_slice(&cmpr_size.to_be_bytes());
        prop_payload.extend_from_slice(compression);
        prop_payload.push(cmpr_name.len() as u8);
        prop_payload.extend_from_slice(cmpr_name);
        if (cmpr_size & 1) == 1 {
            prop_payload.push(0); // IFF pad byte
        }

        // CHNL sub-chunk (placed after odd-sized CMPR to verify padding math!)
        let chnl_size = 2u64 + (channels as u64) * 4;
        prop_payload.extend_from_slice(b"CHNL");
        prop_payload.extend_from_slice(&chnl_size.to_be_bytes());
        prop_payload.extend_from_slice(&channels.to_be_bytes());
        for i in 0..channels {
            let label = match i {
                0 => b"SLFT",
                1 => b"SRGT",
                _ => b"C   ",
            };
            prop_payload.extend_from_slice(label);
        }

        let mut body = Vec::new();
        body.extend_from_slice(b"DSD ");

        // PROP chunk
        body.extend_from_slice(b"PROP");
        body.extend_from_slice(&(prop_payload.len() as u64).to_be_bytes());
        body.extend_from_slice(&prop_payload);
        if (prop_payload.len() & 1) == 1 {
            body.push(0);
        }

        // Sound data chunk ("DSD " or "DST ")
        body.extend_from_slice(compression);
        body.extend_from_slice(&(interleaved_dsd_bytes.len() as u64).to_be_bytes());
        body.extend_from_slice(interleaved_dsd_bytes);
        if (interleaved_dsd_bytes.len() & 1) == 1 {
            body.push(0);
        }

        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(b"FRM8");
        out.extend_from_slice(&(body.len() as u64).to_be_bytes());
        out.extend_from_slice(&body);

        fs::write(path, &out).expect("write synthetic DFF");
    }

    fn http_request(url: &str, method: &str, range: Option<&str>) -> (String, Vec<u8>) {
        let rest = url
            .strip_prefix("http://")
            .expect("url must start with http://");
        let (host_port, path) = rest.split_once('/').expect("url must contain path");
        let mut stream = TcpStream::connect(host_port).expect("connect to loopback DoP server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");

        let mut req = format!("{} /{} HTTP/1.1\r\nHost: {}\r\n", method, path, host_port);
        if let Some(r) = range {
            req.push_str(&format!("Range: {}\r\n", r));
        }
        req.push_str("Connection: close\r\n\r\n");

        stream.write_all(req.as_bytes()).expect("write HTTP request");
        stream.flush().expect("flush HTTP request");

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read HTTP response");

        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response must have CRLFCRLF separator");
        let header_str = String::from_utf8(raw[..sep].to_vec()).expect("valid UTF-8 headers");
        let body = raw[sep + 4..].to_vec();
        (header_str, body)
    }

    #[test]
    fn should_engage_dop_enforces_safety_lock() {
        // Safe explicit exclusive bit-perfect paths -> engage
        assert!(should_engage_dop(
            "dop",
            true,
            true,
            "wasapi/{usb-dac-01}",
            false
        ));
        assert!(should_engage_dop("native", true, true, "auto", true));
        assert!(should_engage_dop(
            "DOP",
            true,
            true,
            "wasapi/{usb-dac-01}",
            true
        ));
        assert!(should_engage_dop(
            "Native",
            true,
            true,
            "wasapi/{dac-02}",
            false
        ));

        // Unsafe / non-DoP paths -> strictly blocked
        assert!(!should_engage_dop(
            "pcm",
            true,
            true,
            "wasapi/{usb-dac-01}",
            true
        ));
        assert!(!should_engage_dop(
            "dop",
            false,
            true,
            "wasapi/{usb-dac-01}",
            true
        ));
        assert!(!should_engage_dop(
            "dop",
            true,
            false,
            "wasapi/{usb-dac-01}",
            true
        ));
        assert!(!should_engage_dop("dop", true, true, "auto", false));
        assert!(!should_engage_dop("dop", true, true, "  AUTO ", false));
        assert!(!should_engage_dop("dop", true, true, "", false));
        assert!(!should_engage_dop("native", true, true, "   ", false));
    }

    #[test]
    fn dop_pcm_sample_rate_mapping_and_rejection() {
        assert_eq!(dop_pcm_sample_rate(2_822_400).unwrap(), 176_400);
        assert_eq!(dop_pcm_sample_rate(5_644_800).unwrap(), 352_800);
        assert_eq!(dop_pcm_sample_rate(11_289_600).unwrap(), 705_600);
        assert_eq!(dop_pcm_sample_rate(3_072_000).unwrap(), 192_000);
        assert_eq!(dop_pcm_sample_rate(6_144_000).unwrap(), 384_000);
        assert_eq!(dop_pcm_sample_rate(12_288_000).unwrap(), 768_000);

        for invalid in [0u32, 44_100, 96_000, 192_000, 1_000_000, 22_579_200] {
            assert!(
                matches!(dop_pcm_sample_rate(invalid), Err(AppError::InvalidInput(_))),
                "expected InvalidInput for unsupported rate {}",
                invalid
            );
        }
    }

    #[test]
    fn dsf_lsb_to_msb_reversal_and_marker_alternation_across_blocks_and_seeks() {
        let dir = TempDirGuard::new("dsf");
        let path = dir.path().join("test_dsd64.dsf");

        // 6 DoP frames = 12 DSD bytes/channel = 96 DSD 1-bit samples/channel.
        // block_size = 4 bytes -> 3 superblocks (2 DoP frames per superblock).
        let left_raw: [u8; 12] = [
            0x80, 0x01, 0xA0, 0x05, // superblock 0 (frames 0, 1)
            0xC0, 0x03, 0xE0, 0x07, // superblock 1 (frames 2, 3)
            0x90, 0x09, 0xB0, 0x0D, // superblock 2 (frames 4, 5)
        ];
        let right_raw: [u8; 12] = [
            0xF0, 0x0F, 0x40, 0x02, // superblock 0
            0x20, 0x04, 0x60, 0x06, // superblock 1
            0x10, 0x08, 0x50, 0x0A, // superblock 2
        ];

        write_synthetic_dsf(&path, 2_822_400, 1, 4, 96, &[&left_raw, &right_raw]);

        let handle = DopStreamHandle::open(&path).expect("open synthetic DSF");
        assert_eq!(handle.source().container, DsdContainerFormat::Dsf);
        assert_eq!(handle.source().channels, 2);
        assert_eq!(handle.source().dsd_sample_rate, 2_822_400);
        assert_eq!(handle.source().dop_pcm_sample_rate, 176_400);
        assert!(handle.source().lsb_first);
        assert_eq!(handle.source().total_dop_frames, 6);
        assert_eq!(handle.wav_header().len(), STANDARD_WAV_HEADER_BYTES);
        assert_eq!(handle.total_virtual_bytes(), 44 + 6 * 6);

        // Verify 44-byte RIFF WAVE PCM header fields
        let hdr = handle.wav_header();
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(hdr[4..8].try_into().unwrap()), 36 + 36);
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes(hdr[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(hdr[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(hdr[24..28].try_into().unwrap()),
            176_400
        );
        assert_eq!(u16::from_le_bytes(hdr[32..34].try_into().unwrap()), 6);
        assert_eq!(u16::from_le_bytes(hdr[34..36].try_into().unwrap()), 24);
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(u32::from_le_bytes(hdr[40..44].try_into().unwrap()), 36);

        let full = handle
            .read_range(0, handle.total_virtual_bytes() - 1)
            .expect("read full DSF virtual WAV");
        assert_eq!(full.len(), 80);

        // Verify bit-exact LSB->MSB reversal and 0x05/0xFA marker alternation across all 6 frames
        let pcm = &full[44..];
        for frame_idx in 0..6usize {
            let expected_marker = if (frame_idx & 1) == 0 { 0x05u8 } else { 0xFAu8 };
            let off = frame_idx * 6;
            let l_b0 = left_raw[frame_idx * 2].reverse_bits();
            let l_b1 = left_raw[frame_idx * 2 + 1].reverse_bits();
            let r_b0 = right_raw[frame_idx * 2].reverse_bits();
            let r_b1 = right_raw[frame_idx * 2 + 1].reverse_bits();

            assert_eq!(
                &pcm[off..off + 6],
                &[l_b1, l_b0, expected_marker, r_b1, r_b0, expected_marker],
                "mismatch at DSF frame {}",
                frame_idx
            );
        }

        // Verify arbitrary random-access seeks (odd frames, cross-superblock, unaligned mid-sample)
        let seek_ranges: &[(u64, u64)] = &[
            (0, 43),   // header only
            (40, 51),  // header -> frame 0 -> partial frame 1
            (50, 55),  // odd frame 1 only (must carry 0xFA!)
            (50, 61),  // cross superblock 0 -> 1 (frames 1 & 2: 0xFA then 0x05)
            (57, 74),  // unaligned mid-sample across superblocks 1 -> 2
            (68, 68),  // single byte seek
            (74, 79),  // final odd frame 5 (must carry 0xFA!)
        ];
        for &(s, e) in seek_ranges {
            let slice = handle.read_range(s, e).expect("random-access read_range");
            assert_eq!(
                slice.as_slice(),
                &full[s as usize..=e as usize],
                "seek mismatch for range {}..={}",
                s,
                e
            );
        }
    }

    #[test]
    fn dff_uncompressed_parsing_packing_and_random_access() {
        let dir = TempDirGuard::new("dff");
        let path = dir.path().join("test_dsd128.dff");

        // Stereo DFF interleaved: [L0, R0, L1, R1, L2, R2, L3, R3, L4, R4, L5, R5, L6, R6, L7, R7]
        // 4 DoP frames (no bit reversal; DFF is MSB-first).
        let interleaved: [u8; 16] = [
            0x12, 0xA1, 0x34, 0xB2, // frame 0 (marker 0x05)
            0x56, 0xC3, 0x78, 0xD4, // frame 1 (marker 0xFA)
            0x9A, 0xE5, 0xBC, 0xF6, // frame 2 (marker 0x05)
            0xDE, 0x11, 0xF0, 0x22, // frame 3 (marker 0xFA)
        ];

        write_synthetic_dff(&path, 5_644_800, 2, b"DSD ", &interleaved);

        let handle = DopStreamHandle::open(&path).expect("open synthetic DFF");
        assert_eq!(handle.source().container, DsdContainerFormat::Dff);
        assert_eq!(handle.source().dsd_sample_rate, 5_644_800);
        assert_eq!(handle.source().dop_pcm_sample_rate, 352_800);
        assert_eq!(handle.source().channels, 2);
        assert!(!handle.source().lsb_first);
        assert_eq!(handle.source().total_dop_frames, 4);
        assert_eq!(handle.total_virtual_bytes(), 44 + 24);

        let full = handle
            .read_range(0, handle.total_virtual_bytes() - 1)
            .expect("read full DFF virtual WAV");

        let expected_pcm: [u8; 24] = [
            0x34, 0x12, 0x05, 0xB2, 0xA1, 0x05, // frame 0
            0x78, 0x56, 0xFA, 0xD4, 0xC3, 0xFA, // frame 1
            0xBC, 0x9A, 0x05, 0xF6, 0xE5, 0x05, // frame 2
            0xF0, 0xDE, 0xFA, 0x22, 0x11, 0xFA, // frame 3
        ];
        assert_eq!(&full[44..], &expected_pcm);

        // Random-access seek to odd frame 3 and unaligned middle slice
        let frame3 = handle.read_range(44 + 18, 44 + 23).expect("seek DFF frame 3");
        assert_eq!(frame3, vec![0xF0, 0xDE, 0xFA, 0x22, 0x11, 0xFA]);

        let unaligned = handle.read_range(47, 62).expect("unaligned DFF seek");
        assert_eq!(unaligned.as_slice(), &full[47..=62]);
    }

    #[test]
    fn dff_dst_compressed_rejected_with_invalid_input() {
        let dir = TempDirGuard::new("dst");
        let path = dir.path().join("compressed_dst.dff");
        let dummy_dst = [0xAAu8; 32];
        write_synthetic_dff(&path, 2_822_400, 2, b"DST ", &dummy_dst);

        assert!(matches!(
            parse_dsd_source(&path),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            DopStreamHandle::open(&path),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn rf64_header_used_when_virtual_stream_exceeds_4gib() {
        // 800,000,000 stereo 24-bit frames = 4,800,000,000 bytes (> u32::MAX)
        let hdr = build_dop_wav_header(2, 705_600, 800_000_000).expect("build RF64 header");
        assert_eq!(hdr.len(), RF64_WAV_HEADER_BYTES);
        assert_eq!(&hdr[0..4], b"RF64");
        assert_eq!(
            u32::from_le_bytes(hdr[4..8].try_into().unwrap()),
            0xFFFF_FFFF
        );
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[12..16], b"ds64");
        assert_eq!(u32::from_le_bytes(hdr[16..20].try_into().unwrap()), 28);
        assert_eq!(
            u64::from_le_bytes(hdr[20..28].try_into().unwrap()),
            4_800_000_072
        );
        assert_eq!(
            u64::from_le_bytes(hdr[28..36].try_into().unwrap()),
            4_800_000_000
        );
        assert_eq!(
            u64::from_le_bytes(hdr[36..44].try_into().unwrap()),
            800_000_000
        );
        assert_eq!(&hdr[48..52], b"fmt ");
        assert_eq!(u16::from_le_bytes(hdr[56..58].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(hdr[58..60].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(hdr[60..64].try_into().unwrap()),
            705_600
        );
        assert_eq!(u16::from_le_bytes(hdr[68..70].try_into().unwrap()), 6);
        assert_eq!(u16::from_le_bytes(hdr[70..72].try_into().unwrap()), 24);
        assert_eq!(&hdr[72..76], b"data");
        assert_eq!(
            u32::from_le_bytes(hdr[76..80].try_into().unwrap()),
            0xFFFF_FFFF
        );
    }

    #[test]
    fn http_loopback_server_serves_200_head_206_and_404_after_clear() {
        let dir = TempDirGuard::new("http");
        let path = dir.path().join("stream_test.dsf");
        let left_raw: [u8; 8] = [0x81, 0x42, 0x24, 0x18, 0xF0, 0x0F, 0xAA, 0x55];
        let right_raw: [u8; 8] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        write_synthetic_dsf(&path, 2_822_400, 1, 4, 64, &[&left_raw, &right_raw]);

        let expected_handle = DopStreamHandle::open(&path).expect("open reference handle");
        let expected_full = expected_handle
            .read_range(0, expected_handle.total_virtual_bytes() - 1)
            .expect("read reference full stream");
        let total = expected_full.len();

        let server = DopStreamServer::new().expect("start DopStreamServer");
        let prepared = server
            .register_dsd_file(&path)
            .expect("register DSF on loopback server");

        assert!(prepared.url.starts_with("http://127.0.0.1:"));
        assert!(prepared.url.contains("/dop/"));
        assert!(prepared.url.ends_with(".wav"));
        assert_eq!(prepared.dop_pcm_sample_rate, 176_400);
        assert_eq!(prepared.dsd_sample_rate, 2_822_400);
        assert_eq!(prepared.channels, 2);
        assert_eq!(prepared.total_virtual_bytes, total as u64);

        // 1. HEAD request -> 200 OK, exact metadata headers, empty body
        let (head_hdrs, head_body) = http_request(&prepared.url, "HEAD", None);
        assert!(head_hdrs.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(head_hdrs.contains("Accept-Ranges: bytes\r\n"));
        assert!(head_hdrs.contains("Content-Type: audio/wav\r\n"));
        assert!(head_hdrs.contains(&format!("Content-Length: {}\r\n", total)));
        assert!(head_body.is_empty());

        // 2. Full GET -> 200 OK, exact virtual WAV bytes
        let (get_hdrs, get_body) = http_request(&prepared.url, "GET", None);
        assert!(get_hdrs.starts_with("HTTP/1.1 200 OK\r\n"));
        assert_eq!(get_body, expected_full);

        // 3. Closed Range GET (frames 1 & 2 -> bytes 50..=61) -> 206 Partial Content
        let (p_hdrs, p_body) = http_request(&prepared.url, "GET", Some("bytes=50-61"));
        assert!(p_hdrs.starts_with("HTTP/1.1 206 Partial Content\r\n"));
        assert!(p_hdrs.contains(&format!("Content-Range: bytes 50-61/{}\r\n", total)));
        assert!(p_hdrs.contains("Content-Length: 12\r\n"));
        assert_eq!(p_body.as_slice(), &expected_full[50..=61]);
        // Confirm odd frame 1 keeps 0xFA and even frame 2 keeps 0x05
        assert_eq!(p_body[2], DOP_MARKER_ODD);
        assert_eq!(p_body[5], DOP_MARKER_ODD);
        assert_eq!(p_body[8], DOP_MARKER_EVEN);
        assert_eq!(p_body[11], DOP_MARKER_EVEN);

        // 4. Open-ended Range GET (bytes=56-)
        let (open_hdrs, open_body) = http_request(&prepared.url, "GET", Some("bytes=56-"));
        assert!(open_hdrs.starts_with("HTTP/1.1 206 Partial Content\r\n"));
        assert_eq!(open_body.as_slice(), &expected_full[56..]);

        // 5. Suffix Range GET (bytes=-10)
        let (suf_hdrs, suf_body) = http_request(&prepared.url, "GET", Some("bytes=-10"));
        assert!(suf_hdrs.starts_with("HTTP/1.1 206 Partial Content\r\n"));
        assert_eq!(suf_body.as_slice(), &expected_full[total - 10..]);

        // 6. Out-of-bounds Range GET -> 416 Range Not Satisfiable
        let (oob_hdrs, oob_body) = http_request(&prepared.url, "GET", Some("bytes=999999-"));
        assert!(oob_hdrs.starts_with("HTTP/1.1 416 Range Not Satisfiable\r\n"));
        assert!(oob_body.is_empty());

        // 7. After clear() -> 404 Not Found
        server.clear();
        let (gone_hdrs, gone_body) = http_request(&prepared.url, "GET", None);
        assert!(gone_hdrs.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(gone_body.is_empty());
    }

    #[test]
    fn dsf_zero_padded_tail_and_dff_odd_tail_strictly_emit_0x69_silence() {
        let dir = TempDirGuard::new("tail_0x69");
        let dsf_path = dir.path().join("zero_padded_tail.dsf");

        // DSF block_size = 8 bytes/ch (64 DSD bits/ch), but sample_count = 24 bits/ch (3 valid bytes/ch).
        // Encoder padded bytes 3..8 with 0x00 (DC spike!).
        // 24 samples -> 2 DoP frames (frame 0 uses bytes 0..=1; frame 1 uses byte 2 + padded byte 3).
        // Byte 3 MUST be sanitized to 0x69 (zero-DC DSD silence), NEVER 0x00!
        let left_padded: [u8; 8] = [0x80, 0x40, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00];
        let right_padded: [u8; 8] = [0x10, 0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00];
        write_synthetic_dsf(&dsf_path, 2_822_400, 1, 8, 24, &[&left_padded, &right_padded]);

        let dsf_handle = DopStreamHandle::open(&dsf_path).expect("open zero-padded DSF");
        assert_eq!(dsf_handle.source().total_dop_frames, 2);
        let dsf_full = dsf_handle
            .read_range(0, dsf_handle.total_virtual_bytes() - 1)
            .expect("read DSF stream");
        let pcm = &dsf_full[44..];
        assert_eq!(pcm.len(), 12);
        // Frame 0 (even -> 0x05): [L1_rev, L0_rev, 0x05, R1_rev, R0_rev, 0x05]
        assert_eq!(
            &pcm[0..6],
            &[
                0x40u8.reverse_bits(),
                0x80u8.reverse_bits(),
                DOP_MARKER_EVEN,
                0x08u8.reverse_bits(),
                0x10u8.reverse_bits(),
                DOP_MARKER_EVEN
            ]
        );
        // Frame 1 (odd -> 0xFA): byte 3 (beyond sample_count=24) MUST be 0x69, never 0x00!
        assert_eq!(
            &pcm[6..12],
            &[
                DSD_SILENCE_MSB,
                0x20u8.reverse_bits(),
                DOP_MARKER_ODD,
                DSD_SILENCE_MSB,
                0x04u8.reverse_bits(),
                DOP_MARKER_ODD
            ]
        );

        // DFF with odd byte count per channel (3 bytes/ch = 6 stereo bytes -> 2 DoP frames;
        // final missing byte per channel in frame 1 must pad with 0x69).
        let dff_path = dir.path().join("odd_tail.dff");
        let odd_interleaved: [u8; 6] = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC];
        write_synthetic_dff(&dff_path, 2_822_400, 2, b"DSD ", &odd_interleaved);

        let dff_handle = DopStreamHandle::open(&dff_path).expect("open odd-tail DFF");
        assert_eq!(dff_handle.source().total_dop_frames, 2);
        let dff_full = dff_handle
            .read_range(0, dff_handle.total_virtual_bytes() - 1)
            .expect("read odd-tail DFF");
        assert_eq!(
            &dff_full[44..],
            &[
                0x56,
                0x12,
                DOP_MARKER_EVEN,
                0x78,
                0x34,
                DOP_MARKER_EVEN,
                DSD_SILENCE_MSB,
                0x9A,
                DOP_MARKER_ODD,
                DSD_SILENCE_MSB,
                0xBC,
                DOP_MARKER_ODD,
            ]
        );
    }

    #[test]
    fn dop_server_reclaims_stalled_client_threads_and_file_handles_on_clear() {
        let dir = TempDirGuard::new("reclaim");
        let path = dir.path().join("big_stream.dsf");
        // 512 KiB per channel so response exceeds OS socket send buffer and blocks until cancelled.
        let ch_data = vec![DSD_SILENCE_LSB; 512 * 1024];
        write_synthetic_dsf(
            &path,
            2_822_400,
            1,
            4096,
            (ch_data.len() as u64) * 8,
            &[&ch_data, &ch_data],
        );

        let server = DopStreamServer::new().expect("start DopStreamServer");
        let prepared = server.register_dsd_file(&path).expect("register big DSF");
        let rest = prepared.url.strip_prefix("http://").unwrap();
        let (host_port, url_path) = rest.split_once('/').unwrap();

        let mut stalled_client = TcpStream::connect(host_port).expect("connect stalled client");
        let req = format!("GET /{url_path} HTTP/1.1\r\nHost: {host_port}\r\n\r\n");
        stalled_client.write_all(req.as_bytes()).unwrap();
        let mut tiny = [0u8; 64];
        let _ = stalled_client.read(&mut tiny);

        // Rapid track switch / clear() must abort the stalled stream within <= 500ms and release File handle.
        server.clear();
        thread::sleep(Duration::from_millis(350));
        drop(stalled_client);
        drop(server);

        // On Windows, fs::remove_file fails with sharing violation if any worker leaked an open File handle.
        fs::remove_file(&path).expect("source DSF handle must be cleanly closed and removable");
    }

    #[test]
    fn dop_server_returns_431_for_oversized_headers_and_enforces_slowloris_deadline() {
        let server = DopStreamServer::new().expect("start DopStreamServer");
        let addr = server.inner.listen_addr;

        // 1. Oversized header where `\r\n\r\n` arrives inside the chunk crossing MAX_HTTP_HEADER_BYTES.
        let mut client = TcpStream::connect(addr).expect("connect for 431 crossing-chunk test");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let pad = "x".repeat(MAX_HTTP_HEADER_BYTES + 128);
        let req = format!(
            "GET /dop/test.wav HTTP/1.1\r\nHost: {addr}\r\nX-Big: {pad}\r\n\r\n"
        );
        client.write_all(req.as_bytes()).expect("write oversized request");
        client.flush().expect("flush oversized request");
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).expect("read 431 response");
        let resp_text = String::from_utf8_lossy(&resp);
        assert_eq!(
            resp_text,
            "HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );

        // 2. Oversized header without `\r\n\r\n` terminator also returns 431 immediately.
        let mut client2 = TcpStream::connect(addr).expect("connect for 431 unterminated test");
        client2
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let unterminated = format!(
            "GET /dop/test.wav HTTP/1.1\r\nHost: {addr}\r\nX-Junk: {}",
            "y".repeat(MAX_HTTP_HEADER_BYTES + 2048)
        );
        client2
            .write_all(unterminated.as_bytes())
            .expect("write unterminated oversized request");
        let _ = client2.shutdown(std::net::Shutdown::Write);
        let mut resp2 = Vec::new();
        client2.read_to_end(&mut resp2).expect("read 431 response 2");
        assert!(String::from_utf8_lossy(&resp2)
            .starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n"));

        // 3. Slowloris total deadline aborts a drip client sending 1 byte every 45ms.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind slowloris test listener");
        let test_addr = listener.local_addr().expect("listener local_addr");
        let drip_thread = thread::spawn(move || {
            let mut s = TcpStream::connect(test_addr).expect("connect slowloris client");
            for _ in 0..20 {
                if s.write_all(b"A").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(45));
            }
        });
        let (mut server_stream, _) = listener.accept().expect("accept slowloris client");
        let started = Instant::now();
        let outcome =
            read_http_request_headers_with_deadline(&mut server_stream, Duration::from_millis(160));
        let elapsed = started.elapsed();
        drop(server_stream);
        let _ = drip_thread.join();
        assert_eq!(outcome, HttpHeaderReadOutcome::IncompleteOrTimeout);
        assert!(
            elapsed < Duration::from_secs(1),
            "Slowloris client should be cut off at cumulative deadline, took {:?}",
            elapsed
        );
    }

    #[test]
    fn dop_server_clear_reaps_finished_worker_threads() {
        let server = DopStreamServer::new().expect("start DopStreamServer");
        let url = format!("http://{}/dop/nonexistent.wav", server.inner.listen_addr);
        let (hdr, _) = http_request(&url, "GET", None);
        assert!(hdr.starts_with("HTTP/1.1 404 Not Found"));

        let wait_start = Instant::now();
        loop {
            let done = {
                let guard = server
                    .inner
                    .worker_threads
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                !guard.is_empty() && guard.iter().all(|h| h.is_finished())
            };
            if done || wait_start.elapsed() >= Duration::from_secs(2) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let before = server
            .inner
            .worker_threads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        assert!(
            before >= 1,
            "expected at least one finished worker handle queued before clear()"
        );

        server.clear();

        let after = server
            .inner
            .worker_threads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        assert_eq!(after, 0, "clear() must reap all finished worker threads");
    }
}
