//! Pure-Rust >4GB RF64 / BW64 (EBU Tech 3306 / ITU-R BS.2088) Streaming WAV Reader.
//!
//! Strict Redlines:
//! - Zero EQ, zero ReplayGain, zero DSP, zero `-3 dB` / `0.7071` downmix scaling (`0.0 dB` locked).
//! - Full 64-bit (`u64`) chunk offsets & byte-exact seeking across multi-gigabyte (`> 4 GiB`) files.
//! - Supports 16/24/32-bit signed integer PCM and 32/64-bit IEEE float PCM (`WAVE_FORMAT_PCM`,
//!   `WAVE_FORMAT_IEEE_FLOAT`, and `WAVE_FORMAT_EXTENSIBLE`).
//! - Channel handling:
//!   - `1ch` Mono -> lossless dual-mono `[M, M]` stereo output (`0.0 dB`).
//!   - `2ch` Stereo -> bit-exact `[L, R]` pass-through (`0.0 dB`).
//!   - `> 2ch` (e.g. `4ch`, `5.1ch`, `7.1ch`) -> `0.0 dB` Front L/R direct pass-through when
//!     `channel_guard_enabled` is true (zero `-3 dB` downmix coloration), or raw pass-through
//!     when disabled.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_CHUNKS_TO_SCAN: usize = 256;
const MAX_READ_FRAMES_BATCH: usize = 4096;

const WAV_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

const WAV_SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Parsed header metadata for an RF64 or BW64 WAVE file (supports `> 4 GiB` data payloads).
#[derive(Debug, Clone, PartialEq)]
pub struct Rf64WavMeta {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub is_float: bool,
    pub data_offset: u64,
    pub data_size: u64,
    pub total_frames: u64,
    pub duration_secs: f64,
    pub channel_mask: u32,
}

/// Fast non-failing container signature probe for `RF64` / `BW64` `WAVE` files.
pub fn is_rf64_or_bw64_wav(path: &Path) -> bool {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut hdr = [0u8; 12];
    match read_at_exact_or_eof(&mut file, 0, &mut hdr) {
        Ok(12) => (&hdr[0..4] == b"RF64" || &hdr[0..4] == b"BW64") && &hdr[8..12] == b"WAVE",
        _ => false,
    }
}

/// Probe metadata of an RF64 or BW64 WAV file using full 64-bit (`u64`) chunk arithmetic.
pub fn probe_rf64_wav_meta(path: &Path) -> Result<Rf64WavMeta, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed to open RF64/BW64 WAV '{}': {e}", path.display()))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("Failed to stat RF64/BW64 WAV '{}': {e}", path.display()))?
        .len();
    probe_rf64_wav_meta_from_file(&mut file, file_size, path)
}

fn probe_rf64_wav_meta_from_file(
    file: &mut File,
    file_size: u64,
    path: &Path,
) -> Result<Rf64WavMeta, String> {
    let mut hdr = [0u8; 12];
    if read_at_exact_or_eof(file, 0, &mut hdr).map_err(|e| e.to_string())? < 12 {
        return Err(format!(
            "RF64/BW64 WAV header too short (< 12 bytes): '{}'",
            path.display()
        ));
    }
    let is_rf64 = &hdr[0..4] == b"RF64";
    let is_bw64 = &hdr[0..4] == b"BW64";
    if (!is_rf64 && !is_bw64) || &hdr[8..12] != b"WAVE" {
        return Err(format!(
            "Not a valid RF64/BW64 WAVE file: '{}'",
            path.display()
        ));
    }

    let mut offset: u64 = 12;
    let mut ds64_data_size: Option<u64> = None;
    let mut ds64_sample_count: Option<u64> = None;
    let mut ds64_overrides: Vec<([u8; 4], u64)> = Vec::new();
    let mut fmt_parsed: Option<(bool, u16, u32, u16, u16, u32)> = None;
    let mut data_chunk: Option<(u64, u32)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_at_exact_or_eof(file, offset, &mut ck).map_err(|e| e.to_string())? < 8 {
            break;
        }
        let chunk_id: [u8; 4] = [ck[0], ck[1], ck[2], ck[3]];
        let raw_size = u32::from_le_bytes([ck[4], ck[5], ck[6], ck[7]]);
        let payload_offset = offset.saturating_add(8);

        let override_size = if raw_size == u32::MAX {
            ds64_overrides
                .iter()
                .find(|(id, _)| *id == chunk_id)
                .map(|(_, sz)| *sz)
        } else {
            None
        };

        if &chunk_id == b"ds64" && raw_size >= 24 {
            let mut ds64 = [0u8; 28];
            let want = (raw_size as usize).min(28);
            let got = read_at_exact_or_eof(file, payload_offset, &mut ds64[..want])
                .map_err(|e| e.to_string())?;
            if got >= 24 {
                ds64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
                ds64_sample_count = Some(u64::from_le_bytes([
                    ds64[16], ds64[17], ds64[18], ds64[19], ds64[20], ds64[21], ds64[22], ds64[23],
                ]));
            }
            if got >= 28 {
                let table_len =
                    u32::from_le_bytes([ds64[24], ds64[25], ds64[26], ds64[27]]) as usize;
                let max_entries = ((raw_size as usize).saturating_sub(28)) / 12;
                let entries = table_len.min(max_entries).min(64);
                let mut entry_off = payload_offset.saturating_add(28);
                for _ in 0..entries {
                    let mut ent = [0u8; 12];
                    if read_at_exact_or_eof(file, entry_off, &mut ent).map_err(|e| e.to_string())?
                        < 12
                    {
                        break;
                    }
                    let id = [ent[0], ent[1], ent[2], ent[3]];
                    let sz = u64::from_le_bytes([
                        ent[4], ent[5], ent[6], ent[7], ent[8], ent[9], ent[10], ent[11],
                    ]);
                    ds64_overrides.push((id, sz));
                    entry_off = entry_off.saturating_add(12);
                }
            }
        } else if &chunk_id == b"fmt " && raw_size >= 16 {
            let read_len = (override_size.unwrap_or(raw_size as u64)).min(40) as usize;
            let mut fmt_buf = [0u8; 40];
            let got = read_at_exact_or_eof(file, payload_offset, &mut fmt_buf[..read_len])
                .map_err(|e| e.to_string())?;
            if got >= 16 {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);
                let mut channel_mask: u32 = 0;

                let is_float_opt = match format_tag {
                    1 => Some(false),
                    3 => Some(true),
                    0xFFFE if got >= 40 => {
                        channel_mask = u32::from_le_bytes([
                            fmt_buf[20],
                            fmt_buf[21],
                            fmt_buf[22],
                            fmt_buf[23],
                        ]);
                        let sub = &fmt_buf[24..40];
                        if sub == WAV_SUBTYPE_PCM {
                            Some(false)
                        } else if sub == WAV_SUBTYPE_IEEE_FLOAT {
                            Some(true)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                if let Some(is_float) = is_float_opt {
                    let valid_depth = if is_float {
                        matches!(bits_per_sample, 32 | 64)
                    } else {
                        matches!(bits_per_sample, 16 | 24 | 32)
                    };
                    if valid_depth && channels > 0 && sample_rate > 0 {
                        let min_align = channels.saturating_mul(bits_per_sample / 8);
                        let effective_align = if block_align >= min_align && block_align > 0 {
                            block_align
                        } else {
                            min_align
                        };
                        if effective_align > 0 {
                            let resolved_bps =
                                if !is_float && channels > 0 && effective_align % channels == 0 {
                                    let container_bps = (effective_align / channels) * 8;
                                    if container_bps > bits_per_sample
                                        && matches!(container_bps, 16 | 24 | 32)
                                    {
                                        container_bps
                                    } else {
                                        bits_per_sample
                                    }
                                } else {
                                    bits_per_sample
                                };
                            fmt_parsed = Some((
                                is_float,
                                channels,
                                sample_rate,
                                resolved_bps,
                                effective_align,
                                channel_mask,
                            ));
                        }
                    }
                }
            }
        } else if &chunk_id == b"data" {
            data_chunk = Some((payload_offset, raw_size));
        }

        if fmt_parsed.is_some() && data_chunk.is_some() && ds64_data_size.is_some() {
            break;
        }

        let body_size = if &chunk_id == b"data" && raw_size == u32::MAX {
            ds64_data_size
                .filter(|&sz| sz > 0)
                .or(override_size.filter(|&sz| sz > 0))
                .unwrap_or_else(|| file_size.saturating_sub(payload_offset))
        } else {
            override_size.unwrap_or(raw_size as u64)
        };
        let padded = body_size.saturating_add(body_size & 1);
        let next_offset = payload_offset.saturating_add(padded);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (is_float, channels, sample_rate, bits_per_sample, block_align, channel_mask) = fmt_parsed
        .ok_or_else(|| {
            format!(
                "RF64/BW64 WAV missing supported PCM/IEEE-Float fmt chunk: '{}'",
                path.display()
            )
        })?;

    let (data_offset, raw_data_size) = data_chunk.ok_or_else(|| {
        format!(
            "RF64/BW64 WAV missing 'data' chunk: '{}'",
            path.display()
        )
    })?;

    let avail_bytes = file_size.saturating_sub(data_offset);
    let declared_size = if raw_data_size == u32::MAX {
        ds64_data_size
            .filter(|&sz| sz > 0)
            .or_else(|| {
                ds64_overrides
                    .iter()
                    .find(|(id, _)| id == b"data")
                    .map(|(_, sz)| *sz)
                    .filter(|&sz| sz > 0)
            })
            .unwrap_or(avail_bytes)
    } else {
        raw_data_size as u64
    };
    let data_size = declared_size.min(avail_bytes);

    let frames_from_bytes = data_size / (block_align as u64);
    let total_frames = match ds64_sample_count {
        Some(sc) if sc > 0 && sc <= frames_from_bytes => sc,
        _ => frames_from_bytes,
    };
    let duration_secs = (total_frames as f64) / (sample_rate as f64);

    Ok(Rf64WavMeta {
        sample_rate,
        channels,
        bits_per_sample,
        is_float,
        data_offset,
        data_size,
        total_frames,
        duration_secs,
        channel_mask,
    })
}

/// Bit-exact streaming decoder for `> 4 GiB` RF64 / BW64 WAV files.
///
/// Output channel layout:
/// - `1ch` Mono -> lossless dual-mono `[M, M]` (`2ch`, `0.0 dB`).
/// - `2ch` Stereo -> bit-exact `[L, R]` (`2ch`, `0.0 dB`).
/// - `> 2ch` with `channel_guard_enabled == true` -> `0.0 dB` Front L/R pass-through (`2ch`,
///   setting `channel_guard_triggered = true`).
/// - `> 2ch` with `channel_guard_enabled == false` -> raw multi-channel pass-through (`0.0 dB`).
pub struct Rf64PcmStream {
    file: File,
    meta: Rf64WavMeta,
    src_block_align: usize,
    output_channels: u16,
    channel_guard_triggered: bool,
    current_frame: u64,
    raw_buf: Vec<u8>,
    last_peaks_dbfs: (f32, f32),
}

impl Rf64PcmStream {
    /// Open an RF64 / BW64 WAV file for streaming PCM reads and byte-exact 64-bit seeking.
    pub fn open(path: &Path, channel_guard_enabled: bool) -> Result<Self, String> {
        let mut file = File::open(path)
            .map_err(|e| format!("Failed to open RF64/BW64 WAV '{}': {e}", path.display()))?;
        let file_size = file
            .metadata()
            .map_err(|e| format!("Failed to stat RF64/BW64 WAV '{}': {e}", path.display()))?
            .len();
        let meta = probe_rf64_wav_meta_from_file(&mut file, file_size, path)?;
        Self::from_file_and_meta(file, meta, channel_guard_enabled)
    }

    /// Open using an already-probed `Rf64WavMeta`.
    pub fn open_with_meta(
        path: &Path,
        meta: Rf64WavMeta,
        channel_guard_enabled: bool,
    ) -> Result<Self, String> {
        let file = File::open(path)
            .map_err(|e| format!("Failed to open RF64/BW64 WAV '{}': {e}", path.display()))?;
        Self::from_file_and_meta(file, meta, channel_guard_enabled)
    }

    fn from_file_and_meta(
        mut file: File,
        meta: Rf64WavMeta,
        channel_guard_enabled: bool,
    ) -> Result<Self, String> {
        let bytes_per_sample = (meta.bits_per_sample / 8) as usize;
        let valid_depth = if meta.is_float {
            matches!(meta.bits_per_sample, 32 | 64)
        } else {
            matches!(meta.bits_per_sample, 16 | 24 | 32)
        };
        if !valid_depth || bytes_per_sample == 0 {
            return Err(format!(
                "Unsupported RF64/BW64 bit depth: {}-bit (float={})",
                meta.bits_per_sample, meta.is_float
            ));
        }
        if meta.channels == 0 || meta.sample_rate == 0 {
            return Err("Invalid RF64/BW64 channel count or sample rate".to_string());
        }

        let src_block_align = (meta.channels as usize) * bytes_per_sample;
        file.seek(SeekFrom::Start(meta.data_offset))
            .map_err(|e| format!("Failed to seek RF64/BW64 data offset: {e}"))?;

        let (output_channels, channel_guard_triggered) = if meta.channels == 1 {
            // Lossless dual-mono [M, M] stereo so Android Direct HAL stays in stereo bypass.
            (2u16, false)
        } else if meta.channels > 2 && channel_guard_enabled {
            // 0.0 dB Front L/R pass-through (zero -3 dB / 0.7071 downmix scaling).
            (2u16, true)
        } else {
            (meta.channels, false)
        };

        Ok(Self {
            file,
            meta,
            src_block_align,
            output_channels,
            channel_guard_triggered,
            current_frame: 0,
            raw_buf: Vec::with_capacity(MAX_READ_FRAMES_BATCH * src_block_align.min(64)),
            last_peaks_dbfs: (-96.0, -96.0),
        })
    }

    pub fn meta(&self) -> &Rf64WavMeta {
        &self.meta
    }

    pub fn source_channels(&self) -> u16 {
        self.meta.channels
    }

    pub fn output_channels(&self) -> u16 {
        self.output_channels
    }

    pub fn channel_guard_triggered(&self) -> bool {
        self.channel_guard_triggered
    }

    pub fn current_frame(&self) -> u64 {
        self.current_frame
    }

    pub fn current_position_secs(&self) -> f64 {
        if self.meta.sample_rate == 0 {
            0.0
        } else {
            (self.current_frame as f64) / (self.meta.sample_rate as f64)
        }
    }

    pub fn is_eof(&self) -> bool {
        self.current_frame >= self.meta.total_frames
    }

    /// Read-only `(peak_l_dbfs, peak_r_dbfs)` observed from the last read batch.
    pub fn last_peaks_dbfs(&self) -> (f32, f32) {
        self.last_peaks_dbfs
    }

    /// Byte-exact 64-bit seek to `frame`, clamped to `[0, total_frames]`.
    pub fn seek_frame(&mut self, frame: u64) -> Result<u64, String> {
        let clamped = frame.min(self.meta.total_frames);
        let byte_off = clamped
            .checked_mul(self.src_block_align as u64)
            .and_then(|rel| self.meta.data_offset.checked_add(rel))
            .ok_or_else(|| "RF64/BW64 seek offset overflow".to_string())?;
        self.file
            .seek(SeekFrom::Start(byte_off))
            .map_err(|e| format!("RF64/BW64 seek failed: {e}"))?;
        self.current_frame = clamped;
        self.last_peaks_dbfs = (-96.0, -96.0);
        Ok(clamped)
    }

    /// Byte-exact 64-bit seek to `secs` seconds, returning actual landed position in seconds.
    pub fn seek_secs(&mut self, secs: f64) -> Result<f64, String> {
        let clamped = if secs.is_finite() && secs > 0.0 {
            secs.min(self.meta.duration_secs)
        } else {
            0.0
        };
        let target_frame = (clamped * (self.meta.sample_rate as f64)).round() as u64;
        let landed = self.seek_frame(target_frame)?;
        Ok((landed as f64) / (self.meta.sample_rate as f64))
    }

    /// Stream decoded frames as signed 32-bit LE PCM (`S32_LE`, 4 bytes/sample).
    pub fn read_s32_le_bytes(&mut self, out: &mut [u8]) -> Result<usize, String> {
        self.read_converted_bytes(out, Rf64OutEncoding::S32Le)
    }

    /// Stream decoded frames as packed 24-bit signed LE PCM (`S24_3LE`, 3 bytes/sample).
    pub fn read_s24_packed_le_bytes(&mut self, out: &mut [u8]) -> Result<usize, String> {
        self.read_converted_bytes(out, Rf64OutEncoding::S24PackedLe)
    }

    /// Stream decoded frames as signed 16-bit LE PCM (`S16_LE`, 2 bytes/sample).
    pub fn read_s16_le_bytes(&mut self, out: &mut [u8]) -> Result<usize, String> {
        self.read_converted_bytes(out, Rf64OutEncoding::S16Le)
    }

    /// Stream decoded frames as IEEE 32-bit float LE (`F32_LE`, 4 bytes/sample).
    pub fn read_f32_le_bytes(&mut self, out: &mut [u8]) -> Result<usize, String> {
        self.read_converted_bytes(out, Rf64OutEncoding::F32Le)
    }

    fn read_converted_bytes(
        &mut self,
        out: &mut [u8],
        out_enc: Rf64OutEncoding,
    ) -> Result<usize, String> {
        let out_ch = self.output_channels as usize;
        let src_ch = self.meta.channels as usize;
        let dst_bps = out_enc.bytes_per_sample();
        let out_frame_bytes = out_ch * dst_bps;
        if out_frame_bytes == 0 || out.len() < out_frame_bytes || self.is_eof() {
            return Ok(0);
        }

        let max_out_frames = out.len() / out_frame_bytes;
        let rem_frames = self.meta.total_frames.saturating_sub(self.current_frame);
        let want_frames = max_out_frames
            .min(rem_frames as usize)
            .min(MAX_READ_FRAMES_BATCH);
        if want_frames == 0 {
            return Ok(0);
        }

        let want_src_bytes = want_frames * self.src_block_align;
        self.raw_buf.resize(want_src_bytes, 0);
        let got_bytes = read_frames_exact_or_eof(
            &mut self.file,
            &mut self.raw_buf[..want_src_bytes],
            self.src_block_align,
        )?;
        let got_frames = got_bytes / self.src_block_align;
        if got_frames == 0 {
            self.current_frame = self.meta.total_frames;
            self.last_peaks_dbfs = (-96.0, -96.0);
            return Ok(0);
        }

        let src_bps = (self.meta.bits_per_sample / 8) as usize;
        let is_float = self.meta.is_float;
        let mut peak_l: f32 = 0.0;
        let mut peak_r: f32 = 0.0;
        let mut dst_off = 0usize;

        for f_idx in 0..got_frames {
            let src_frame_base = f_idx * self.src_block_align;
            for ch in 0..out_ch {
                // 1ch -> [M, M] lossless dual-mono; >2ch guard -> Front L/R (ch 0, 1) at 0.0 dB
                let s_idx = if src_ch == 1 { 0 } else { ch.min(src_ch - 1) };
                let s_off = src_frame_base + s_idx * src_bps;
                let s_bytes = &self.raw_buf[s_off..s_off + src_bps];

                match out_enc {
                    Rf64OutEncoding::F32Le => {
                        let v = decode_sample_to_f32(s_bytes, src_bps, is_float);
                        let amp = v.abs();
                        if ch == 0 && amp > peak_l {
                            peak_l = amp;
                        } else if ch == 1 && amp > peak_r {
                            peak_r = amp;
                        }
                        out[dst_off..dst_off + 4].copy_from_slice(&v.to_le_bytes());
                        dst_off += 4;
                    }
                    Rf64OutEncoding::S32Le => {
                        let s32 = decode_sample_to_s32(s_bytes, src_bps, is_float);
                        let amp = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                        if ch == 0 && amp > peak_l {
                            peak_l = amp;
                        } else if ch == 1 && amp > peak_r {
                            peak_r = amp;
                        }
                        out[dst_off..dst_off + 4].copy_from_slice(&s32.to_le_bytes());
                        dst_off += 4;
                    }
                    Rf64OutEncoding::S24PackedLe => {
                        let s32 = decode_sample_to_s32(s_bytes, src_bps, is_float);
                        let amp = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                        if ch == 0 && amp > peak_l {
                            peak_l = amp;
                        } else if ch == 1 && amp > peak_r {
                            peak_r = amp;
                        }
                        let b = s32.to_le_bytes();
                        out[dst_off] = b[1];
                        out[dst_off + 1] = b[2];
                        out[dst_off + 2] = b[3];
                        dst_off += 3;
                    }
                    Rf64OutEncoding::S16Le => {
                        let s32 = decode_sample_to_s32(s_bytes, src_bps, is_float);
                        let amp = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                        if ch == 0 && amp > peak_l {
                            peak_l = amp;
                        } else if ch == 1 && amp > peak_r {
                            peak_r = amp;
                        }
                        let s16 = (s32 >> 16) as i16;
                        out[dst_off..dst_off + 2].copy_from_slice(&s16.to_le_bytes());
                        dst_off += 2;
                    }
                }
            }
        }

        if out_ch == 1 {
            peak_r = peak_l;
        }
        self.last_peaks_dbfs = (linear_to_dbfs(peak_l), linear_to_dbfs(peak_r));
        self.current_frame = self.current_frame.saturating_add(got_frames as u64);
        Ok(dst_off)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rf64OutEncoding {
    S16Le,
    S24PackedLe,
    S32Le,
    F32Le,
}

impl Rf64OutEncoding {
    #[inline]
    const fn bytes_per_sample(self) -> usize {
        match self {
            Rf64OutEncoding::S16Le => 2,
            Rf64OutEncoding::S24PackedLe => 3,
            Rf64OutEncoding::S32Le | Rf64OutEncoding::F32Le => 4,
        }
    }
}

#[inline]
fn decode_sample_to_s32(bytes: &[u8], bps: usize, is_float: bool) -> i32 {
    if is_float {
        let v_f64 = match bps {
            4 => {
                let f = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if f.is_finite() { f as f64 } else { 0.0 }
            }
            8 => {
                let f = f64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]);
                if f.is_finite() { f } else { 0.0 }
            }
            _ => 0.0,
        };
        if v_f64 >= 1.0 {
            i32::MAX
        } else if v_f64 <= -1.0 {
            i32::MIN
        } else {
            (v_f64 * 2_147_483_648.0)
                .round()
                .clamp(i32::MIN as f64, i32::MAX as f64) as i32
        }
    } else {
        match bps {
            2 => (i16::from_le_bytes([bytes[0], bytes[1]]) as i32) << 16,
            3 => i32::from_le_bytes([0x00, bytes[0], bytes[1], bytes[2]]),
            4 => i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            _ => 0,
        }
    }
}

#[inline]
fn decode_sample_to_f32(bytes: &[u8], bps: usize, is_float: bool) -> f32 {
    if is_float {
        match bps {
            4 => {
                let f = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if f.is_finite() { f } else { 0.0 }
            }
            8 => {
                let f = f64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]);
                if f.is_finite() { f as f32 } else { 0.0 }
            }
            _ => 0.0,
        }
    } else {
        match bps {
            2 => (i16::from_le_bytes([bytes[0], bytes[1]]) as f32) / 32_768.0,
            3 => {
                let s32 = i32::from_le_bytes([0x00, bytes[0], bytes[1], bytes[2]]);
                (s32 as f64 / 2_147_483_648.0) as f32
            }
            4 => {
                let s32 = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                (s32 as f64 / 2_147_483_648.0) as f32
            }
            _ => 0.0,
        }
    }
}

#[inline]
fn linear_to_dbfs(amp: f32) -> f32 {
    if !amp.is_finite() || amp <= 0.0 {
        -96.0
    } else {
        (20.0 * amp.log10()).clamp(-96.0, 0.0)
    }
}

fn read_at_exact_or_eof(file: &mut File, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

fn read_frames_exact_or_eof(
    file: &mut File,
    buf: &mut [u8],
    frame_align: usize,
) -> Result<usize, String> {
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("RF64/BW64 read failed: {e}")),
        }
    }
    Ok((total / frame_align) * frame_align)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn build_rf64_bytes(
        fourcc: &[u8; 4],
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        is_float: bool,
        channel_mask: u32,
        data_payload: &[u8],
    ) -> Vec<u8> {
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let sample_count = (data_payload.len() / (block_align as usize)) as u64;
        let use_ext = channels > 2 || channel_mask != 0;
        let fmt_size: u32 = if use_ext { 40 } else { 16 };
        let ds64_size: u32 = 28;
        let total_riff_size = 4u64 + (8 + ds64_size as u64) + (8 + fmt_size as u64) + 8 + data_payload.len() as u64;

        let mut buf = Vec::with_capacity((total_riff_size + 8) as usize);
        buf.extend_from_slice(fourcc);
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(b"WAVE");

        // ds64 chunk
        buf.extend_from_slice(b"ds64");
        buf.extend_from_slice(&ds64_size.to_le_bytes());
        buf.extend_from_slice(&total_riff_size.to_le_bytes());
        buf.extend_from_slice(&(data_payload.len() as u64).to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // table length

        // fmt chunk
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&fmt_size.to_le_bytes());
        let tag: u16 = if use_ext {
            0xFFFE
        } else if is_float {
            3
        } else {
            1
        };
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        if use_ext {
            buf.extend_from_slice(&22u16.to_le_bytes());
            buf.extend_from_slice(&bits_per_sample.to_le_bytes());
            buf.extend_from_slice(&channel_mask.to_le_bytes());
            buf.extend_from_slice(if is_float {
                &WAV_SUBTYPE_IEEE_FLOAT
            } else {
                &WAV_SUBTYPE_PCM
            });
        }

        // data chunk with 0xFFFFFFFF sentinel size
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(data_payload);
        buf
    }

    #[test]
    fn rf64_24bit_stereo_probes_reads_and_seeks_byte_exact() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("master.rf64.wav");
        let frames: Vec<(i32, i32)> = vec![
            (0x11_22_33, -0x01_02_03),
            (0x40_00_00, 0x20_00_00),
            (-0x20_00_00, 0x10_00_00),
        ];
        let mut payload = Vec::new();
        for &(l, r) in &frames {
            payload.extend_from_slice(&l.to_le_bytes()[0..3]);
            payload.extend_from_slice(&r.to_le_bytes()[0..3]);
        }
        fs::write(
            &path,
            build_rf64_bytes(b"RF64", 192_000, 2, 24, false, 0, &payload),
        )
        .unwrap();

        assert!(is_rf64_or_bw64_wav(&path));
        let meta = probe_rf64_wav_meta(&path).unwrap();
        assert_eq!(meta.sample_rate, 192_000);
        assert_eq!(meta.channels, 2);
        assert_eq!(meta.bits_per_sample, 24);
        assert!(!meta.is_float);
        assert_eq!(meta.total_frames, 3);

        let mut stream = Rf64PcmStream::open(&path, true).unwrap();
        assert!(!stream.channel_guard_triggered());
        assert_eq!(stream.output_channels(), 2);

        let mut out = vec![0u8; 32];
        assert_eq!(stream.read_s32_le_bytes(&mut out).unwrap(), 24);
        for (i, &(l, r)) in frames.iter().enumerate() {
            let base = i * 8;
            assert_eq!(&out[base..base + 4], &(l << 8).to_le_bytes());
            assert_eq!(&out[base + 4..base + 8], &(r << 8).to_le_bytes());
        }

        // Byte-exact seek back to frame 2
        assert_eq!(stream.seek_frame(2).unwrap(), 2);
        assert_eq!(stream.read_s32_le_bytes(&mut out).unwrap(), 8);
        assert_eq!(&out[0..4], &((-0x20_00_00i32) << 8).to_le_bytes());
        assert_eq!(&out[4..8], &(0x10_00_00i32 << 8).to_le_bytes());
    }

    #[test]
    fn bw64_float32_mono_dual_mono_and_float64_multichannel_0db_guard() {
        let tmp = TempDir::new().unwrap();

        // 1) BW64 32f mono -> lossless dual-mono [M, M]
        let mono_path = tmp.path().join("mono_32f.wav");
        let mut mono_payload = Vec::new();
        for s in [0.5f32, -0.25f32] {
            mono_payload.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(
            &mono_path,
            build_rf64_bytes(b"BW64", 352_800, 1, 32, true, 0x04, &mono_payload),
        )
        .unwrap();

        assert!(is_rf64_or_bw64_wav(&mono_path));
        let mut mono = Rf64PcmStream::open(&mono_path, true).unwrap();
        assert_eq!(mono.source_channels(), 1);
        assert_eq!(mono.output_channels(), 2);
        assert!(!mono.channel_guard_triggered());
        let mut f32_out = vec![0u8; 32];
        assert_eq!(mono.read_f32_le_bytes(&mut f32_out).unwrap(), 16);
        assert_eq!(f32::from_le_bytes(f32_out[0..4].try_into().unwrap()), 0.5);
        assert_eq!(f32::from_le_bytes(f32_out[4..8].try_into().unwrap()), 0.5);
        assert_eq!(f32::from_le_bytes(f32_out[8..12].try_into().unwrap()), -0.25);
        assert_eq!(f32::from_le_bytes(f32_out[12..16].try_into().unwrap()), -0.25);

        // 2) RF64 64f 6ch (5.1) -> 0.0 dB Front L/R pass-through (zero -3 dB scaling!)
        let mc_path = tmp.path().join("surround_64f.wav");
        let mut mc_payload = Vec::new();
        let chs = [0.5f64, -0.5f64, 0.9f64, 0.8f64, 0.7f64, 0.6f64];
        for s in chs {
            mc_payload.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(
            &mc_path,
            build_rf64_bytes(b"RF64", 96_000, 6, 64, true, 0x3F, &mc_payload),
        )
        .unwrap();

        let mut mc = Rf64PcmStream::open(&mc_path, true).unwrap();
        assert_eq!(mc.source_channels(), 6);
        assert_eq!(mc.output_channels(), 2);
        assert!(mc.channel_guard_triggered());
        let mut s32_out = vec![0u8; 16];
        assert_eq!(mc.read_s32_le_bytes(&mut s32_out).unwrap(), 8);
        let l = i32::from_le_bytes(s32_out[0..4].try_into().unwrap());
        let r = i32::from_le_bytes(s32_out[4..8].try_into().unwrap());
        assert_eq!(l, 1_073_741_824); // exact 0.5 * 2^31 (0.0 dB, NOT 0.7071!)
        assert_eq!(r, -1_073_741_824);
    }
}
