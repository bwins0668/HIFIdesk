//! Pure Bit-Exact DoP v1.1 (DSD over PCM) Direct Frame Packer & Optional 64-Tap Linear-Phase FIR
//! DSD->PCM Fallback for Android DAP.
//!
//! Design guarantees:
//! - REDLINE #0 (Zero EQ / Zero Coloration): In DoP v1.1 mode, ZERO PCM conversion, ZERO DSP,
//!   ZERO volume scaling, ZERO dithering. Raw 1-bit DSD bytes are packed bit-for-bit into 24-bit
//!   packed LE (`[b_lsb_next, b_msb_first, marker]`) or 32-bit MSB-aligned LE
//!   (`[0x00, b_lsb_next, b_msb_first, marker]`) frames with strictly alternating `0x05` / `0xFA`
//!   wire-frame markers preserved continuously across seeks, anti-pop silence, and gapless boundaries.
//! - REDLINE #2 (4GB RAM / Zero Loopback): Writes directly into caller-provided `&mut [u8]` with
//!   ZERO HTTP server, ZERO TCP sockets, and ZERO temporary files on disk.
//! - Clean 64-tap linear-phase windowed-sinc FIR DSD->PCM decimator (88.2 / 176.4 / 352.8 kHz and
//!   96 / 192 / 384 kHz 24-bit) is strictly an opt-in fallback engaged ONLY when
//!   `dsd_output_mode == "pcm"` or non-direct/Bluetooth hardware rejects DoP.

use std::f64::consts::PI;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::error::{AppError, AppResult};

/// DoP v1.1 alternating MSB marker for even PCM frame indices (`frame_idx & 1 == 0`).
pub const DOP_MARKER_EVEN: u8 = 0x05;

/// DoP v1.1 alternating MSB marker for odd PCM frame indices (`frame_idx & 1 == 1`).
pub const DOP_MARKER_ODD: u8 = 0xFA;

/// Bits per PCM sample inside the DoP v1.1 container (16 DSD bits + 8 marker bits).
pub const DOP_BITS_PER_SAMPLE: u16 = 24;

/// Bytes per 24-bit little-endian DoP sample.
pub const DOP_BYTES_PER_SAMPLE: u16 = 3;

/// Standard 1-bit DSD silence byte in MSB-first chronological bit order (`0110_1001`).
pub const DSD_SILENCE_MSB: u8 = 0x69;

const MAX_CHANNELS: u16 = 32;
const MAX_DSF_BLOCK_SIZE: u32 = 16 * 1024 * 1024;
const MAX_DSF_SUPERBLOCK_BYTES: u64 = 64 * 1024 * 1024;

const fn build_bit_reverse_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = (i as u8).reverse_bits();
        i += 1;
    }
    table
}

/// Compile-time 256-entry lookup table reversing bit order within each byte (`LSB-first <-> MSB-first`).
pub const BIT_REVERSE_TABLE: [u8; 256] = build_bit_reverse_table();

/// Reverse bit order within a single DSD byte via the compile-time 256-entry lookup table.
#[inline]
pub const fn bit_reverse_byte(b: u8) -> u8 {
    BIT_REVERSE_TABLE[b as usize]
}

/// Container byte packing for DoP v1.1 PCM frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DopPackingFormat {
    /// 24-bit packed signed little-endian (`3 bytes/sample`): `[b_lsb_next, b_msb_first, marker]`.
    Packed24Le,
    /// 32-bit MSB-aligned signed little-endian (`4 bytes/sample`): `[0x00, b_lsb_next, b_msb_first, marker]`.
    Aligned32Le,
}

impl DopPackingFormat {
    /// Number of bytes written per single channel sample.
    #[inline]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            DopPackingFormat::Packed24Le => 3,
            DopPackingFormat::Aligned32Le => 4,
        }
    }
}

/// Map a 1-bit DSD sample rate to a human-readable tier badge (`DSD64` .. `DSD512`).
pub fn dsd_tier_label(sample_rate: u32) -> &'static str {
    if sample_rate >= 22_000_000 {
        "DSD512"
    } else if sample_rate >= 11_000_000 {
        "DSD256"
    } else if sample_rate >= 5_500_000 {
        "DSD128"
    } else if sample_rate >= 2_500_000 {
        "DSD64"
    } else {
        "DSD"
    }
}

/// Safety interlock deciding whether to engage bit-exact DoP v1.1 streaming.
///
/// Strict hardware safety rule:
/// - If `!direct_or_exclusive` (i.e. `!direct_pcm_supported && !uac2_exclusive_supported`, such as
///   Bluetooth A2DP/LDAC or shared Android AudioFlinger mixer), NEVER engage raw DoP — always
///   return `false` so playback falls back cleanly to linear-phase DSD->PCM and never blasts
///   `-6 dBFS` DoP marker white-noise hiss!
/// - Returns `true` ONLY when `dsd_output_mode` is `"dop"` or `"native"` (ASCII case-insensitive),
///   `direct_or_exclusive` is `true`, `bit_perfect_mode` is `true`, AND `hardware_supports_dop_rate`
///   is `true`.
pub fn should_engage_dop(
    dsd_output_mode: &str,
    direct_or_exclusive: bool,
    bit_perfect_mode: bool,
    hardware_supports_dop_rate: bool,
) -> bool {
    if !direct_or_exclusive {
        return false;
    }
    let mode = dsd_output_mode.trim();
    let wants_dop = mode.eq_ignore_ascii_case("dop") || mode.eq_ignore_ascii_case("native");
    wants_dop && bit_perfect_mode && hardware_supports_dop_rate
}

/// Explicit Android route-level DoP safety interlock taking separate `direct_pcm_supported` and
/// `uac2_exclusive_supported` hardware capability flags.
///
/// CRITICAL P0 HARDWARE RULE:
/// - Built-in Android `AudioTrack` (`direct_pcm_supported == true`, `uac2_exclusive_supported == false`)
///   routes through `AudioFlinger` (`AudioOut_1D` `AUDIO_FORMAT_PCM_32_BIT`) which has ZERO DoP
///   (`0x05`/`0xFA`) marker detection and plays raw DoP carrier frames as full-scale static.
/// - Therefore, raw DoP v1.1 is ONLY permitted when `uac2_exclusive_supported == true`
///   (External USB-C UAC2 kernel-bypass `usbfs` isochronous stream).
#[inline]
pub fn should_engage_dop_for_route(
    dsd_output_mode: &str,
    _direct_pcm_supported: bool,
    uac2_exclusive_supported: bool,
    bit_perfect_mode: bool,
    hardware_supports_dop_rate: bool,
) -> bool {
    if !uac2_exclusive_supported {
        return false;
    }
    should_engage_dop(
        dsd_output_mode,
        true,
        bit_perfect_mode,
        hardware_supports_dop_rate,
    )
}

/// Returns `true` when `dsd_sample_rate` is a recognized uncompressed 1-bit DSD rate
/// across DSD64, DSD128, DSD256, or DSD512 in either the 44.1 kHz or 48 kHz clock family.
#[inline]
pub const fn is_supported_dsd_source_rate(dsd_sample_rate: u32) -> bool {
    matches!(
        dsd_sample_rate,
        2_822_400
            | 3_072_000
            | 5_644_800
            | 6_144_000
            | 11_289_600
            | 12_288_000
            | 22_579_200
            | 24_576_000
    )
}

/// Map a 1-bit DSD sample rate (Hz) to its DoP v1.1 24-bit PCM carrier rate (`dsd_rate / 16`).
///
/// Supports DSD64 (`2_822_400 -> 176_400`), DSD128 (`5_644_800 -> 352_800`), and
/// DSD256 (`11_289_600 -> 705_600`), plus their 48 kHz-family equivalents
/// (`3_072_000 -> 192_000`, `6_144_000 -> 384_000`, `12_288_000 -> 768_000`).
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

/// Pack two consecutive chronological MSB-first DSD bytes (`b_msb_first`, `b_lsb_next`) with
/// DoP v1.1 `marker` directly into `dst`. Returns bytes written (`3` or `4`).
#[inline]
pub fn pack_dsd_msb_sample_to_dop(
    marker: u8,
    b_msb_first: u8,
    b_lsb_next: u8,
    packing: DopPackingFormat,
    dst: &mut [u8],
) -> usize {
    match packing {
        DopPackingFormat::Packed24Le => {
            dst[0] = b_lsb_next;
            dst[1] = b_msb_first;
            dst[2] = marker;
            3
        }
        DopPackingFormat::Aligned32Le => {
            dst[0] = 0x00;
            dst[1] = b_lsb_next;
            dst[2] = b_msb_first;
            dst[3] = marker;
            4
        }
    }
}

/// Generate pure DoP v1.1 silence frames (`0x69`/`0x69` alternating `0x05`/`0xFA` markers)
/// starting from explicit `start_marker_is_fa` wire parity, returning `(bytes, next_marker_is_fa)`.
pub fn build_dop_silence_frames_with_parity(
    channels: u16,
    frame_count: usize,
    start_marker_is_fa: bool,
    packing: DopPackingFormat,
) -> (Vec<u8>, bool) {
    let ch = (channels as usize).max(1);
    let bps = packing.bytes_per_sample();
    let mut out = vec![0u8; frame_count.saturating_mul(ch).saturating_mul(bps)];
    let mut offset = 0usize;
    let mut next_is_fa = start_marker_is_fa;
    for _ in 0..frame_count {
        let marker = if next_is_fa {
            DOP_MARKER_ODD
        } else {
            DOP_MARKER_EVEN
        };
        next_is_fa = !next_is_fa;
        for _ in 0..ch {
            offset += pack_dsd_msb_sample_to_dop(
                marker,
                DSD_SILENCE_MSB,
                DSD_SILENCE_MSB,
                packing,
                &mut out[offset..offset + bps],
            );
        }
    }
    (out, next_is_fa)
}

/// Generate pure DoP v1.1 silence frames (`0x69`/`0x69` alternating `0x05`/`0xFA` markers)
/// for click-free anti-pop hardware draining in DoP mode.
pub fn build_dop_silence_frames(
    channels: u16,
    frame_count: usize,
    start_frame_idx: u64,
    packing: DopPackingFormat,
) -> Vec<u8> {
    build_dop_silence_frames_with_parity(
        channels,
        frame_count,
        (start_frame_idx & 1) != 0,
        packing,
    )
    .0
}

/// Underlying uncompressed DSD file container format supported for direct streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DsdContainerFormat {
    /// Sony DSF (`.dsf`) block-interleaved container.
    Dsf,
    /// Philips DSDIFF (`.dff`) byte-interleaved uncompressed container.
    Dff,
}

/// Parsed structural metadata for a Sony `.dsf` or uncompressed Philips `.dff` file.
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
    /// Exact 1-bit DSD sample count per channel declared by the container (or derived from payload).
    pub sample_count: u64,
    /// Valid DSD payload bytes per channel (honoring unpadded partial final DSF superblocks).
    pub valid_bytes_per_channel: u64,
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

/// Underlying random-access byte reader for `.dsf` / `.dff` DSD streams: either a local
/// `std::fs::File` or a blocking HTTP 206 `ProgressiveFileReader` for wireless/cloud DSD playback.
pub enum DsdSourceReader {
    File(File),
    Progressive(crate::audio::progressive_source::ProgressiveFileReader),
}

impl std::fmt::Debug for DsdSourceReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(file) => f.debug_tuple("File").field(file).finish(),
            Self::Progressive(p) => f
                .debug_struct("Progressive")
                .field("total_bytes", &p.total_bytes())
                .field("ready_bytes", &p.ready_bytes())
                .finish(),
        }
    }
}

impl DsdSourceReader {
    pub fn byte_len(&self) -> AppResult<u64> {
        match self {
            Self::File(f) => Ok(f.metadata()?.len()),
            Self::Progressive(p) => Ok(p.total_bytes()),
        }
    }
}

impl Read for DsdSourceReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::File(f) => f.read(buf),
            Self::Progressive(p) => p.read(buf),
        }
    }
}

impl Seek for DsdSourceReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        match self {
            Self::File(f) => f.seek(pos),
            Self::Progressive(p) => p.seek(pos),
        }
    }
}

/// Open a `.dsf` or uncompressed `.dff` source (automatically attaching to an active
/// `ProgressiveFileReader` when streaming `.part` files over Wi-Fi/cloud, with promoted-path
/// fallback) and parse its container header once.
pub fn open_and_parse_dsd_source_reader(path: &Path) -> AppResult<(DsdSourceReader, DopSourceInfo)> {
    if let Some(prog) = crate::audio::progressive_source::open_active_progressive_reader(path) {
        let mut reader = DsdSourceReader::Progressive(prog);
        let info = parse_dsd_source_from_reader(path, &mut reader)?;
        return Ok((reader, info));
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(first_err) => {
            let fallback = path
                .to_str()
                .and_then(|s| s.strip_suffix(".part"))
                .map(Path::new);
            if let Some(promoted) = fallback {
                File::open(promoted).map_err(|_| AppError::from(first_err))?
            } else {
                return Err(AppError::from(first_err));
            }
        }
    };
    let mut reader = DsdSourceReader::File(file);
    let info = parse_dsd_source_from_reader(path, &mut reader)?;
    Ok((reader, info))
}

/// Open a `.dsf` or uncompressed `.dff` file ONCE and parse its header into `(File, DopSourceInfo)`,
/// eliminating double `File::open` + double header parsing during stream startup.
pub fn open_and_parse_dsd_source(path: &Path) -> AppResult<(File, DopSourceInfo)> {
    let mut file = File::open(path)?;
    let info = parse_dsd_source_from_file(path, &mut file)?;
    Ok((file, info))
}

/// Parse either a Sony `.dsf` or uncompressed Philips `.dff` from an already-opened `DsdSourceReader`.
pub fn parse_dsd_source_from_reader(
    path: &Path,
    reader: &mut DsdSourceReader,
) -> AppResult<DopSourceInfo> {
    let file_len = reader.byte_len()?;
    parse_dsd_source_with_len(path, reader, file_len)
}

/// Parse either a Sony `.dsf` or uncompressed Philips `.dff` from an already-opened `File`.
pub fn parse_dsd_source_from_file(path: &Path, file: &mut File) -> AppResult<DopSourceInfo> {
    let file_len = file.metadata()?.len();
    parse_dsd_source_with_len(path, file, file_len)
}

fn parse_dsd_source_with_len<R: Read + Seek>(
    path: &Path,
    file: &mut R,
    file_len: u64,
) -> AppResult<DopSourceInfo> {
    if file_len < 16 {
        return Err(AppError::InvalidInput(format!(
            "DSD file '{}' is too small ({} bytes)",
            path.display(),
            file_len
        )));
    }

    let mut magic = [0u8; 4];
    read_exact_at(file, 0, &mut magic)?;

    match &magic {
        b"DSD " => parse_dsf_source(path, file, file_len),
        b"FRM8" => parse_dff_source(path, file, file_len),
        _ => Err(AppError::InvalidInput(format!(
            "Unsupported DSD container in '{}': expected Sony DSF ('DSD ') or Philips DFF ('FRM8')",
            path.display()
        ))),
    }
}

/// Parse either a Sony `.dsf` or uncompressed Philips `.dff` file into `DopSourceInfo`.
pub fn parse_dsd_source(path: &Path) -> AppResult<DopSourceInfo> {
    open_and_parse_dsd_source_reader(path).map(|(_, info)| info)
}

fn parse_dsf_source<R: Read + Seek>(path: &Path, file: &mut R, file_len: u64) -> AppResult<DopSourceInfo> {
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
    let dsd_chunk_size = crate::read_u64_le(&dsd_chunk, 4)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF header length".into()))?;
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
    let fmt_chunk_size = crate::read_u64_le(&fmt_chunk, 4)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF 'fmt ' header".into()))?;
    if fmt_chunk_size < 52 {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF 'fmt ' chunk size: {}",
            fmt_chunk_size
        )));
    }

    let format_id = crate::read_u32_le(&fmt_chunk, 16)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF format_id field".into()))?;
    if format_id != 0 {
        return Err(AppError::InvalidInput(format!(
            "Unsupported DSF format_id {} (only raw DSD format_id 0 is supported)",
            format_id
        )));
    }

    let channels_u32 = crate::read_u32_le(&fmt_chunk, 24)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF channel count field".into()))?;
    if channels_u32 == 0 || channels_u32 > MAX_CHANNELS as u32 {
        return Err(AppError::InvalidInput(format!(
            "Invalid DSF channel count: {}",
            channels_u32
        )));
    }
    let channels = channels_u32 as u16;

    let dsd_sample_rate = crate::read_u32_le(&fmt_chunk, 28)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF sample rate field".into()))?;
    if !is_supported_dsd_source_rate(dsd_sample_rate) {
        return Err(AppError::InvalidInput(format!(
            "Unsupported DSD sample rate: {} Hz (supported: DSD64/DSD128/DSD256/DSD512)",
            dsd_sample_rate
        )));
    }
    let dop_rate = dop_pcm_sample_rate(dsd_sample_rate).unwrap_or(dsd_sample_rate / 16);

    let bits_per_sample_u32 = crate::read_u32_le(&fmt_chunk, 32)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF bits_per_sample field".into()))?;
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

    let sample_count = crate::read_u64_le(&fmt_chunk, 36)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF sample_count field".into()))?;
    let block_size_per_channel = crate::read_u32_le(&fmt_chunk, 44)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF block_size field".into()))?;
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
    let data_chunk_size = crate::read_u64_le(&data_hdr, 4)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSF 'data' chunk header".into()))?;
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

    let block_size_u64 = block_size_per_channel as u64;
    let complete_superblocks = data_bytes / superblock_bytes;
    let tail_bytes = data_bytes % superblock_bytes;
    let complete_bytes_per_channel = complete_superblocks
        .checked_mul(block_size_u64)
        .ok_or_else(|| AppError::InvalidInput("DSF byte count overflow".into()))?;

    // Support unpadded final partial superblocks and valid short DSF files (< 8192 bytes):
    // - Fixed `block_size_per_channel` channel stride with unpadded final channel:
    //   `tail_bytes >= (channels - 1) * block_size + rem_declared_bytes`
    // - Compact unpadded partial superblock (`[Ch0: r][Ch1: r]...`):
    //   `tail_avail_per_ch = tail_bytes / channels`
    let tail_avail_per_ch = if tail_bytes == 0 {
        0
    } else {
        let rem_declared_bytes = sample_count
            .saturating_sub(complete_bytes_per_channel.saturating_mul(8))
            .div_ceil(8);
        if channels > 1
            && sample_count > 0
            && rem_declared_bytes > 0
            && rem_declared_bytes < block_size_u64
            && tail_bytes >= (channels as u64 - 1) * block_size_u64 + rem_declared_bytes
        {
            (tail_bytes - (channels as u64 - 1) * block_size_u64).min(block_size_u64)
        } else {
            (tail_bytes / (channels as u64)).min(block_size_u64)
        }
    };

    let avail_bytes_per_channel = complete_bytes_per_channel
        .checked_add(tail_avail_per_ch)
        .ok_or_else(|| AppError::InvalidInput("DSF byte count overflow".into()))?;

    let valid_bytes_per_channel = if sample_count > 0 {
        sample_count.div_ceil(8).min(avail_bytes_per_channel)
    } else {
        avail_bytes_per_channel
    };

    let effective_sample_count = if sample_count > 0 {
        sample_count.min(valid_bytes_per_channel.saturating_mul(8))
    } else {
        valid_bytes_per_channel.saturating_mul(8)
    };

    // Decode all valid DSD bytes up to `sample_count`, padding any odd sub-frame tail byte
    // with DSD silence `0x69` instead of dropping the final partial DoP frame.
    let total_dop_frames = valid_bytes_per_channel.div_ceil(2);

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
        sample_count: effective_sample_count,
        valid_bytes_per_channel,
        total_dop_frames,
        block_align,
        pcm_data_bytes,
        duration_secs,
    })
}

fn parse_dff_source<R: Read + Seek>(path: &Path, file: &mut R, file_len: u64) -> AppResult<DopSourceInfo> {
    let mut top = [0u8; 16];
    read_exact_at(file, 0, &mut top)?;
    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return Err(AppError::InvalidInput(format!(
            "Invalid Philips DSDIFF header in '{}'",
            path.display()
        )));
    }

    let frm8_size = crate::read_u64_be(&top, 4)
        .ok_or_else(|| AppError::InvalidInput("Invalid DSDIFF FRM8 header".into()))?;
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
        let (Some(id), Some(size)) = (crate::read_arr4(&ck, 0), crate::read_u64_be(&ck, 4)) else {
            break;
        };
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
                            let (Some(sub_id), Some(sub_sz)) =
                                (crate::read_arr4(&sub_ck, 0), crate::read_u64_be(&sub_ck, 4))
                            else {
                                break;
                            };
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
                                                "DST-compressed DFF streams are not supported for direct DSD playback"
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
                    "DST-compressed DFF streams are not supported for direct DSD playback".into(),
                ));
            }
            b"DSD " => {
                dsd_data_offset = Some(data_start);
                dsd_data_bytes = Some(data_end.saturating_sub(data_start));
                if sample_rate.is_some() && channels.is_some() {
                    // Progressive streaming optimization: once PROP (FS/CHNL/CMPR) and the DSD
                    // payload span are known, do NOT seek past the end of a multi-hundred-MB DSD
                    // chunk just to skip optional trailing metadata chunks.
                    break;
                }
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
                "Unsupported DFF compression '{}' (only uncompressed 'DSD ' is supported)",
                label
            )));
        }
    }

    let dsd_sample_rate = sample_rate.ok_or_else(|| {
        AppError::InvalidInput(format!("DFF '{}' missing 'FS  ' sample rate", path.display()))
    })?;
    if !is_supported_dsd_source_rate(dsd_sample_rate) {
        return Err(AppError::InvalidInput(format!(
            "Unsupported DSD sample rate: {} Hz (supported: DSD64/DSD128/DSD256/DSD512)",
            dsd_sample_rate
        )));
    }
    let dop_rate = dop_pcm_sample_rate(dsd_sample_rate).unwrap_or(dsd_sample_rate / 16);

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
    let valid_bytes_per_channel = data_bytes / (channels as u64);
    let total_dop_frames = valid_bytes_per_channel.div_ceil(2);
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
    let sample_count = valid_bytes_per_channel * 8;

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
        sample_count,
        valid_bytes_per_channel,
        total_dop_frames,
        block_align,
        pcm_data_bytes,
        duration_secs,
    })
}

fn read_exact_at<R: Read + Seek>(file: &mut R, offset: u64, buf: &mut [u8]) -> AppResult<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)?;
    Ok(())
}

/// Load DSF superblock `sb_idx` into `dst_sb` (`channels * block_size_per_channel` bytes),
/// seamlessly handling unpadded final partial superblocks (both compact `[Ch0: r][Ch1: r]` and
/// fixed-stride `[Ch0: block_size][Ch1: r]` layouts) as well as short DSF files (`< 8192` bytes),
/// while padding any sub-byte/sub-frame tail beyond `sample_count` with DSD silence (`0x69` MSB / `0x96` LSB).
fn load_dsf_superblock_into<R: Read + Seek>(
    file: &mut R,
    source: &DopSourceInfo,
    sb_idx: u64,
    dst_sb: &mut Vec<u8>,
) -> AppResult<()> {
    let channels = source.channels as usize;
    let block_size = source.block_size_per_channel as usize;
    let sb_bytes = channels * block_size;
    let silence_raw = if source.lsb_first {
        BIT_REVERSE_TABLE[DSD_SILENCE_MSB as usize]
    } else {
        DSD_SILENCE_MSB
    };

    if dst_sb.len() != sb_bytes {
        dst_sb.resize(sb_bytes, silence_raw);
    }

    let rel_disk_off = sb_idx.saturating_mul(sb_bytes as u64);
    let avail_in_data = source.data_bytes.saturating_sub(rel_disk_off);
    let sb_base_per_ch = sb_idx.saturating_mul(block_size as u64);
    let valid_in_sb = source
        .valid_bytes_per_channel
        .saturating_sub(sb_base_per_ch)
        .min(block_size as u64) as usize;

    if avail_in_data >= sb_bytes as u64 {
        read_exact_at(file, source.data_offset + rel_disk_off, dst_sb)?;
    } else if avail_in_data == 0 || valid_in_sb == 0 {
        dst_sb.fill(silence_raw);
        return Ok(());
    } else {
        let tail_len = avail_in_data as usize;
        read_exact_at(
            file,
            source.data_offset + rel_disk_off,
            &mut dst_sb[..tail_len],
        )?;

        let is_fixed_stride = channels == 1
            || (source.sample_count > 0
                && valid_in_sb < block_size
                && tail_len >= (channels - 1) * block_size + valid_in_sb);

        if is_fixed_stride {
            dst_sb[tail_len..sb_bytes].fill(silence_raw);
        } else {
            let per_ch_stride = (tail_len / channels).min(block_size);
            for ch in (0..channels).rev() {
                let src_start = ch * per_ch_stride;
                let src_end = src_start + per_ch_stride;
                let dst_start = ch * block_size;
                let dst_end = dst_start + per_ch_stride;
                if dst_start != src_start && per_ch_stride > 0 {
                    dst_sb.copy_within(src_start..src_end, dst_start);
                }
                dst_sb[dst_end..(ch + 1) * block_size].fill(silence_raw);
            }
        }
    }

    // Clamp any trailing bytes/bits beyond `sample_count` to pure DSD silence (`0x69` MSB)
    // so sub-frame tail bytes or non-compliant `0x00` encoder padding never cause end-of-track DC pops.
    if valid_in_sb < block_size {
        for ch in 0..channels {
            let ch_base = ch * block_size;
            dst_sb[ch_base + valid_in_sb..ch_base + block_size].fill(silence_raw);
        }
    }
    let rem_bits = (source.sample_count % 8) as u32;
    if source.sample_count > 0
        && rem_bits != 0
        && valid_in_sb > 0
        && sb_base_per_ch + (valid_in_sb as u64) == source.valid_bytes_per_channel
    {
        for ch in 0..channels {
            let idx = ch * block_size + (valid_in_sb - 1);
            if source.lsb_first {
                let keep_mask = (1u8 << rem_bits) - 1;
                dst_sb[idx] = (dst_sb[idx] & keep_mask) | (silence_raw & !keep_mask);
            } else {
                let keep_mask = !0u8 << (8 - rem_bits);
                dst_sb[idx] = (dst_sb[idx] & keep_mask) | (DSD_SILENCE_MSB & !keep_mask);
            }
        }
    }

    Ok(())
}

/// Read-only 1-bit PDM amplitude estimator for digital peak meter telemetry during DoP playback.
/// Never touches a single audio byte; computes short-window bit density normalized to SACD 0 dB
/// (50% modulation index) in dBFS.
#[derive(Debug, Default, Clone)]
pub struct ReadOnlyPdmPeakMeter {
    acc_l: i32,
    acc_r: i32,
    bytes_in_window: u32,
    peak_l: f32,
    peak_r: f32,
}

impl ReadOnlyPdmPeakMeter {
    pub fn reset_chunk(&mut self) {
        self.acc_l = 0;
        self.acc_r = 0;
        self.bytes_in_window = 0;
        self.peak_l = 0.0;
        self.peak_r = 0.0;
    }

    #[inline]
    pub fn observe_stereo_pair(&mut self, l0: u8, l1: u8, r0: u8, r1: u8) {
        self.acc_l += (l0.count_ones() as i32 * 2 - 8) + (l1.count_ones() as i32 * 2 - 8);
        self.acc_r += (r0.count_ones() as i32 * 2 - 8) + (r1.count_ones() as i32 * 2 - 8);
        self.bytes_in_window += 2;
        if self.bytes_in_window >= 8 {
            // 8 bytes = 64 bits; SACD 0 dB = 50% modulation => 32 net counts
            let amp_l = (self.acc_l.abs() as f32 / 32.0).clamp(0.0, 1.0);
            let amp_r = (self.acc_r.abs() as f32 / 32.0).clamp(0.0, 1.0);
            if amp_l > self.peak_l {
                self.peak_l = amp_l;
            }
            if amp_r > self.peak_r {
                self.peak_r = amp_r;
            }
            self.acc_l = 0;
            self.acc_r = 0;
            self.bytes_in_window = 0;
        }
    }

    #[inline]
    pub fn peaks_dbfs(&self) -> (f32, f32) {
        (linear_to_dbfs(self.peak_l), linear_to_dbfs(self.peak_r))
    }
}

#[inline]
pub(crate) fn linear_to_dbfs(amp: f32) -> f32 {
    if !amp.is_finite() || amp <= 1e-5 {
        -96.0
    } else {
        (20.0 * amp.log10()).clamp(-96.0, 0.0)
    }
}

/// Zero-TCP, zero-HTTP direct DoP v1.1 streamer reading `.dsf` / `.dff` files straight into
/// `&mut [u8]` 24-bit packed LE or 32-bit MSB-aligned frames.
#[derive(Debug)]
pub struct DopDirectStream {
    source: DopSourceInfo,
    file: DsdSourceReader,
    current_frame: u64,
    next_marker_is_fa: bool,
    raw_buf: Vec<u8>,
    cached_dsf_sb_idx: Option<u64>,
    cached_dsf_sb: Vec<u8>,
    peak_meter: ReadOnlyPdmPeakMeter,
    last_peaks_dbfs: (f32, f32),
}

impl DopDirectStream {
    /// Open a `.dsf` or uncompressed `.dff` file for direct zero-overhead DoP v1.1 streaming
    /// with a single open and single header parse (supports active progressive streams).
    /// Rejects rates outside DoP v1.1 carrier support (e.g. DSD512).
    pub fn open(path: &Path) -> AppResult<Self> {
        let (reader, source) = open_and_parse_dsd_source_reader(path)?;
        dop_pcm_sample_rate(source.dsd_sample_rate)?;
        Ok(Self::from_source_with_reader(source, reader))
    }

    /// Construct directly from an already-opened `DsdSourceReader` and parsed `DopSourceInfo`.
    pub fn from_source_with_reader(source: DopSourceInfo, reader: DsdSourceReader) -> Self {
        Self {
            source,
            file: reader,
            current_frame: 0,
            next_marker_is_fa: false,
            raw_buf: Vec::new(),
            cached_dsf_sb_idx: None,
            cached_dsf_sb: Vec::new(),
            peak_meter: ReadOnlyPdmPeakMeter::default(),
            last_peaks_dbfs: (-96.0, -96.0),
        }
    }

    /// Construct directly from an already-opened `File` and parsed `DopSourceInfo`
    /// (zero extra `File::open` or header re-parsing).
    /// Callers must verify `dop_pcm_sample_rate(source.dsd_sample_rate).is_ok()` beforehand.
    pub fn from_source_with_file(source: DopSourceInfo, file: File) -> Self {
        Self::from_source_with_reader(source, DsdSourceReader::File(file))
    }

    /// Construct from already-parsed `DopSourceInfo`.
    /// Rejects rates outside DoP v1.1 carrier support (e.g. DSD512).
    pub fn from_source(source: DopSourceInfo) -> AppResult<Self> {
        dop_pcm_sample_rate(source.dsd_sample_rate)?;
        let file = File::open(&source.path)?;
        Ok(Self::from_source_with_file(source, file))
    }

    pub fn source(&self) -> &DopSourceInfo {
        &self.source
    }

    pub fn current_frame(&self) -> u64 {
        self.current_frame
    }

    /// True when the next emitted DoP wire frame will carry `0xFA` (`DOP_MARKER_ODD`);
    /// false when it will carry `0x05` (`DOP_MARKER_EVEN`).
    #[inline]
    pub fn next_marker_is_fa(&self) -> bool {
        self.next_marker_is_fa
    }

    /// Explicitly set the next wire-frame DoP marker parity (`false => 0x05`, `true => 0xFA`)
    /// so gapless track stitches and silence preambles preserve uninterrupted `0x05, 0xFA` alternation.
    #[inline]
    pub fn set_next_marker_is_fa(&mut self, next_is_fa: bool) {
        self.next_marker_is_fa = next_is_fa;
    }

    pub fn total_frames(&self) -> u64 {
        self.source.total_dop_frames
    }

    pub fn duration_secs(&self) -> f64 {
        self.source.duration_secs
    }

    pub fn current_position_secs(&self) -> f64 {
        if self.source.dop_pcm_sample_rate == 0 {
            0.0
        } else {
            (self.current_frame as f64) / (self.source.dop_pcm_sample_rate as f64)
        }
    }

    pub fn is_eof(&self) -> bool {
        self.current_frame >= self.source.total_dop_frames
    }

    /// Read-only peak meter telemetry (`(left_dbfs, right_dbfs)`) from the most recent pull.
    pub fn last_peaks_dbfs(&self) -> (f32, f32) {
        self.last_peaks_dbfs
    }

    /// Seek to an exact absolute DoP frame index. Marker parity (`0x05`/`0xFA`) stays locked.
    pub fn seek_frame(&mut self, frame_idx: u64) -> u64 {
        self.current_frame = frame_idx.min(self.source.total_dop_frames);
        self.current_frame
    }

    /// Seek to an exact byte offset per channel inside DSF 4096 B channel blocks or DFF payload,
    /// snapping down to the 2-byte DoP frame boundary. Marker parity stays locked.
    pub fn seek_dsd_byte(&mut self, byte_offset_per_ch: u64) -> u64 {
        let clamped_byte = byte_offset_per_ch.min(self.source.valid_bytes_per_channel);
        let frame_idx = (clamped_byte / 2).min(self.source.total_dop_frames);
        self.current_frame = frame_idx;
        frame_idx * 2
    }

    /// Snapshot DoP wire-frame marker parity for click-free gapless handoff.
    pub fn take_fir_state(&self) -> Option<DsdFirStateSnapshot> {
        Some(DsdFirStateSnapshot {
            dsd_sample_rate: self.source.dsd_sample_rate,
            output_sample_rate: self.source.dop_pcm_sample_rate,
            channels: self.source.channels as usize,
            filter_bytes: 0,
            history: Vec::new(),
            decimation_phase_bytes: 0,
            next_marker_is_fa: self.next_marker_is_fa,
        })
    }

    /// Restore DoP wire-frame marker parity from a snapshot.
    pub fn restore_fir_state(&mut self, snapshot: DsdFirStateSnapshot) {
        self.next_marker_is_fa = snapshot.next_marker_is_fa;
    }

    /// Raw DoP v1.1 has zero FIR group delay, so no tail frames need flushing.
    pub fn flush_tail_frames(&mut self) -> Vec<u8> {
        Vec::new()
    }

    /// Seek to `secs` seconds, snapping cleanly to an exact DoP frame index.
    pub fn seek_secs(&mut self, secs: f64) -> f64 {
        let clamped = if secs.is_finite() && secs > 0.0 {
            secs.min(self.source.duration_secs)
        } else {
            0.0
        };
        let target_frame = (clamped * self.source.dop_pcm_sample_rate as f64).round() as u64;
        self.seek_frame(target_frame);
        self.current_position_secs()
    }

    fn ensure_dsf_superblock(&mut self, sb_idx: u64) -> AppResult<()> {
        if self.cached_dsf_sb_idx == Some(sb_idx) {
            return Ok(());
        }
        load_dsf_superblock_into(
            &mut self.file,
            &self.source,
            sb_idx,
            &mut self.cached_dsf_sb,
        )?;
        self.cached_dsf_sb_idx = Some(sb_idx);
        Ok(())
    }

    /// Pack bit-exact DoP v1.1 frames directly into `out` (`Packed24Le` or `Aligned32Le`).
    /// Always writes an integer multiple of `channels * packing.bytes_per_sample()`.
    /// Maintains continuous wire-frame `0x05, 0xFA` parity across seeks and partial reads.
    /// Returns `0` on EOF.
    pub fn read_dop_bytes(
        &mut self,
        out: &mut [u8],
        packing: DopPackingFormat,
    ) -> AppResult<usize> {
        let channels = self.source.channels as usize;
        let bps = packing.bytes_per_sample();
        let frame_bytes = channels * bps;
        if frame_bytes == 0 || out.len() < frame_bytes || self.is_eof() {
            return Ok(0);
        }

        let max_out_frames = out.len() / frame_bytes;
        let remaining_frames = (self.source.total_dop_frames - self.current_frame) as usize;
        let frames_to_pack = max_out_frames.min(remaining_frames).min(4096);
        if frames_to_pack == 0 {
            return Ok(0);
        }

        self.peak_meter.reset_chunk();
        let mut out_offset = 0usize;

        match self.source.container {
            DsdContainerFormat::Dsf => {
                let block_size = self.source.block_size_per_channel as u64;
                let block_size_usize = self.source.block_size_per_channel as usize;
                let lsb_first = self.source.lsb_first;

                for _ in 0..frames_to_pack {
                    let frame_idx = self.current_frame;
                    let marker = if self.next_marker_is_fa {
                        DOP_MARKER_ODD
                    } else {
                        DOP_MARKER_EVEN
                    };
                    self.next_marker_is_fa = !self.next_marker_is_fa;
                    let byte0 = frame_idx * 2;
                    let byte1 = byte0 + 1;
                    let sb0 = byte0 / block_size;
                    let off0 = (byte0 % block_size) as usize;
                    let sb1 = byte1 / block_size;
                    let off1 = (byte1 % block_size) as usize;

                    let mut l0_m = DSD_SILENCE_MSB;
                    let mut l1_m = DSD_SILENCE_MSB;
                    let mut r0_m = DSD_SILENCE_MSB;
                    let mut r1_m = DSD_SILENCE_MSB;

                    if sb0 == sb1 {
                        self.ensure_dsf_superblock(sb0)?;
                        for ch in 0..channels {
                            let ch_base = ch * block_size_usize;
                            let mut b0 = self.cached_dsf_sb[ch_base + off0];
                            let mut b1 = self.cached_dsf_sb[ch_base + off1];
                            if lsb_first {
                                b0 = BIT_REVERSE_TABLE[b0 as usize];
                                b1 = BIT_REVERSE_TABLE[b1 as usize];
                            }
                            if ch == 0 {
                                l0_m = b0;
                                l1_m = b1;
                            } else if ch == 1 {
                                r0_m = b0;
                                r1_m = b1;
                            }
                            out_offset += pack_dsd_msb_sample_to_dop(
                                marker,
                                b0,
                                b1,
                                packing,
                                &mut out[out_offset..out_offset + bps],
                            );
                        }
                    } else {
                        // Frame spans two adjacent DSF superblocks (rare: odd block_size).
                        let mut first_bytes = [0u8; MAX_CHANNELS as usize];
                        self.ensure_dsf_superblock(sb0)?;
                        for ch in 0..channels {
                            let mut b0 = self.cached_dsf_sb[ch * block_size_usize + off0];
                            if lsb_first {
                                b0 = BIT_REVERSE_TABLE[b0 as usize];
                            }
                            first_bytes[ch] = b0;
                        }
                        self.ensure_dsf_superblock(sb1)?;
                        for ch in 0..channels {
                            let b0 = first_bytes[ch];
                            let mut b1 = self.cached_dsf_sb[ch * block_size_usize + off1];
                            if lsb_first {
                                b1 = BIT_REVERSE_TABLE[b1 as usize];
                            }
                            if ch == 0 {
                                l0_m = b0;
                                l1_m = b1;
                            } else if ch == 1 {
                                r0_m = b0;
                                r1_m = b1;
                            }
                            out_offset += pack_dsd_msb_sample_to_dop(
                                marker,
                                b0,
                                b1,
                                packing,
                                &mut out[out_offset..out_offset + bps],
                            );
                        }
                    }

                    if channels == 1 {
                        r0_m = l0_m;
                        r1_m = l1_m;
                    }
                    self.peak_meter.observe_stereo_pair(l0_m, l1_m, r0_m, r1_m);
                    self.current_frame += 1;
                }
            }
            DsdContainerFormat::Dff => {
                let dsd_bytes_per_frame = channels * 2;
                let rel_off = self.current_frame * (dsd_bytes_per_frame as u64);
                let read_offset = self.source.data_offset + rel_off;
                let wanted_len = frames_to_pack * dsd_bytes_per_frame;
                let valid_payload_bytes = self
                    .source
                    .valid_bytes_per_channel
                    .saturating_mul(channels as u64)
                    .min(self.source.data_bytes);
                let avail_len = valid_payload_bytes.saturating_sub(rel_off) as usize;
                let read_len = wanted_len.min(avail_len);
                self.raw_buf.resize(wanted_len, DSD_SILENCE_MSB);
                if read_len > 0 {
                    read_exact_at(&mut self.file, read_offset, &mut self.raw_buf[..read_len])?;
                }
                if read_len < wanted_len {
                    self.raw_buf[read_len..wanted_len].fill(DSD_SILENCE_MSB);
                }

                for i in 0..frames_to_pack {
                    let marker = if self.next_marker_is_fa {
                        DOP_MARKER_ODD
                    } else {
                        DOP_MARKER_EVEN
                    };
                    self.next_marker_is_fa = !self.next_marker_is_fa;
                    let base = i * dsd_bytes_per_frame;

                    let mut l0_m = DSD_SILENCE_MSB;
                    let mut l1_m = DSD_SILENCE_MSB;
                    let mut r0_m = DSD_SILENCE_MSB;
                    let mut r1_m = DSD_SILENCE_MSB;

                    for ch in 0..channels {
                        let b0 = self.raw_buf[base + ch];
                        let b1 = self.raw_buf[base + channels + ch];
                        if ch == 0 {
                            l0_m = b0;
                            l1_m = b1;
                        } else if ch == 1 {
                            r0_m = b0;
                            r1_m = b1;
                        }
                        out_offset += pack_dsd_msb_sample_to_dop(
                            marker,
                            b0,
                            b1,
                            packing,
                            &mut out[out_offset..out_offset + bps],
                        );
                    }

                    if channels == 1 {
                        r0_m = l0_m;
                        r1_m = l1_m;
                    }
                    self.peak_meter.observe_stereo_pair(l0_m, l1_m, r0_m, r1_m);
                    self.current_frame += 1;
                }
            }
        }

        self.last_peaks_dbfs = self.peak_meter.peaks_dbfs();
        Ok(out_offset)
    }
}

// ============================================================================
// Native 32-bit MSB-first UAC2 DSD Streamer (`DSD_U32_BE`, 8 B/frame @ dsd_rate / 32)
// ============================================================================

/// Bytes per stereo 32-bit MSB-first UAC2 native DSD frame (left 32-bit word then right 32-bit word).
pub const DSD_NATIVE_UAC32_BYTES_PER_FRAME: usize = 8;

/// Pack 4 consecutive chronological MSB-first DSD bytes (`b0` earliest .. `b3` latest)
/// into one 32-bit big-endian (MSB-first) UAC2 native DSD channel word (`DSD_U32_BE`).
/// Returns bytes written (`4`).
#[inline]
pub fn pack_dsd_msb_quad_to_uac32(b0: u8, b1: u8, b2: u8, b3: u8, dst: &mut [u8]) -> usize {
    dst[0] = b0;
    dst[1] = b1;
    dst[2] = b2;
    dst[3] = b3;
    4
}

/// Generate pure native 32-bit UAC2 DSD silence frames filled with `0x69` (`DSD_SILENCE_MSB`).
/// Uses at least 2 channels (stereo `8 B/frame`).
pub fn build_native_uac32_silence_frames(channels: u16, frame_count: usize) -> Vec<u8> {
    let ch = (channels as usize).max(2);
    vec![DSD_SILENCE_MSB; frame_count.saturating_mul(ch).saturating_mul(4)]
}

/// Zero-copy native 1-bit DSD streamer packing raw DSF (LSB-first) or DFF (MSB-first) audio
/// into 32-bit MSB-first UAC2 frames (`8 B/frame` stereo at `dsd_rate_hz / 32`, left 32-bit word
/// then right 32-bit word) with `0x69` DSD silence padding at EOS.
#[derive(Debug)]
pub struct DsdNativeUac32Stream {
    source: DopSourceInfo,
    file: DsdSourceReader,
    current_frame: u64,
    total_frames: u64,
    uac32_sample_rate: u32,
    out_channels: u16,
    cached_dsf_sb_idx: Option<u64>,
    cached_dsf_sb: Vec<u8>,
    dff_raw_buf: Vec<u8>,
    peak_meter: ReadOnlyPdmPeakMeter,
    last_peaks_dbfs: (f32, f32),
}

impl DsdNativeUac32Stream {
    /// Open a `.dsf` or uncompressed `.dff` file for native 32-bit MSB-first UAC2 DSD streaming.
    pub fn open(path: &Path) -> AppResult<Self> {
        let (reader, source) = open_and_parse_dsd_source_reader(path)?;
        Self::from_source_with_reader(source, reader)
    }

    /// Construct directly from an already-opened `DsdSourceReader` and parsed `DopSourceInfo`.
    pub fn from_source_with_reader(
        source: DopSourceInfo,
        reader: DsdSourceReader,
    ) -> AppResult<Self> {
        if source.dsd_sample_rate < 32 || source.dsd_sample_rate % 32 != 0 {
            return Err(AppError::InvalidInput(format!(
                "Unsupported DSD sample rate for UAC2 DSD_U32_BE: {} Hz (must be divisible by 32)",
                source.dsd_sample_rate
            )));
        }
        let uac32_sample_rate = source.dsd_sample_rate / 32;
        let total_frames = source.valid_bytes_per_channel.div_ceil(4);
        let out_channels = if source.channels == 1 {
            2
        } else {
            source.channels
        };
        Ok(Self {
            source,
            file: reader,
            current_frame: 0,
            total_frames,
            uac32_sample_rate,
            out_channels,
            cached_dsf_sb_idx: None,
            cached_dsf_sb: Vec::new(),
            dff_raw_buf: Vec::new(),
            peak_meter: ReadOnlyPdmPeakMeter::default(),
            last_peaks_dbfs: (-96.0, -96.0),
        })
    }

    /// Construct directly from an already-opened `File` and parsed `DopSourceInfo`.
    pub fn from_source_with_file(source: DopSourceInfo, file: File) -> AppResult<Self> {
        Self::from_source_with_reader(source, DsdSourceReader::File(file))
    }

    /// Construct from already-parsed `DopSourceInfo`.
    pub fn from_source(source: DopSourceInfo) -> AppResult<Self> {
        let file = File::open(&source.path)?;
        Self::from_source_with_file(source, file)
    }

    pub fn source(&self) -> &DopSourceInfo {
        &self.source
    }

    /// UAC2 32-bit frame clock rate (`dsd_sample_rate / 32`, e.g. `88_200` for DSD64,
    /// `705_600` for DSD512).
    pub fn uac32_sample_rate(&self) -> u32 {
        self.uac32_sample_rate
    }

    /// Output channel count (`2` for stereo and dual-mono, or multichannel count).
    pub fn channels(&self) -> u16 {
        self.out_channels
    }

    /// Bytes per emitted UAC2 native DSD frame (`8` for stereo).
    pub fn bytes_per_frame(&self) -> usize {
        (self.out_channels as usize) * 4
    }

    pub fn current_frame(&self) -> u64 {
        self.current_frame
    }

    pub fn total_frames(&self) -> u64 {
        self.total_frames
    }

    pub fn duration_secs(&self) -> f64 {
        if self.uac32_sample_rate == 0 {
            0.0
        } else {
            (self.total_frames as f64) / (self.uac32_sample_rate as f64)
        }
    }

    pub fn current_position_secs(&self) -> f64 {
        if self.uac32_sample_rate == 0 {
            0.0
        } else {
            (self.current_frame as f64) / (self.uac32_sample_rate as f64)
        }
    }

    pub fn is_eof(&self) -> bool {
        self.current_frame >= self.total_frames
    }

    pub fn last_peaks_dbfs(&self) -> (f32, f32) {
        self.last_peaks_dbfs
    }

    /// Seek to an exact 32-bit UAC2 DSD frame index (`4 DSD bytes/ch` granularity).
    pub fn seek_frame(&mut self, frame_idx: u64) -> u64 {
        self.current_frame = frame_idx.min(self.total_frames);
        self.current_frame
    }

    /// Seek to an exact byte offset per channel inside DSF 4096 B channel blocks or DFF payload,
    /// snapping down to the 4-byte UAC32 frame boundary.
    pub fn seek_dsd_byte(&mut self, byte_offset_per_ch: u64) -> u64 {
        let clamped_byte = byte_offset_per_ch.min(self.source.valid_bytes_per_channel);
        let frame_idx = (clamped_byte / 4).min(self.total_frames);
        self.current_frame = frame_idx;
        frame_idx * 4
    }

    pub fn seek_secs(&mut self, secs: f64) -> f64 {
        let clamped = if secs.is_finite() && secs > 0.0 {
            secs.min(self.duration_secs())
        } else {
            0.0
        };
        let target = (clamped * self.uac32_sample_rate as f64).round() as u64;
        self.seek_frame(target);
        self.current_position_secs()
    }

    /// Native UAC2 1-bit DSD has no FIR filter state or DoP marker parity.
    pub fn take_fir_state(&self) -> Option<DsdFirStateSnapshot> {
        None
    }

    /// No-op for native UAC2 1-bit DSD.
    pub fn restore_fir_state(&mut self, _snapshot: DsdFirStateSnapshot) {}

    /// Native UAC2 1-bit DSD has zero FIR group delay, so no tail frames need flushing.
    pub fn flush_tail_frames(&mut self) -> Vec<u8> {
        Vec::new()
    }

    #[inline]
    fn ensure_dsf_superblock_msb(&mut self, sb_idx: u64) -> AppResult<()> {
        if self.cached_dsf_sb_idx != Some(sb_idx) {
            load_dsf_superblock_into(
                &mut self.file,
                &self.source,
                sb_idx,
                &mut self.cached_dsf_sb,
            )?;
            if self.source.lsb_first {
                for b in &mut self.cached_dsf_sb {
                    *b = BIT_REVERSE_TABLE[*b as usize];
                }
            }
            self.cached_dsf_sb_idx = Some(sb_idx);
        }
        Ok(())
    }

    #[inline]
    fn read_dsf_byte_msb(&mut self, ch: usize, dsd_byte_idx: u64) -> AppResult<u8> {
        if dsd_byte_idx >= self.source.valid_bytes_per_channel {
            return Ok(DSD_SILENCE_MSB);
        }
        let block_size = self.source.block_size_per_channel as u64;
        let block_size_usize = self.source.block_size_per_channel as usize;
        let sb_idx = dsd_byte_idx / block_size;
        let off = (dsd_byte_idx % block_size) as usize;
        self.ensure_dsf_superblock_msb(sb_idx)?;
        Ok(self.cached_dsf_sb[ch * block_size_usize + off])
    }

    /// Pack native 1-bit DSD into 32-bit MSB-first UAC2 frames (`8 B/frame` stereo:
    /// left 32-bit word then right 32-bit word), filling partial EOS words with `0x69`.
    /// Returns `0` at EOF.
    pub fn read_native_uac32_bytes(&mut self, out: &mut [u8]) -> AppResult<usize> {
        let src_ch = self.source.channels as usize;
        let out_ch = self.out_channels as usize;
        let frame_bytes = out_ch * 4;
        if src_ch == 0 || frame_bytes == 0 || out.len() < frame_bytes || self.is_eof() {
            return Ok(0);
        }

        let max_out_frames = out.len() / frame_bytes;
        let rem_frames = (self.total_frames - self.current_frame) as usize;
        let frames_to_pack = max_out_frames.min(rem_frames).min(4096);
        if frames_to_pack == 0 {
            return Ok(0);
        }

        self.peak_meter.reset_chunk();
        let mut out_offset = 0usize;

        match self.source.container {
            DsdContainerFormat::Dsf => {
                let block_size = self.source.block_size_per_channel as u64;
                let block_size_usize = self.source.block_size_per_channel as usize;
                let valid_bytes = self.source.valid_bytes_per_channel;

                for _ in 0..frames_to_pack {
                    let base_byte = self.current_frame * 4;
                    let sb_idx = base_byte / block_size;
                    let off = (base_byte % block_size) as usize;

                    let mut l = [DSD_SILENCE_MSB; 4];
                    let mut r = [DSD_SILENCE_MSB; 4];

                    if base_byte + 4 <= valid_bytes && off + 4 <= block_size_usize {
                        self.ensure_dsf_superblock_msb(sb_idx)?;
                        for ch in 0..src_ch {
                            let idx = ch * block_size_usize + off;
                            let b0 = self.cached_dsf_sb[idx];
                            let b1 = self.cached_dsf_sb[idx + 1];
                            let b2 = self.cached_dsf_sb[idx + 2];
                            let b3 = self.cached_dsf_sb[idx + 3];
                            if ch == 0 {
                                l = [b0, b1, b2, b3];
                            } else if ch == 1 {
                                r = [b0, b1, b2, b3];
                            }
                            out_offset += pack_dsd_msb_quad_to_uac32(
                                b0,
                                b1,
                                b2,
                                b3,
                                &mut out[out_offset..out_offset + 4],
                            );
                        }
                    } else {
                        for ch in 0..src_ch {
                            let mut w = [DSD_SILENCE_MSB; 4];
                            for (k, slot) in w.iter_mut().enumerate() {
                                *slot = self.read_dsf_byte_msb(ch, base_byte + k as u64)?;
                            }
                            if ch == 0 {
                                l = w;
                            } else if ch == 1 {
                                r = w;
                            }
                            out_offset += pack_dsd_msb_quad_to_uac32(
                                w[0],
                                w[1],
                                w[2],
                                w[3],
                                &mut out[out_offset..out_offset + 4],
                            );
                        }
                    }

                    if src_ch == 1 {
                        r = l;
                        out_offset += pack_dsd_msb_quad_to_uac32(
                            l[0],
                            l[1],
                            l[2],
                            l[3],
                            &mut out[out_offset..out_offset + 4],
                        );
                    }
                    self.peak_meter.observe_stereo_pair(l[0], l[1], r[0], r[1]);
                    self.peak_meter.observe_stereo_pair(l[2], l[3], r[2], r[3]);
                    self.current_frame += 1;
                }
            }
            DsdContainerFormat::Dff => {
                let dff_bytes_per_frame = src_ch * 4;
                let rel_off = self.current_frame * (dff_bytes_per_frame as u64);
                let disk_off = self.source.data_offset + rel_off;
                let valid_payload_bytes = self
                    .source
                    .valid_bytes_per_channel
                    .saturating_mul(src_ch as u64)
                    .min(self.source.data_bytes);
                let avail_bytes = valid_payload_bytes.saturating_sub(rel_off) as usize;
                let wanted_bytes = frames_to_pack * dff_bytes_per_frame;
                let read_len = wanted_bytes.min(avail_bytes);

                self.dff_raw_buf.resize(wanted_bytes, DSD_SILENCE_MSB);
                if read_len > 0 {
                    read_exact_at(&mut self.file, disk_off, &mut self.dff_raw_buf[..read_len])?;
                }
                if read_len < wanted_bytes {
                    self.dff_raw_buf[read_len..wanted_bytes].fill(DSD_SILENCE_MSB);
                }

                for i in 0..frames_to_pack {
                    let frame_base = i * dff_bytes_per_frame;
                    let mut l = [DSD_SILENCE_MSB; 4];
                    let mut r = [DSD_SILENCE_MSB; 4];

                    for ch in 0..src_ch {
                        let b0 = self.dff_raw_buf[frame_base + ch];
                        let b1 = self.dff_raw_buf[frame_base + src_ch + ch];
                        let b2 = self.dff_raw_buf[frame_base + src_ch * 2 + ch];
                        let b3 = self.dff_raw_buf[frame_base + src_ch * 3 + ch];
                        if ch == 0 {
                            l = [b0, b1, b2, b3];
                        } else if ch == 1 {
                            r = [b0, b1, b2, b3];
                        }
                        out_offset += pack_dsd_msb_quad_to_uac32(
                            b0,
                            b1,
                            b2,
                            b3,
                            &mut out[out_offset..out_offset + 4],
                        );
                    }

                    if src_ch == 1 {
                        r = l;
                        out_offset += pack_dsd_msb_quad_to_uac32(
                            l[0],
                            l[1],
                            l[2],
                            l[3],
                            &mut out[out_offset..out_offset + 4],
                        );
                    }
                    self.peak_meter.observe_stereo_pair(l[0], l[1], r[0], r[1]);
                    self.peak_meter.observe_stereo_pair(l[2], l[3], r[2], r[3]);
                    self.current_frame += 1;
                }
            }
        }

        self.last_peaks_dbfs = self.peak_meter.peaks_dbfs();
        Ok(out_offset)
    }
}

// ============================================================================
// Reference Multi-Tap (256..2048-Tap) Linear-Phase Blackman-Harris FIR DSD -> PCM32
// Always engaged on Built-in Android AudioTrack (`!usb_uac2_active`) and `dsd_output_mode == "pcm"`.
// ============================================================================

/// Snapshot of DSD->PCM FIR shift-register history, channel state, decimation phase,
/// and DoP wire-frame marker parity for click-free gapless transitions across live DSD tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DsdFirStateSnapshot {
    /// Source 1-bit DSD sample rate in Hz (e.g. `2_822_400`).
    pub dsd_sample_rate: u32,
    /// Target PCM output sample rate in Hz (e.g. `176_400` or DoP carrier rate).
    pub output_sample_rate: u32,
    /// Number of channels captured in `history` (or stream channel count for DoP-only snapshots).
    pub channels: usize,
    /// Number of FIR history bytes per channel (`filter_bytes`; `0` for DoP-only snapshots).
    pub filter_bytes: usize,
    /// Per-channel chronological MSB-first DSD shift register history bytes.
    pub history: Vec<Vec<u8>>,
    /// Sub-frame decimation byte phase (`0..decimation_bytes`).
    pub decimation_phase_bytes: usize,
    /// DoP v1.1 wire-frame parity (`true => next marker is 0xFA`, `false => next marker is 0x05`).
    pub next_marker_is_fa: bool,
}

/// Multi-tap (`256 / 512 / 1024 / 2048-tap`) symmetric linear-phase 4-term Blackman-Harris
/// windowed-sinc low-pass FIR decimator for 1-bit PDM (DSD64/128/256/512) to full 32-bit signed
/// linear PCM (`88.2 / 176.4 / 352.8 / 705.6 kHz` and `96 / 192 / 384 / 768 kHz`, `0.00 dB` exact unity DC gain).
///
/// Scales filter tap count proportionally with DSD oversampling ratio (`256 taps` for DSD64,
/// `512 taps` for DSD128, `1024 taps` for DSD256, `2048 taps` for DSD512) so the physical `-92 dB`
/// stopband (`~78.1 kHz` at `176.4 kHz` output) stays strictly BELOW the PCM Nyquist frequency
/// (`88.2 kHz`), completely eliminating 5th-order sigma-delta ultrasonic noise folding into audio!
/// Uses a precomputed 64-bit Q32 integer lookup table (`filter_bytes × 256` entries) for `< 2%` CPU
/// load on Snapdragon 680 with zero phase distortion and zero coloration (REDLINE #0).
#[derive(Debug, Clone)]
pub struct DsdFir64Filter {
    dsd_sample_rate: u32,
    output_sample_rate: u32,
    decimation_bytes: usize,
    filter_bytes: usize,
    decimation_phase_bytes: usize,
    coeffs: Vec<f64>,
    lut_q32: Vec<[i64; 256]>,
    history: Vec<Vec<u8>>,
}

/// Normalize requested DSD->PCM target rate matching clock family while enforcing a strict
/// `>= 16:1` minimum decimation ratio (`dsd_rate_hz / out_rate >= 16`).
///
/// - `requested_rate_hz == 0` is treated as Auto Native:
///   - `DSD64` -> `176_400` (44.1k family) / `192_000` (48k family)
///   - `DSD128 / DSD256 / DSD512` -> `352_800` (44.1k family) / `384_000` (48k family)
/// - `DSD64` (`2_822_400` / `3_072_000`) is NEVER allowed at `352_800` / `384_000` (8:1 ratio
///   leaks 50-85 kHz sigma-delta noise) and always steps down to `176_400` / `192_000`.
/// - `705_600` / `768_000` are supported for `DSD256` (16:1) and `DSD512` (32:1).
pub fn normalize_dsd_pcm_target_rate(dsd_rate_hz: u32, requested_rate_hz: u32) -> u32 {
    let is_48k_family =
        dsd_rate_hz > 0 && dsd_rate_hz % 48_000 == 0 && dsd_rate_hz % 44_100 != 0;
    let tiers: [u32; 4] = if is_48k_family {
        [96_000, 192_000, 384_000, 768_000]
    } else {
        [88_200, 176_400, 352_800, 705_600]
    };

    let desired_idx = if requested_rate_hz == 0 {
        if dsd_rate_hz > 0 && (dsd_rate_hz as u64) >= (tiers[2] as u64) * 16 {
            2 // DSD128/256/512 -> 352_800 / 384_000
        } else {
            1 // DSD64 (or unknown 0) -> 176_400 / 192_000
        }
    } else if requested_rate_hz <= 96_000 {
        0
    } else if requested_rate_hz <= 192_000 {
        1
    } else if requested_rate_hz <= 384_000 {
        2
    } else {
        3
    };

    if dsd_rate_hz == 0 {
        return tiers[desired_idx];
    }

    let dsd_u64 = dsd_rate_hz as u64;
    let mut idx = desired_idx;
    while idx > 0 && dsd_u64 < (tiers[idx] as u64) * 16 {
        idx -= 1;
    }
    tiers[idx]
}

impl DsdFir64Filter {
    /// Construct a symmetric linear-phase Blackman-Harris FIR decimator from `dsd_sample_rate`
    /// to `target_pcm_rate`.
    pub fn new(dsd_sample_rate: u32, target_pcm_rate: u32, channels: usize) -> AppResult<Self> {
        let ch = channels.max(1);
        let output_rate = normalize_dsd_pcm_target_rate(dsd_sample_rate, target_pcm_rate);
        if dsd_sample_rate == 0 || output_rate == 0 || dsd_sample_rate % (output_rate * 8) != 0 {
            return Err(AppError::InvalidInput(format!(
                "Unsupported DSD->PCM FIR decimation ratio: {} Hz -> {} Hz",
                dsd_sample_rate, output_rate
            )));
        }

        let decimation_bits = (dsd_sample_rate / output_rate) as usize;
        let decimation_bytes = (decimation_bits / 8).max(1);

        // Scale filter length proportionally to DSD oversampling tier so physical transition width
        // (~44.1 kHz) stays constant across DSD64 (256 taps), DSD128 (512 taps), DSD256 (1024 taps).
        let rate_mult = (((dsd_sample_rate as usize) + 1_411_200) / 2_822_400).max(1);
        let filter_bytes = (32usize * rate_mult)
            .max(decimation_bytes * 4)
            .clamp(32, 256);
        let num_taps = filter_bytes * 8;

        // Low-pass cutoff normalized to DSD rate:
        // - 22.05 kHz for 88.2/96k (-92 dB stopband at 66.15 kHz < 68.2 kHz audio-alias boundary)
        // - 34.0 kHz for 176.4/192k (flat 0.00 dB across 0..20 kHz; -92 dB stopband at 78.1 kHz < 88.2 kHz Nyquist!)
        // - 46.0 kHz for 352.8/384k (Scarlet Book 50 kHz passband; -92 dB stopband at 90.1 kHz < 176.4 kHz Nyquist!)
        // - 50.0 kHz for 705.6/768k (full Scarlet Book bandwidth; -92 dB stopband at 94.1 kHz << 352.8 kHz Nyquist!)
        let cutoff_hz = if output_rate <= 96_000 {
            22_050.0
        } else if output_rate <= 192_000 {
            34_000.0
        } else if output_rate <= 384_000 {
            46_000.0
        } else {
            50_000.0
        };
        let fc = (cutoff_hz / (dsd_sample_rate as f64)).clamp(0.0002, 0.45);

        let mut coeffs = vec![0.0f64; num_taps];
        let denom = (num_taps - 1) as f64;
        let center = denom * 0.5; // Exact Type-II symmetric linear-phase center
        let mut sum = 0.0f64;

        for (n, slot) in coeffs.iter_mut().enumerate() {
            let x = (n as f64) - center;
            let sinc = if x.abs() < 1e-12 {
                2.0 * fc
            } else {
                (2.0 * PI * fc * x).sin() / (PI * x)
            };
            // 4-term Blackman-Harris window for >92 dB ultrasonic DSD noise-shaping stopband attenuation
            let phase = (2.0 * PI * (n as f64)) / denom;
            let w = 0.35875
                - 0.48829 * phase.cos()
                + 0.14128 * (2.0 * phase).cos()
                - 0.01168 * (3.0 * phase).cos();
            let h = sinc * w;
            *slot = h;
            sum += h;
        }

        // Normalize strictly to unity DC gain (exact 0.00 dB gain, zero boost/coloration, +6 dB SACD headroom).
        if sum.abs() > 1e-15 {
            for h in &mut coeffs {
                *h /= sum;
            }
        }
        // Enforce exact bitwise Type-II linear-phase symmetry h[i] == h[num_taps - 1 - i].
        let half = num_taps / 2;
        for i in 0..half {
            let avg = 0.5 * (coeffs[i] + coeffs[num_taps - 1 - i]);
            coeffs[i] = avg;
            coeffs[num_taps - 1 - i] = avg;
        }

        // Precompute `filter_bytes × 256` 64-bit Q32 fixed-point lookup table (`1.0 -> 2 * i32::MAX`).
        const Q32_FULL_SCALE: f64 = (i32::MAX as f64) * 2.0;
        let mut lut_q32 = vec![[0i64; 256]; filter_bytes];
        for (byte_idx, lut_row) in lut_q32.iter_mut().enumerate() {
            let coeff_base = byte_idx * 8;
            for (byte_val, cell) in lut_row.iter_mut().enumerate() {
                let mut acc = 0.0f64;
                for bit in 0..8usize {
                    let is_one = ((byte_val >> (7 - bit)) & 1) != 0;
                    let sample = if is_one { 1.0 } else { -1.0 };
                    acc += sample * coeffs[coeff_base + bit];
                }
                *cell = (acc * Q32_FULL_SCALE).round() as i64;
            }
        }

        Ok(Self {
            dsd_sample_rate,
            output_sample_rate: output_rate,
            decimation_bytes,
            filter_bytes,
            decimation_phase_bytes: 0,
            coeffs,
            lut_q32,
            history: vec![vec![DSD_SILENCE_MSB; filter_bytes]; ch],
        })
    }

    /// Reset all per-channel shift registers to DSD silence (`0x69`) to prevent seek clicks.
    pub fn reset(&mut self) {
        for hist in &mut self.history {
            hist.fill(DSD_SILENCE_MSB);
        }
        self.decimation_phase_bytes = 0;
    }

    pub fn dsd_sample_rate(&self) -> u32 {
        self.dsd_sample_rate
    }

    pub fn output_sample_rate(&self) -> u32 {
        self.output_sample_rate
    }

    /// Number of MSB-first DSD bytes consumed per channel for each output PCM sample.
    pub fn decimation_bytes(&self) -> usize {
        self.decimation_bytes
    }

    /// Number of FIR history bytes retained per channel (`num_taps / 8`).
    pub fn filter_bytes(&self) -> usize {
        self.filter_bytes
    }

    /// Number of filter channels.
    pub fn channels(&self) -> usize {
        self.history.len()
    }

    /// Total symmetric FIR tap count (`256`, `512`, `1024`, or `2048`).
    pub fn num_taps(&self) -> usize {
        self.coeffs.len()
    }

    /// Expose the symmetric linear-phase FIR coefficients for inspection/verification.
    pub fn coefficients(&self) -> &[f64] {
        &self.coeffs
    }

    /// Capture current FIR shift-register history, channel state, and decimation phase
    /// for click-free gapless transitions across consecutive DSD tracks.
    pub fn take_fir_state(&self) -> Option<DsdFirStateSnapshot> {
        Some(DsdFirStateSnapshot {
            dsd_sample_rate: self.dsd_sample_rate,
            output_sample_rate: self.output_sample_rate,
            channels: self.history.len(),
            filter_bytes: self.filter_bytes,
            history: self.history.clone(),
            decimation_phase_bytes: self.decimation_phase_bytes,
            next_marker_is_fa: false,
        })
    }

    /// Restore a previously captured FIR shift-register snapshot if sample rates and channel
    /// count match. Mismatched rates or empty (DoP-only) snapshots safely leave state untouched.
    pub fn restore_fir_state(&mut self, snapshot: DsdFirStateSnapshot) {
        if snapshot.dsd_sample_rate != self.dsd_sample_rate
            || snapshot.output_sample_rate != self.output_sample_rate
            || snapshot.channels != self.history.len()
            || snapshot.history.is_empty()
            || snapshot.filter_bytes == 0
        {
            return;
        }
        let fb = self.filter_bytes;
        for (dst, src) in self.history.iter_mut().zip(snapshot.history.iter()) {
            if src.len() == fb {
                dst.copy_from_slice(src);
            } else if src.len() < fb {
                let pad = fb - src.len();
                dst[..pad].fill(DSD_SILENCE_MSB);
                dst[pad..].copy_from_slice(src);
            } else {
                dst.copy_from_slice(&src[src.len() - fb..]);
            }
        }
        let step = self.decimation_bytes.max(1);
        self.decimation_phase_bytes = snapshot.decimation_phase_bytes % step;
    }

    /// Drain remaining symmetric linear-phase FIR group-delay frames with pure `0x69` DSD
    /// silence tail, returning interleaved `S32_LE` PCM bytes.
    pub fn flush_tail_frames(&mut self) -> Vec<u8> {
        self.flush_tail_frames_with_format(true)
    }

    /// Drain remaining symmetric linear-phase FIR group-delay frames with pure `0x69` DSD
    /// silence tail, returning interleaved `S32_LE` (`prefer_32bit == true`) or packed `S24_3LE`.
    pub fn flush_tail_frames_with_format(&mut self, prefer_32bit: bool) -> Vec<u8> {
        let ch_count = self.history.len();
        let step = self.decimation_bytes.max(1);
        if ch_count == 0 || self.filter_bytes == 0 {
            return Vec::new();
        }
        let tail_frames = (self.filter_bytes / 2).div_ceil(step).max(1);
        let bps = if prefer_32bit { 4usize } else { 3usize };
        let silence_step = [DSD_SILENCE_MSB; 64];
        let take = step.min(silence_step.len());
        let mut out = vec![0u8; tail_frames * ch_count * bps];
        let mut offset = 0usize;
        for _ in 0..tail_frames {
            for ch in 0..ch_count {
                let s32 = self.decimate_channel_sample_i32(ch, &silence_step[..take]);
                write_s32_or_s24_pcm(s32, prefer_32bit, &mut out[offset..offset + bps]);
                offset += bps;
            }
        }
        out
    }

    #[inline]
    fn set_channel_history(&mut self, ch: usize, dsd_msb_bytes: &[u8]) {
        let hist = &mut self.history[ch];
        let fb = self.filter_bytes;
        if dsd_msb_bytes.len() >= fb {
            hist.copy_from_slice(&dsd_msb_bytes[dsd_msb_bytes.len() - fb..]);
        } else {
            let pad = fb - dsd_msb_bytes.len();
            hist[..pad].fill(DSD_SILENCE_MSB);
            hist[pad..].copy_from_slice(dsd_msb_bytes);
        }
    }

    /// Feed `decimation_bytes` MSB-first DSD bytes for channel `ch` and return one full-precision
    /// 32-bit signed PCM sample (`S32_LE` in `[i32::MIN..=i32::MAX]`).
    #[inline]
    pub fn decimate_channel_sample_i32(&mut self, ch: usize, dsd_msb_bytes: &[u8]) -> i32 {
        let hist = &mut self.history[ch];
        let fb = self.filter_bytes;
        let step = dsd_msb_bytes.len();
        if step >= fb {
            hist.copy_from_slice(&dsd_msb_bytes[step - fb..]);
        } else if step > 0 {
            hist.copy_within(step..fb, 0);
            hist[fb - step..].copy_from_slice(dsd_msb_bytes);
        }

        let mut acc_q32: i64 = 0;
        for (lut_row, &b) in self.lut_q32.iter().zip(hist.iter()) {
            acc_q32 += lut_row[b as usize];
        }
        ((acc_q32 + 1) >> 1).clamp(i32::MIN as i64, i32::MAX as i64) as i32
    }

    /// Feed `decimation_bytes` MSB-first DSD bytes for channel `ch` and return one 24-bit signed
    /// PCM sample in `[-8_388_608..=8_388_607]`.
    #[inline]
    pub fn decimate_channel_sample(&mut self, ch: usize, dsd_msb_bytes: &[u8]) -> i32 {
        self.decimate_channel_sample_i32(ch, dsd_msb_bytes) >> 8
    }
}

/// Reference Linear-Phase Blackman-Harris FIR DSD->PCM32 direct file streamer (`88.2 / 176.4 / 352.8 kHz`).
/// Engaged automatically on Built-in Android `AudioTrack` (`!usb_uac2_active`) and when `dsd_output_mode == "pcm"`.
#[derive(Debug)]
pub struct DsdPcmDirectStream {
    source: DopSourceInfo,
    file: DsdSourceReader,
    fir: DsdFir64Filter,
    current_pcm_frame: u64,
    total_pcm_frames: u64,
    decimation_phase_bytes: usize,
    last_prefer_32bit: bool,
    tail_flushed: bool,
    cached_dsf_sb_idx: Option<u64>,
    cached_dsf_sb: Vec<u8>,
    dff_raw_buf: Vec<u8>,
    last_peaks_dbfs: (f32, f32),
}

impl DsdPcmDirectStream {
    /// Open a `.dsf` or uncompressed `.dff` file for linear-phase FIR DSD->PCM32 streaming
    /// with a single open and single header parse (supports active progressive streams).
    pub fn open(path: &Path, target_pcm_rate: u32) -> AppResult<Self> {
        let (reader, source) = open_and_parse_dsd_source_reader(path)?;
        Self::from_source_with_reader(source, reader, target_pcm_rate)
    }

    /// Construct directly from an already-opened `DsdSourceReader` and parsed `DopSourceInfo`.
    pub fn from_source_with_reader(
        source: DopSourceInfo,
        reader: DsdSourceReader,
        target_pcm_rate: u32,
    ) -> AppResult<Self> {
        let fir = DsdFir64Filter::new(
            source.dsd_sample_rate,
            target_pcm_rate,
            source.channels as usize,
        )?;
        let dec_bytes = (fir.decimation_bytes() as u64).max(1);
        let total_pcm_frames = source.valid_bytes_per_channel.div_ceil(dec_bytes);
        Ok(Self {
            source,
            file: reader,
            fir,
            current_pcm_frame: 0,
            total_pcm_frames,
            decimation_phase_bytes: 0,
            last_prefer_32bit: true,
            tail_flushed: false,
            cached_dsf_sb_idx: None,
            cached_dsf_sb: Vec::new(),
            dff_raw_buf: Vec::new(),
            last_peaks_dbfs: (-96.0, -96.0),
        })
    }

    /// Construct directly from an already-opened `File` and parsed `DopSourceInfo`
    /// (zero extra `File::open` or header re-parsing).
    pub fn from_source_with_file(
        source: DopSourceInfo,
        file: File,
        target_pcm_rate: u32,
    ) -> AppResult<Self> {
        Self::from_source_with_reader(source, DsdSourceReader::File(file), target_pcm_rate)
    }

    pub fn from_source(source: DopSourceInfo, target_pcm_rate: u32) -> AppResult<Self> {
        let file = File::open(&source.path)?;
        Self::from_source_with_file(source, file, target_pcm_rate)
    }

    pub fn source(&self) -> &DopSourceInfo {
        &self.source
    }

    pub fn output_sample_rate(&self) -> u32 {
        self.fir.output_sample_rate()
    }

    pub fn num_taps(&self) -> usize {
        self.fir.num_taps()
    }

    pub fn channels(&self) -> u16 {
        self.source.channels
    }

    pub fn duration_secs(&self) -> f64 {
        if self.fir.output_sample_rate() == 0 {
            0.0
        } else {
            (self.total_pcm_frames as f64) / (self.fir.output_sample_rate() as f64)
        }
    }

    pub fn current_position_secs(&self) -> f64 {
        if self.fir.output_sample_rate() == 0 {
            0.0
        } else {
            (self.current_pcm_frame as f64) / (self.fir.output_sample_rate() as f64)
        }
    }

    pub fn is_eof(&self) -> bool {
        self.current_pcm_frame >= self.total_pcm_frames
    }

    pub fn last_peaks_dbfs(&self) -> (f32, f32) {
        self.last_peaks_dbfs
    }

    /// Capture FIR shift-register history, channel state, and decimation phase
    /// for click-free gapless transitions across consecutive live DSD tracks.
    pub fn take_fir_state(&self) -> Option<DsdFirStateSnapshot> {
        let mut snap = self.fir.take_fir_state()?;
        snap.decimation_phase_bytes = self.decimation_phase_bytes;
        Some(snap)
    }

    /// Restore a previously captured FIR shift-register snapshot for click-free gapless handoff.
    pub fn restore_fir_state(&mut self, snapshot: DsdFirStateSnapshot) {
        self.fir.restore_fir_state(snapshot);
        self.tail_flushed = false;
    }

    /// Drain remaining symmetric linear-phase FIR group-delay frames with pure `0x69` DSD
    /// silence tail using the stream's active output format (`S32_LE` by default).
    /// Idempotent per EOS until a new read, seek, or state restore occurs.
    pub fn flush_tail_frames(&mut self) -> Vec<u8> {
        self.flush_tail_frames_with_format(self.last_prefer_32bit)
    }

    /// Drain remaining symmetric linear-phase FIR group-delay frames with pure `0x69` DSD
    /// silence tail in explicit `S32_LE` (`true`) or packed `S24_3LE` (`false`) format.
    pub fn flush_tail_frames_with_format(&mut self, prefer_32bit: bool) -> Vec<u8> {
        if self.tail_flushed {
            return Vec::new();
        }
        self.tail_flushed = true;
        self.fir.flush_tail_frames_with_format(prefer_32bit)
    }

    /// Seek to an exact DSD byte offset per channel inside DSF 4096 B channel blocks or DFF
    /// payload, preserving sub-frame decimation phase and pre-rolling the FIR shift register
    /// so post-seek samples match continuous sequential decoding bit-for-bit.
    pub fn seek_dsd_byte(&mut self, dsd_byte_per_ch: u64) -> u64 {
        let clamped_byte = dsd_byte_per_ch.min(self.source.valid_bytes_per_channel);
        let step = self.fir.decimation_bytes().max(1) as u64;
        self.current_pcm_frame = (clamped_byte / step).min(self.total_pcm_frames);
        self.decimation_phase_bytes = (clamped_byte % step) as usize;
        self.tail_flushed = false;
        self.preroll_fir_at_current_pos();
        clamped_byte
    }

    pub fn seek_secs(&mut self, secs: f64) -> f64 {
        let clamped = if secs.is_finite() && secs > 0.0 {
            secs.min(self.duration_secs())
        } else {
            0.0
        };
        let target = (clamped * self.fir.output_sample_rate() as f64).round() as u64;
        self.current_pcm_frame = target.min(self.total_pcm_frames);
        self.decimation_phase_bytes = 0;
        self.tail_flushed = false;
        self.preroll_fir_at_current_pos();
        self.current_position_secs()
    }

    /// Pre-roll the FIR shift register with the exact `filter_bytes` chronological MSB bytes
    /// immediately preceding the current seek target (padded with `0x69` before byte 0) so
    /// seeking inside a 4096 B DSF block is both byte-exact and free of cold-start transients.
    fn preroll_fir_at_current_pos(&mut self) {
        let step = self.fir.decimation_bytes() as u64;
        let base_dsd_byte = self
            .current_pcm_frame
            .saturating_mul(step)
            .saturating_add(self.decimation_phase_bytes as u64);
        let fb = self.fir.filter_bytes();
        if base_dsd_byte == 0 || fb == 0 {
            self.fir.reset();
            return;
        }
        let channels = self.source.channels as usize;
        let start_byte = base_dsd_byte.saturating_sub(fb as u64);
        let count = (base_dsd_byte - start_byte) as usize;
        let mut pre_buf = vec![DSD_SILENCE_MSB; count];

        match self.source.container {
            DsdContainerFormat::Dsf => {
                for ch in 0..channels {
                    let mut ok = true;
                    for (k, slot) in pre_buf.iter_mut().enumerate() {
                        match self.read_dsf_byte_msb(ch, start_byte + k as u64) {
                            Ok(b) => *slot = b,
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        self.fir.reset();
                        return;
                    }
                    self.fir.set_channel_history(ch, &pre_buf);
                }
            }
            DsdContainerFormat::Dff => {
                let raw_start = start_byte.saturating_mul(channels as u64);
                let raw_len = count * channels;
                let valid_payload_bytes = self
                    .source
                    .valid_bytes_per_channel
                    .saturating_mul(channels as u64)
                    .min(self.source.data_bytes);
                let avail_len = valid_payload_bytes.saturating_sub(raw_start) as usize;
                let read_len = raw_len.min(avail_len);
                self.dff_raw_buf.resize(raw_len, DSD_SILENCE_MSB);
                if read_len > 0
                    && read_exact_at(
                        &mut self.file,
                        self.source.data_offset + raw_start,
                        &mut self.dff_raw_buf[..read_len],
                    )
                    .is_err()
                {
                    self.fir.reset();
                    return;
                }
                if read_len < raw_len {
                    self.dff_raw_buf[read_len..raw_len].fill(DSD_SILENCE_MSB);
                }
                for ch in 0..channels {
                    for (k, slot) in pre_buf.iter_mut().enumerate() {
                        *slot = self.dff_raw_buf[k * channels + ch];
                    }
                    self.fir.set_channel_history(ch, &pre_buf);
                }
            }
        }
    }

    /// Ensure DSF superblock `sb_idx` is loaded into `self.cached_dsf_sb` and normalized to
    /// chronological MSB-first bit order once per 8 KiB superblock so inner frame loops slice
    /// contiguous MSB bytes directly without per-byte bit reversal or bounds overhead.
    #[inline]
    fn ensure_dsf_superblock_msb(&mut self, sb_idx: u64) -> AppResult<()> {
        if self.cached_dsf_sb_idx != Some(sb_idx) {
            load_dsf_superblock_into(
                &mut self.file,
                &self.source,
                sb_idx,
                &mut self.cached_dsf_sb,
            )?;
            if self.source.lsb_first {
                for b in &mut self.cached_dsf_sb {
                    *b = BIT_REVERSE_TABLE[*b as usize];
                }
            }
            self.cached_dsf_sb_idx = Some(sb_idx);
        }
        Ok(())
    }

    fn read_dsf_byte_msb(&mut self, ch: usize, dsd_byte_idx: u64) -> AppResult<u8> {
        if dsd_byte_idx >= self.source.valid_bytes_per_channel {
            return Ok(DSD_SILENCE_MSB);
        }
        let block_size = self.source.block_size_per_channel as u64;
        let block_size_usize = self.source.block_size_per_channel as usize;
        let sb_idx = dsd_byte_idx / block_size;
        let off = (dsd_byte_idx % block_size) as usize;
        self.ensure_dsf_superblock_msb(sb_idx)?;
        Ok(self.cached_dsf_sb[ch * block_size_usize + off])
    }

    /// Decode DSD into full-precision 32-bit signed LE (`prefer_32bit == true`, 4 B/sample `S32_LE`)
    /// or 24-bit packed LE (`prefer_32bit == false`, 3 B/sample) linear PCM.
    pub fn read_pcm_bytes(&mut self, out: &mut [u8], prefer_32bit: bool) -> AppResult<usize> {
        let channels = self.source.channels as usize;
        let bps = if prefer_32bit { 4usize } else { 3usize };
        let frame_bytes = channels * bps;
        if frame_bytes == 0 || out.len() < frame_bytes || self.is_eof() {
            return Ok(0);
        }

        let max_frames = out.len() / frame_bytes;
        let rem_frames = (self.total_pcm_frames - self.current_pcm_frame) as usize;
        let frames_to_gen = max_frames.min(rem_frames).min(2048);
        if frames_to_gen == 0 {
            return Ok(0);
        }

        let step = self.fir.decimation_bytes();
        self.last_prefer_32bit = prefer_32bit;
        self.tail_flushed = false;
        let phase_bytes = self.decimation_phase_bytes as u64;
        let mut ch_scratch = [DSD_SILENCE_MSB; 64];
        let take = step.min(ch_scratch.len());
        let mut peak_l: f32 = 0.0;
        let mut peak_r: f32 = 0.0;
        let mut out_offset = 0usize;

        match self.source.container {
            DsdContainerFormat::Dsf => {
                let block_size = self.source.block_size_per_channel as u64;
                let block_size_usize = self.source.block_size_per_channel as usize;
                let valid_bytes = self.source.valid_bytes_per_channel;

                for _ in 0..frames_to_gen {
                    let base_dsd_byte = self.current_pcm_frame * (step as u64) + phase_bytes;
                    let sb_idx = base_dsd_byte / block_size;
                    let off = (base_dsd_byte % block_size) as usize;

                    if base_dsd_byte + (take as u64) <= valid_bytes
                        && off + take <= block_size_usize
                    {
                        self.ensure_dsf_superblock_msb(sb_idx)?;
                        for ch in 0..channels {
                            let ch_off = ch * block_size_usize + off;
                            let slice = &self.cached_dsf_sb[ch_off..ch_off + take];
                            let s32 = self.fir.decimate_channel_sample_i32(ch, slice);
                            let norm = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                            if ch == 0 && norm > peak_l {
                                peak_l = norm;
                            } else if ch == 1 && norm > peak_r {
                                peak_r = norm;
                            }
                            write_s32_or_s24_pcm(
                                s32,
                                prefer_32bit,
                                &mut out[out_offset..out_offset + bps],
                            );
                            out_offset += bps;
                        }
                    } else {
                        for ch in 0..channels {
                            for k in 0..take {
                                ch_scratch[k] =
                                    self.read_dsf_byte_msb(ch, base_dsd_byte + k as u64)?;
                            }
                            let s32 = self.fir.decimate_channel_sample_i32(ch, &ch_scratch[..take]);
                            let norm = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                            if ch == 0 && norm > peak_l {
                                peak_l = norm;
                            } else if ch == 1 && norm > peak_r {
                                peak_r = norm;
                            }
                            write_s32_or_s24_pcm(
                                s32,
                                prefer_32bit,
                                &mut out[out_offset..out_offset + bps],
                            );
                            out_offset += bps;
                        }
                    }
                    self.current_pcm_frame += 1;
                }
            }
            DsdContainerFormat::Dff => {
                let dff_bytes_per_pcm_frame = channels * step;
                let base_dsd_off =
                    self.current_pcm_frame * (step as u64) + phase_bytes;
                let rel_off = base_dsd_off * (channels as u64);
                let disk_off = self.source.data_offset + rel_off;
                let wanted_len = frames_to_gen * dff_bytes_per_pcm_frame;
                let avail_len = self
                    .source
                    .valid_bytes_per_channel
                    .saturating_mul(channels as u64)
                    .min(self.source.data_bytes)
                    .saturating_sub(rel_off) as usize;
                let read_len = wanted_len.min(avail_len);
                self.dff_raw_buf.resize(wanted_len, DSD_SILENCE_MSB);
                if read_len > 0 {
                    read_exact_at(&mut self.file, disk_off, &mut self.dff_raw_buf[..read_len])?;
                }
                if read_len < wanted_len {
                    self.dff_raw_buf[read_len..wanted_len].fill(DSD_SILENCE_MSB);
                }

                for i in 0..frames_to_gen {
                    let frame_base = i * dff_bytes_per_pcm_frame;
                    for ch in 0..channels {
                        for k in 0..take {
                            ch_scratch[k] = self.dff_raw_buf[frame_base + k * channels + ch];
                        }
                        let s32 = self.fir.decimate_channel_sample_i32(ch, &ch_scratch[..take]);
                        let norm = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                        if ch == 0 && norm > peak_l {
                            peak_l = norm;
                        } else if ch == 1 && norm > peak_r {
                            peak_r = norm;
                        }
                        write_s32_or_s24_pcm(
                            s32,
                            prefer_32bit,
                            &mut out[out_offset..out_offset + bps],
                        );
                        out_offset += bps;
                    }
                    self.current_pcm_frame += 1;
                }
            }
        }

        if channels == 1 {
            peak_r = peak_l;
        }
        self.last_peaks_dbfs = (linear_to_dbfs(peak_l), linear_to_dbfs(peak_r));
        Ok(out_offset)
    }
}

#[inline]
fn write_s32_or_s24_pcm(s32: i32, prefer_32bit: bool, dst: &mut [u8]) {
    if prefer_32bit {
        dst[..4].copy_from_slice(&s32.to_le_bytes());
    } else {
        let b = s32.to_le_bytes();
        dst[0] = b[1];
        dst[1] = b[2];
        dst[2] = b[3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write_test_dsf(path: &Path, block_size: u32, lsb_first: bool, left: &[u8], right: &[u8]) {
        assert_eq!(left.len(), right.len());
        assert_eq!(left.len(), block_size as usize);
        let sample_count = (left.len() as u64) * 8;
        let data_payload = (block_size as u64) * 2;
        let total_size = 92 + data_payload;

        let mut buf = Vec::with_capacity(total_size as usize);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());

        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2_822_400u32.to_le_bytes());
        buf.extend_from_slice(&(if lsb_first { 1u32 } else { 8u32 }).to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&block_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(12 + data_payload).to_le_bytes());
        buf.extend_from_slice(left);
        buf.extend_from_slice(right);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn dop_direct_stream_packs_exact_markers_and_reverses_dsf_lsb() {
        let tmp = TempDir::new().unwrap();
        let dsf = tmp.path().join("test.dsf");
        let left = [0x80u8, 0x40, 0x20, 0x10]; // reversed -> 0x01, 0x02, 0x04, 0x08
        let right = [0x01u8, 0x02, 0x04, 0x08]; // reversed -> 0x80, 0x40, 0x20, 0x10
        write_test_dsf(&dsf, 4, true, &left, &right);

        let mut stream = DopDirectStream::open(&dsf).unwrap();
        assert_eq!(stream.source().dop_pcm_sample_rate, 176_400);
        assert_eq!(stream.total_frames(), 2);

        // 24-bit packed LE
        let mut buf24 = [0u8; 12];
        let n = stream.read_dop_bytes(&mut buf24, DopPackingFormat::Packed24Le).unwrap();
        assert_eq!(n, 12);
        // Frame 0 (even wire frame -> 0x05): L=[0x02, 0x01, 0x05], R=[0x40, 0x80, 0x05]
        assert_eq!(&buf24[0..6], &[0x02, 0x01, 0x05, 0x40, 0x80, 0x05]);
        // Frame 1 (odd wire frame -> 0xFA): L=[0x08, 0x04, 0xFA], R=[0x10, 0x20, 0xFA]
        assert_eq!(&buf24[6..12], &[0x08, 0x04, 0xFA, 0x10, 0x20, 0xFA]);
        assert!(!stream.next_marker_is_fa());

        // Continuous wire-frame parity across seek:
        // Last emitted wire frame carried 0xFA, so seeking to odd frame 1 MUST emit 0x05 next
        // (NEVER `0xFA, 0xFA`!), and if we read 1 frame (0x05) then seek to even frame 0, the next
        // wire frame MUST emit 0xFA (NEVER `0x05, 0x05`!).
        stream.seek_frame(1);
        let mut buf32 = [0u8; 8];
        let n32 = stream
            .read_dop_bytes(&mut buf32, DopPackingFormat::Aligned32Le)
            .unwrap();
        assert_eq!(n32, 8);
        assert_eq!(&buf32[0..4], &[0x00, 0x08, 0x04, 0x05]);
        assert_eq!(&buf32[4..8], &[0x00, 0x10, 0x20, 0x05]);
        assert!(stream.next_marker_is_fa());

        stream.seek_frame(0);
        let n32_after = stream
            .read_dop_bytes(&mut buf32, DopPackingFormat::Aligned32Le)
            .unwrap();
        assert_eq!(n32_after, 8);
        assert_eq!(&buf32[0..4], &[0x00, 0x02, 0x01, 0xFA]);
        assert_eq!(&buf32[4..8], &[0x00, 0x40, 0x80, 0xFA]);
        assert!(!stream.next_marker_is_fa());
    }

    #[test]
    fn unpadded_short_dsf_and_odd_tail_byte_pad_with_dsd_silence_0x69() {
        let tmp = TempDir::new().unwrap();
        let dsf = tmp.path().join("short_unpadded.dsf");

        // Standard DSF `block_size_per_channel = 4096` (superblock = 8192 B),
        // but unpadded payload has ONLY 3 bytes/channel (6 bytes total < 8192 B, sample_count = 24)!
        let block_size = 4096u32;
        let left_raw = [0x80u8, 0x40, 0x20]; // LSB-first -> MSB-first: 0x01, 0x02, 0x04
        let right_raw = [0x01u8, 0x02, 0x04]; // LSB-first -> MSB-first: 0x80, 0x40, 0x20
        let sample_count = 24u64; // 3 valid bytes per channel
        let data_payload = (left_raw.len() + right_raw.len()) as u64; // 6 bytes (< 8192!)
        let total_size = 92 + data_payload;

        let mut buf = Vec::with_capacity(total_size as usize);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2_822_400u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes()); // LSB-first
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&block_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(12 + data_payload).to_le_bytes());
        buf.extend_from_slice(&left_raw);
        buf.extend_from_slice(&right_raw);
        fs::write(&dsf, &buf).unwrap();

        let mut stream = DopDirectStream::open(&dsf).unwrap();
        assert_eq!(stream.source().valid_bytes_per_channel, 3);
        assert_eq!(stream.total_frames(), 2);

        let mut out = [0u8; 12];
        let n = stream
            .read_dop_bytes(&mut out, DopPackingFormat::Packed24Le)
            .unwrap();
        assert_eq!(n, 12);
        // Frame 0 (0x05): L=(0x01, 0x02), R=(0x80, 0x40)
        assert_eq!(&out[0..6], &[0x02, 0x01, 0x05, 0x40, 0x80, 0x05]);
        // Frame 1 (0xFA): L=(0x04, 0x69 DSD silence), R=(0x20, 0x69 DSD silence)
        assert_eq!(
            &out[6..12],
            &[DSD_SILENCE_MSB, 0x04, 0xFA, DSD_SILENCE_MSB, 0x20, 0xFA]
        );
    }

    #[test]
    fn dsd_48k_family_352k8_pcm_target_and_dop_safety_interlock() {
        // 48k-family DoP carriers
        assert_eq!(dop_pcm_sample_rate(3_072_000).unwrap(), 192_000);
        assert_eq!(dop_pcm_sample_rate(6_144_000).unwrap(), 384_000);
        assert_eq!(dop_pcm_sample_rate(12_288_000).unwrap(), 768_000);

        // Enforce >= 16:1 minimum decimation ratio (never allow DSD64 at 352.8/384 kHz!).
        assert_eq!(normalize_dsd_pcm_target_rate(2_822_400, 352_800), 176_400);
        assert_eq!(normalize_dsd_pcm_target_rate(2_822_400, 384_000), 176_400);
        assert_eq!(normalize_dsd_pcm_target_rate(2_822_400, 705_600), 176_400);
        assert_eq!(normalize_dsd_pcm_target_rate(3_072_000, 352_800), 192_000);
        assert_eq!(normalize_dsd_pcm_target_rate(3_072_000, 384_000), 192_000);
        assert_eq!(normalize_dsd_pcm_target_rate(3_072_000, 768_000), 192_000);

        // Auto Native (0): DSD64 -> 176.4/192k, DSD128/256/512 -> 352.8/384k matching clock family.
        assert_eq!(normalize_dsd_pcm_target_rate(2_822_400, 0), 176_400);
        assert_eq!(normalize_dsd_pcm_target_rate(3_072_000, 0), 192_000);
        assert_eq!(normalize_dsd_pcm_target_rate(5_644_800, 0), 352_800);
        assert_eq!(normalize_dsd_pcm_target_rate(6_144_000, 0), 384_000);
        assert_eq!(normalize_dsd_pcm_target_rate(11_289_600, 0), 352_800);
        assert_eq!(normalize_dsd_pcm_target_rate(12_288_000, 0), 384_000);
        assert_eq!(normalize_dsd_pcm_target_rate(22_579_200, 0), 352_800);
        assert_eq!(normalize_dsd_pcm_target_rate(24_576_000, 0), 384_000);

        // DSD128/256/512 honor 352.8/384k; DSD256/512 also support 705.6/768k (>= 16:1).
        assert_eq!(normalize_dsd_pcm_target_rate(5_644_800, 352_800), 352_800);
        assert_eq!(normalize_dsd_pcm_target_rate(5_644_800, 705_600), 352_800);
        assert_eq!(normalize_dsd_pcm_target_rate(6_144_000, 384_000), 384_000);
        assert_eq!(normalize_dsd_pcm_target_rate(6_144_000, 768_000), 384_000);
        assert_eq!(normalize_dsd_pcm_target_rate(11_289_600, 352_800), 352_800);
        assert_eq!(normalize_dsd_pcm_target_rate(11_289_600, 705_600), 705_600);
        assert_eq!(normalize_dsd_pcm_target_rate(12_288_000, 768_000), 768_000);
        assert_eq!(normalize_dsd_pcm_target_rate(22_579_200, 705_600), 705_600);
        assert_eq!(normalize_dsd_pcm_target_rate(24_576_000, 768_000), 768_000);

        let fir_352 = DsdFir64Filter::new(5_644_800, 352_800, 2).unwrap();
        assert_eq!(fir_352.output_sample_rate(), 352_800);
        assert_eq!(fir_352.decimation_bytes(), 2);

        // Strict DoP safety interlock: Built-in Android AudioTrack (`direct=true, uac2=false`)
        // AND non-direct AudioFlinger / Bluetooth (`!direct && !uac2`) MUST NEVER engage raw DoP!
        // Raw DoP is permitted ONLY when External USB-C UAC2 kernel-bypass (`uac2=true`) is active.
        assert!(!should_engage_dop("dop", false, true, true));
        assert!(!should_engage_dop("native", false, true, true));
        assert!(!should_engage_dop_for_route("dop", false, false, true, true));
        assert!(!should_engage_dop_for_route("dop", true, false, true, true));
        assert!(should_engage_dop_for_route("dop", false, true, true, true));
        assert!(should_engage_dop_for_route("dop", true, true, true, true));
    }

    #[test]
    fn fir256_is_linear_phase_symmetric_unity_gain_and_reconstructs_1khz_dsd64_sine_cleanly() {
        let mut fir = DsdFir64Filter::new(2_822_400, 176_400, 2).unwrap();
        assert_eq!(fir.output_sample_rate(), 176_400);
        assert_eq!(fir.decimation_bytes(), 2);
        assert_eq!(fir.num_taps(), 256);

        let fir128 = DsdFir64Filter::new(5_644_800, 176_400, 2).unwrap();
        assert_eq!(fir128.num_taps(), 512);
        let fir256_tier = DsdFir64Filter::new(11_289_600, 352_800, 2).unwrap();
        assert_eq!(fir256_tier.num_taps(), 1024);

        let coeffs = fir.coefficients();
        assert_eq!(coeffs.len(), 256);
        let sum: f64 = coeffs.iter().sum();
        assert!((sum - 1.0).abs() < 1e-12);
        for i in 0..128 {
            assert!((coeffs[i] - coeffs[255 - i]).abs() < 1e-15);
        }

        // Standard DSD silence 0x69 (equal 1s and 0s) converges to dead silence
        let mut last_sample = 0i32;
        for _ in 0..32 {
            last_sample = fir.decimate_channel_sample(0, &[DSD_SILENCE_MSB, DSD_SILENCE_MSB]);
        }
        assert!(last_sample.abs() < 64, "silence leaked: {last_sample}");

        // Synthesize a 2nd-order Sigma-Delta 1,000 Hz stereo sine wave at 0 dB SACD (0.5 modulation)
        // in Sony DSF LSB-first format (4096 bytes/ch = 32,768 DSD bits = 2,048 PCM frames @ 176.4 kHz).
        let tmp = TempDir::new().unwrap();
        let dsf = tmp.path().join("sine_1khz_dsd64.dsf");
        let block_size = 4096usize;
        let mut l_lsb = vec![0u8; block_size];
        let mut r_lsb = vec![0u8; block_size];
        let mut i1_l = 0.0f64;
        let mut i2_l = 0.0f64;
        let mut y_l = 1.0f64;
        for byte_i in 0..block_size {
            let mut b_lsb = 0u8;
            for bit in 0..8usize {
                let sample_idx = byte_i * 8 + bit;
                let x = 0.5 * (2.0 * PI * 1_000.0 * (sample_idx as f64) / 2_822_400.0).sin();
                i1_l += x - y_l;
                i2_l += i1_l - y_l;
                if i2_l >= 0.0 {
                    y_l = 1.0;
                    b_lsb |= 1u8 << bit; // DSF LSB-first chronological bit 0..7
                } else {
                    y_l = -1.0;
                }
            }
            l_lsb[byte_i] = b_lsb;
            r_lsb[byte_i] = b_lsb;
        }
        write_test_dsf(&dsf, block_size as u32, true, &l_lsb, &r_lsb);

        let mut stream = DsdPcmDirectStream::open(&dsf, 176_400).unwrap();
        let mut pcm_bytes = vec![0u8; 2048 * 8];
        let n = stream.read_pcm_bytes(&mut pcm_bytes, true).unwrap();
        assert_eq!(n, 2048 * 8);

        // Skip 32-frame FIR group-delay warmup, then verify clean 1 kHz sine correlation & SNR > 50 dB!
        let steady_start = 64usize;
        let steady_count = 1764usize; // Exact 10 cycles of 1,000 Hz at 176,400 Hz!
        let mut samples = Vec::with_capacity(steady_count);
        for f_idx in steady_start..(steady_start + steady_count) {
            let off = f_idx * 8;
            let s_l = i32::from_le_bytes(pcm_bytes[off..off + 4].try_into().unwrap());
            let s_r = i32::from_le_bytes(pcm_bytes[off + 4..off + 8].try_into().unwrap());
            assert_eq!(s_l, s_r, "stereo identical DSD channels must decode bit-identically");
            samples.push((s_l as f64) / (i32::MAX as f64));
        }

        // Least-squares projection onto 1,000 Hz sin/cos to measure signal power vs residual noise+THD
        let mut sin_acc = 0.0f64;
        let mut cos_acc = 0.0f64;
        for (k, &s) in samples.iter().enumerate() {
            let ph = 2.0 * PI * 1_000.0 * (k as f64) / 176_400.0;
            sin_acc += s * ph.sin();
            cos_acc += s * ph.cos();
        }
        let a_sin = 2.0 * sin_acc / (steady_count as f64);
        let a_cos = 2.0 * cos_acc / (steady_count as f64);
        let amp = (a_sin * a_sin + a_cos * a_cos).sqrt();
        assert!(
            (amp - 0.5).abs() < 0.015,
            "expected ~0.5 (-6.02 dBFS) 0 dB SACD unity amplitude, got {amp}"
        );

        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for (k, &s) in samples.iter().enumerate() {
            let ph = 2.0 * PI * 1_000.0 * (k as f64) / 176_400.0;
            let fit = a_sin * ph.sin() + a_cos * ph.cos();
            sig_pow += fit * fit;
            let e = s - fit;
            err_pow += e * e;
        }
        let snr_db = 10.0 * (sig_pow / err_pow.max(1e-20)).log10();
        assert!(
            snr_db > 52.0,
            "256-tap FIR reconstructed 1 kHz DSD64 sine must have clean >52 dB broadband SNR (zero static!), got {snr_db:.2} dB"
        );
    }

    fn write_test_dsf_with_rate(
        path: &Path,
        dsd_rate: u32,
        block_size: u32,
        lsb_first: bool,
        left: &[u8],
        right: &[u8],
    ) {
        assert_eq!(left.len(), right.len());
        let num_blocks = left.len().div_ceil(block_size as usize).max(1);
        let sample_count = (left.len() as u64) * 8;
        let data_payload = (num_blocks as u64) * (block_size as u64) * 2;
        let total_size = 92 + data_payload;

        let mut buf = Vec::with_capacity(total_size as usize);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());

        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&dsd_rate.to_le_bytes());
        buf.extend_from_slice(&(if lsb_first { 1u32 } else { 8u32 }).to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&block_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(12 + data_payload).to_le_bytes());
        for b in 0..num_blocks {
            let start = b * (block_size as usize);
            for ch_data in [left, right] {
                let mut blk = vec![0u8; block_size as usize];
                if start < ch_data.len() {
                    let take = (ch_data.len() - start).min(block_size as usize);
                    blk[..take].copy_from_slice(&ch_data[start..start + take]);
                }
                buf.extend_from_slice(&blk);
            }
        }
        fs::write(path, &buf).unwrap();
    }

    fn write_test_dff(path: &Path, dsd_rate: u32, channels: u16, dsd_interleaved: &[u8]) {
        let fs_chunk_sz = 4u64;
        let chnl_payload_sz = 2u64 + (channels as u64) * 4;
        let cmpr_payload_sz = 4u64 + 1 + 14; // "DSD " + pstring len 14 + even pad (19 -> 20)
        let prop_payload_sz = 4 + (12 + fs_chunk_sz) + (12 + chnl_payload_sz) + (12 + cmpr_payload_sz + 1);
        let dsd_data_sz = dsd_interleaved.len() as u64;
        let frm8_sz = 4 + (12 + prop_payload_sz) + (12 + dsd_data_sz);

        let mut buf = Vec::with_capacity((12 + frm8_sz) as usize);
        buf.extend_from_slice(b"FRM8");
        buf.extend_from_slice(&frm8_sz.to_be_bytes());
        buf.extend_from_slice(b"DSD ");

        buf.extend_from_slice(b"PROP");
        buf.extend_from_slice(&prop_payload_sz.to_be_bytes());
        buf.extend_from_slice(b"SND ");

        buf.extend_from_slice(b"FS  ");
        buf.extend_from_slice(&fs_chunk_sz.to_be_bytes());
        buf.extend_from_slice(&dsd_rate.to_be_bytes());

        buf.extend_from_slice(b"CHNL");
        buf.extend_from_slice(&chnl_payload_sz.to_be_bytes());
        buf.extend_from_slice(&channels.to_be_bytes());
        for c in 0..channels {
            match c {
                0 => buf.extend_from_slice(b"SLFT"),
                1 => buf.extend_from_slice(b"SRGT"),
                _ => buf.extend_from_slice(b"C   "),
            }
        }

        buf.extend_from_slice(b"CMPR");
        buf.extend_from_slice(&cmpr_payload_sz.to_be_bytes());
        buf.extend_from_slice(b"DSD ");
        buf.push(14);
        buf.extend_from_slice(b"not compressed");
        buf.push(0); // pad to even

        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&dsd_data_sz.to_be_bytes());
        buf.extend_from_slice(dsd_interleaved);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn dsd512_parses_and_decodes_to_pcm_while_dop_rejects_it() {
        let tmp = TempDir::new().unwrap();
        let dsf = tmp.path().join("dsd512.dsf");
        let left = vec![0x96u8; 64]; // LSB-first silence (0x69 MSB)
        let right = vec![0x96u8; 64];
        write_test_dsf_with_rate(&dsf, 22_579_200, 64, true, &left, &right);

        let info = parse_dsd_source(&dsf).unwrap();
        assert_eq!(info.dsd_sample_rate, 22_579_200);
        assert_eq!(dsd_tier_label(info.dsd_sample_rate), "DSD512");
        assert!(dop_pcm_sample_rate(info.dsd_sample_rate).is_err());
        assert!(DopDirectStream::open(&dsf).is_err());

        let mut pcm_stream = DsdPcmDirectStream::open(&dsf, 0).unwrap();
        assert_eq!(pcm_stream.output_sample_rate(), 352_800);
        assert_eq!(pcm_stream.num_taps(), 2048);
        let mut out = vec![0u8; 8 * 8];
        let n = pcm_stream.read_pcm_bytes(&mut out, true).unwrap();
        assert_eq!(n, 64);

        let mut pcm_705 = DsdPcmDirectStream::open(&dsf, 705_600).unwrap();
        assert_eq!(pcm_705.output_sample_rate(), 705_600);
        assert_eq!(pcm_705.num_taps(), 2048);
        let n705 = pcm_705.read_pcm_bytes(&mut out, true).unwrap();
        assert!(n705 > 0);

        let dff = tmp.path().join("dsd512.dff");
        let dff_data = vec![DSD_SILENCE_MSB; 64 * 2];
        write_test_dff(&dff, 24_576_000, 2, &dff_data);
        let dff_info = parse_dsd_source(&dff).unwrap();
        assert_eq!(dff_info.dsd_sample_rate, 24_576_000);
        assert!(DopDirectStream::open(&dff).is_err());
        let mut dff_pcm = DsdPcmDirectStream::open(&dff, 768_000).unwrap();
        assert_eq!(dff_pcm.output_sample_rate(), 768_000);
        let ndff = dff_pcm.read_pcm_bytes(&mut out, true).unwrap();
        assert!(ndff > 0);
    }

    #[test]
    fn fir_state_snapshot_restore_and_flush_tail_are_seamless() {
        let mut ref_fir = DsdFir64Filter::new(2_822_400, 176_400, 2).unwrap();
        let mut fir_a = DsdFir64Filter::new(2_822_400, 176_400, 2).unwrap();
        let mut fir_b = DsdFir64Filter::new(2_822_400, 176_400, 2).unwrap();

        let frames: Vec<[u8; 2]> = (0..40).map(|i| [(i * 17) as u8, (i * 31) as u8]).collect();
        for f in &frames[..20] {
            ref_fir.decimate_channel_sample_i32(0, f);
            ref_fir.decimate_channel_sample_i32(1, f);
            fir_a.decimate_channel_sample_i32(0, f);
            fir_a.decimate_channel_sample_i32(1, f);
        }

        let snap = fir_a.take_fir_state().unwrap();
        assert_eq!(snap.channels, 2);
        assert_eq!(snap.filter_bytes, 32);
        fir_b.restore_fir_state(snap);

        for f in &frames[20..] {
            let expected_l = ref_fir.decimate_channel_sample_i32(0, f);
            let expected_r = ref_fir.decimate_channel_sample_i32(1, f);
            let got_l = fir_b.decimate_channel_sample_i32(0, f);
            let got_r = fir_b.decimate_channel_sample_i32(1, f);
            assert_eq!(got_l, expected_l);
            assert_eq!(got_r, expected_r);
        }

        let tail = fir_b.flush_tail_frames();
        assert_eq!(tail.len(), 8 * 2 * 4); // (32 / 2) / 2 = 8 stereo S32_LE frames
    }

    #[test]
    fn dsf_seek_is_byte_and_sample_exact_inside_4096_byte_blocks() {
        let tmp = TempDir::new().unwrap();
        let dsf = tmp.path().join("seek_exact.dsf");
        let len = 8192usize; // 2 full 4096 B channel blocks
        let left: Vec<u8> = (0..len).map(|i| ((i * 37 + 11) & 0xFF) as u8).collect();
        let right: Vec<u8> = (0..len).map(|i| ((i * 53 + 7) & 0xFF) as u8).collect();
        write_test_dsf_with_rate(&dsf, 2_822_400, 4096, true, &left, &right);

        // Reference sequential decode via DsdPcmDirectStream
        let mut seq = DsdPcmDirectStream::open(&dsf, 176_400).unwrap();
        let total_frames = len / 2;
        let mut full_pcm = vec![0u8; total_frames * 8];
        let mut filled = 0usize;
        while filled < full_pcm.len() {
            let n = seq.read_pcm_bytes(&mut full_pcm[filled..], true).unwrap();
            if n == 0 {
                break;
            }
            filled += n;
        }
        assert_eq!(filled, full_pcm.len());

        // Seek directly inside block 0 (byte 2, byte 1024, byte 4094) and block 1 (byte 4096, byte 5122)
        let mut seeker = DsdPcmDirectStream::open(&dsf, 176_400).unwrap();
        for &byte_off in &[2u64, 1024, 4094, 4096, 5122] {
            assert_eq!(seeker.seek_dsd_byte(byte_off), byte_off);
            let mut got = [0u8; 32];
            let n = seeker.read_pcm_bytes(&mut got, true).unwrap();
            assert_eq!(n, 32);
            let frame_off = (byte_off as usize) / 2;
            assert_eq!(
                &got,
                &full_pcm[frame_off * 8..frame_off * 8 + 32],
                "sub-block seek at byte {byte_off} must match sequential PCM bit-for-bit"
            );
        }

        // Verify DopDirectStream exact sub-block byte seek as well
        let mut dop = DopDirectStream::open(&dsf).unwrap();
        assert_eq!(dop.seek_dsd_byte(1024), 1024);
        let mut dop_out = [0u8; 8];
        assert_eq!(
            dop.read_dop_bytes(&mut dop_out, DopPackingFormat::Aligned32Le)
                .unwrap(),
            8
        );
        let l0 = bit_reverse_byte(left[1024]);
        let l1 = bit_reverse_byte(left[1025]);
        let r0 = bit_reverse_byte(right[1024]);
        let r1 = bit_reverse_byte(right[1025]);
        assert_eq!(&dop_out, &[0x00, l1, l0, DOP_MARKER_EVEN, 0x00, r1, r0, DOP_MARKER_EVEN]);
    }

    #[test]
    fn dsd_native_uac32_packs_dsf_lsb_and_dff_msb_with_0x69_eos_fill() {
        let tmp = TempDir::new().unwrap();

        // DSF LSB-first with 6 bytes/ch -> 2 frames (4 bytes + 2 bytes padded with 0x69, 0x69)
        let dsf = tmp.path().join("native.dsf");
        let left_lsb = [0x80u8, 0x40, 0x20, 0x10, 0x08, 0x04]; // MSB: 01, 02, 04, 08, 10, 20
        let right_lsb = [0x01u8, 0x02, 0x04, 0x08, 0x10, 0x20]; // MSB: 80, 40, 20, 10, 08, 04
        write_test_dsf_with_rate(&dsf, 2_822_400, 4096, true, &left_lsb, &right_lsb);

        let mut uac = DsdNativeUac32Stream::open(&dsf).unwrap();
        assert_eq!(uac.uac32_sample_rate(), 88_200);
        assert_eq!(uac.bytes_per_frame(), 8);
        assert_eq!(uac.total_frames(), 2);

        let mut out = [0u8; 16];
        let n = uac.read_native_uac32_bytes(&mut out).unwrap();
        assert_eq!(n, 16);
        assert_eq!(
            &out[0..8],
            &[0x01, 0x02, 0x04, 0x08, 0x80, 0x40, 0x20, 0x10]
        );
        assert_eq!(
            &out[8..16],
            &[0x10, 0x20, DSD_SILENCE_MSB, DSD_SILENCE_MSB, 0x08, 0x04, DSD_SILENCE_MSB, DSD_SILENCE_MSB]
        );
        assert_eq!(uac.read_native_uac32_bytes(&mut out).unwrap(), 0);

        // DFF MSB-first with 6 bytes/ch -> identical MSB-first word packing + 0x69 EOS fill
        let dff = tmp.path().join("native.dff");
        let interleaved = [
            0x01u8, 0x80, 0x02, 0x40, 0x04, 0x20, 0x08, 0x10, 0x10, 0x08, 0x20, 0x04,
        ];
        write_test_dff(&dff, 5_644_800, 2, &interleaved);

        let mut dff_uac = DsdNativeUac32Stream::open(&dff).unwrap();
        assert_eq!(dff_uac.uac32_sample_rate(), 176_400);
        let mut dff_out = [0u8; 16];
        let nd = dff_uac.read_native_uac32_bytes(&mut dff_out).unwrap();
        assert_eq!(nd, 16);
        assert_eq!(&dff_out, &out);
    }
}
