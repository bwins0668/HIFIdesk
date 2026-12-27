//! Unified Bit-Exact Streaming Audio Decoder for HiResDesk Android DAP.
//!
//! Supports:
//! - PCM & Lossless / Compressed via `symphonia` (`FLAC`, `WAV`, `AIFF`, `ALAC/M4A`, `MP3`, `OGG`)
//!   with direct `AudioBufferRef` decoding (zero intermediate `SampleBuffer` copy)
//! - `> 4 GiB` RF64 / BW64 WAV streaming & byte-exact 64-bit seeking via `rf64_wav`
//! - 1-bit DSD `.dsf` / `.dff` via `dop_stream` (bit-exact DoP v1.1, native UAC32 raw DSD, or
//!   linear-phase FIR PCM fallback)
//! - Scarlett Book SACD `.iso` 2ch Stereo Area via `sacd_iso` (direct DoP v1.1, native UAC32,
//!   or FIR PCM)
//!
//! Strict Redlines:
//! - REDLINE #0 (Zero EQ / Zero Coloration): ZERO equalizer, ZERO ReplayGain, ZERO DSP, ZERO
//!   software volume gain scaling (`1.0` bit-exact pass-through), ZERO `-3 dB` / `0.7071` downmix
//!   scaling (`0.0 dB` locked).
//! - Read-only digital peak meter telemetry (`peak_l_dbfs`, `peak_r_dbfs`) observes decoded
//!   amplitudes without touching a single output byte.

use std::fs::File;
use std::path::Path;

use serde::{Deserialize, Serialize};
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{
    CodecType, Decoder, DecoderOptions, CODEC_TYPE_NULL, CODEC_TYPE_OPUS, CODEC_TYPE_PCM_F32BE,
    CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_F64BE, CODEC_TYPE_PCM_F64LE, CODEC_TYPE_PCM_S16BE,
    CODEC_TYPE_PCM_S16LE, CODEC_TYPE_PCM_S24BE, CODEC_TYPE_PCM_S24LE, CODEC_TYPE_PCM_S32BE,
    CODEC_TYPE_PCM_S32LE, CODEC_TYPE_PCM_S8, CODEC_TYPE_PCM_U8,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::audio::dop_stream::{
    dop_pcm_sample_rate, dsd_tier_label, linear_to_dbfs, open_and_parse_dsd_source_reader,
    should_engage_dop, DopDirectStream, DopPackingFormat, DsdFirStateSnapshot,
    DsdNativeUac32Stream, DsdPcmDirectStream,
};
use crate::audio::gapless_cue::resolve_auto_dsd_pcm_rate;
use crate::audio::rf64_wav::{is_rf64_or_bw64_wav, Rf64PcmStream};
use crate::audio::sacd_iso::{
    is_sacd_iso_file, parse_sacd_track_uri, SacdDirectMode, SacdDirectTrackStream,
};
use crate::error::{AppError, AppResult};

/// Explicit user-facing guidance message returned when opening unsupported `.ape`/`.wv`/`.opus` files.
pub const UNSUPPORTED_COMPRESSED_CODEC_MSG: &str =
    "当前无损音频引擎暂不支持 APE/WavPack/Opus 压缩格式，请转换为 FLAC 或 WAV";

/// Exact wire sample container emitted by `AudioDecoder::pull_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputSampleFormat {
    /// 16-bit signed little-endian linear PCM (`2 bytes/sample`).
    Pcm16Le,
    /// 24-bit packed signed little-endian linear PCM (`3 bytes/sample`).
    Pcm24PackedLe,
    /// 32-bit signed little-endian linear PCM (`4 bytes/sample`, MSB-aligned for 24-in-32).
    Pcm32Le,
    /// Bit-exact DoP v1.1 inside 24-bit packed LE (`3 bytes/sample`: `[lsb, msb, 0x05/0xFA]`).
    Dop24PackedLe,
    /// Bit-exact DoP v1.1 inside 32-bit MSB-aligned LE (`4 bytes/sample`: `[0, lsb, msb, 0x05/0xFA]`).
    Dop32Le,
    /// Raw 1-bit native DSD packed into 32-bit MSB-first UAC2 words (`4 bytes/sample`, `8 B/frame` stereo @ `dsd_sr / 32`).
    DsdNativeUac32,
}

impl OutputSampleFormat {
    /// Bytes per single channel sample.
    #[inline]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            OutputSampleFormat::Pcm16Le => 2,
            OutputSampleFormat::Pcm24PackedLe | OutputSampleFormat::Dop24PackedLe => 3,
            OutputSampleFormat::Pcm32Le
            | OutputSampleFormat::Dop32Le
            | OutputSampleFormat::DsdNativeUac32 => 4,
        }
    }

    /// Logical bit depth of the output wire container.
    #[inline]
    pub const fn bit_depth(self) -> u16 {
        match self {
            OutputSampleFormat::Pcm16Le => 16,
            OutputSampleFormat::Pcm24PackedLe | OutputSampleFormat::Dop24PackedLe => 24,
            OutputSampleFormat::Pcm32Le
            | OutputSampleFormat::Dop32Le
            | OutputSampleFormat::DsdNativeUac32 => 32,
        }
    }

    /// True if this stream carries raw 1-bit DSD packed into DoP v1.1 PCM frames.
    #[inline]
    pub const fn is_dop(self) -> bool {
        matches!(
            self,
            OutputSampleFormat::Dop24PackedLe | OutputSampleFormat::Dop32Le
        )
    }

    /// True if this stream carries raw 1-bit native DSD packed into UAC2 32-bit words.
    #[inline]
    pub const fn is_native_dsd(self) -> bool {
        matches!(self, OutputSampleFormat::DsdNativeUac32)
    }

    /// Human-readable label for Android JNI & SignalPath UI.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            OutputSampleFormat::Pcm16Le => "PCM_16_LE",
            OutputSampleFormat::Pcm24PackedLe => "PCM_24_PACKED_LE",
            OutputSampleFormat::Pcm32Le => "PCM_32_LE",
            OutputSampleFormat::Dop24PackedLe => "DOP_24_PACKED_LE",
            OutputSampleFormat::Dop32Le => "DOP_32_LE",
            OutputSampleFormat::DsdNativeUac32 => "DSD_NATIVE_UAC32",
        }
    }

    /// Resolve an `OutputSampleFormat` from a JNI/HAL wire format label (`"PCM_16_LE"`,
    /// `"PCM_24_PACKED_LE"`, `"PCM_32_LE"`, `"DOP_24_PACKED_LE"`, `"DOP_32_LE"`,
    /// `"DSD_NATIVE_UAC32"`, `"Pcm32Le"`, `"Dop32Le"`, etc.) and `is_dop`.
    pub fn from_wire_format_str(wire_format: &str, is_dop: bool) -> Self {
        let upper = wire_format.trim().to_ascii_uppercase();
        match upper.as_str() {
            "DSD_NATIVE_UAC32" | "DSDNATIVEUAC32" | "DSD_NATIVE" | "DSDNATIVE" | "NATIVE_DSD"
            | "NATIVEDSD" | "DSD_RAW" => OutputSampleFormat::DsdNativeUac32,
            "DOP_32_LE" | "DOP32LE" | "DOP32" | "DOP_32" => OutputSampleFormat::Dop32Le,
            "DOP_24_PACKED_LE" | "DOP24PACKEDLE" | "DOP24" | "DOP_24" => {
                OutputSampleFormat::Dop24PackedLe
            }
            "PCM_32_LE" | "PCM32LE" | "PCM32" | "PCM_32" | "S32_LE" | "32" => {
                if is_dop {
                    OutputSampleFormat::Dop32Le
                } else {
                    OutputSampleFormat::Pcm32Le
                }
            }
            "PCM_16_LE" | "PCM16LE" | "PCM16" | "PCM_16" | "S16_LE" | "16" => {
                if is_dop {
                    OutputSampleFormat::Dop32Le
                } else {
                    OutputSampleFormat::Pcm16Le
                }
            }
            "PCM_24_PACKED_LE" | "PCM24PACKEDLE" | "PCM24" | "PCM_24" | "S24_3LE" | "24" => {
                if is_dop {
                    OutputSampleFormat::Dop24PackedLe
                } else {
                    OutputSampleFormat::Pcm24PackedLe
                }
            }
            _ => {
                if is_dop {
                    OutputSampleFormat::Dop32Le
                } else {
                    OutputSampleFormat::Pcm32Le
                }
            }
        }
    }
}

impl AsRef<str> for OutputSampleFormat {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// Complete immutable audio format specification of an opened decoder instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecoderSpec {
    pub codec: String,
    pub decoder_name: String,
    pub source_sample_rate: u32,
    pub output_sample_rate: u32,
    pub source_bit_depth: u16,
    pub output_bit_depth: u16,
    pub channels: u16,
    #[serde(default)]
    pub source_channels: u16,
    #[serde(default)]
    pub channel_guard_triggered: bool,
    pub output_format: OutputSampleFormat,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub is_dsd: bool,
    pub is_dop: bool,
    pub bytes_per_frame: usize,
}

impl Default for DecoderSpec {
    fn default() -> Self {
        Self {
            codec: "PCM".to_string(),
            decoder_name: String::new(),
            source_sample_rate: 44_100,
            output_sample_rate: 44_100,
            source_bit_depth: 16,
            output_bit_depth: 32,
            channels: 2,
            source_channels: 2,
            channel_guard_triggered: false,
            output_format: OutputSampleFormat::Pcm32Le,
            duration_secs: 0.0,
            bitrate_kbps: 0,
            is_dsd: false,
            is_dop: false,
            bytes_per_frame: 8,
        }
    }
}

/// Configuration passed when opening a file in `AudioDecoder`.
#[derive(Debug, Clone)]
pub struct DecoderOpenOptions {
    /// `"dop"` (default), `"native"`, or `"pcm"` (linear-phase FIR fallback).
    pub dsd_output_mode: String,
    /// True when bit-perfect mode is active (default `true`).
    pub bit_perfect_mode: bool,
    /// True when Direct PCM or USB UAC2 exclusive output is active.
    pub direct_or_exclusive: bool,
    /// True when hardware confirmed support for the required DoP carrier rate (e.g. 176.4/352.8 kHz).
    pub hardware_supports_dop: bool,
    /// True when the active USB UAC2 endpoint confirmed native raw 32-bit DSD AltSetting support.
    pub hardware_supports_native_dsd: bool,
    /// If `true` (default `true` for Android DAP 8-byte/frame `ENCODING_PCM_32BIT` HAL alignment),
    /// emit 4-byte 32-bit MSB-aligned LE frames (`Pcm32Le` / `Dop32Le`) instead of 3-byte 24-bit packed LE.
    pub prefer_32bit_container: bool,
    /// When `true` (default `true`), `> 2ch` sources pass through Front L/R at `0.0 dB` (ZERO `-3 dB` downmix).
    pub channel_guard_enabled: bool,
    /// Target PCM rate (`0` = Auto Native, or `88_200`/`176_400`/`192_000`/`352_800`/`384_000`/`705_600`/`768_000`)
    /// used ONLY when falling back to linear-phase FIR DSD->PCM.
    pub dsd_pcm_target_rate: u32,
    /// Optional list of sample rates (Hz) supported by the active hardware output endpoint.
    pub supported_sample_rates: Vec<u32>,
    /// Optional 1-based track number when opening a Scarlett Book SACD `.iso` (`sacd-iso://track/N`).
    pub sacd_track_no: Option<u32>,
    /// Optional `cue_path` string (automatically parsed for `sacd-iso://track/N`).
    pub cue_path: Option<String>,
    /// Initial seek position in seconds (e.g. `.cue` `start_secs`).
    pub start_secs: f64,
}

impl Default for DecoderOpenOptions {
    fn default() -> Self {
        Self {
            dsd_output_mode: "dop".to_string(),
            bit_perfect_mode: true,
            direct_or_exclusive: true,
            hardware_supports_dop: true,
            hardware_supports_native_dsd: false,
            prefer_32bit_container: true,
            channel_guard_enabled: true,
            dsd_pcm_target_rate: 176_400,
            supported_sample_rates: Vec::new(),
            sacd_track_no: None,
            cue_path: None,
            start_secs: 0.0,
        }
    }
}

#[inline]
fn should_engage_native_dsd(opts: &DecoderOpenOptions) -> bool {
    if !opts.direct_or_exclusive || !opts.bit_perfect_mode || !opts.hardware_supports_native_dsd {
        return false;
    }
    let mode = opts.dsd_output_mode.trim();
    mode.eq_ignore_ascii_case("native")
        || mode.eq_ignore_ascii_case("dsd_native")
        || mode.eq_ignore_ascii_case("native_dsd")
}

#[inline]
fn detect_symphonia_codec_depth(codec: CodecType, header_bps: u16) -> (u16, bool) {
    match codec {
        CODEC_TYPE_PCM_F32LE | CODEC_TYPE_PCM_F32BE => (32, true),
        CODEC_TYPE_PCM_F64LE | CODEC_TYPE_PCM_F64BE => (64, true),
        CODEC_TYPE_PCM_S32LE | CODEC_TYPE_PCM_S32BE => {
            (if header_bps > 0 { header_bps } else { 32 }, false)
        }
        CODEC_TYPE_PCM_S24LE | CODEC_TYPE_PCM_S24BE => {
            (if header_bps > 0 { header_bps } else { 24 }, false)
        }
        CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S16BE => {
            (if header_bps > 0 { header_bps } else { 16 }, false)
        }
        CODEC_TYPE_PCM_S8 | CODEC_TYPE_PCM_U8 => (8, false),
        _ => (if header_bps > 0 { header_bps } else { 24 }, false),
    }
}

const MAX_CONSECUTIVE_SYMPHONIA_PACKET_ERRORS: u32 = 64;

struct SymphoniaStream {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    channels: u16,
    output_format: OutputSampleFormat,
    time_base: Option<symphonia::core::units::TimeBase>,
    duration_secs: f64,
    current_frame: u64,
    skip_frames_remaining: u64,
    staging: Vec<u8>,
    staging_pos: usize,
    eof: bool,
    consecutive_packet_errors: u32,
    recovered_packet_warnings: u32,
    last_peaks_dbfs: (f32, f32),
}

fn effective_audio_extension(path: &Path) -> String {
    let raw_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if raw_ext == "part" {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if let Some(inner) = Path::new(stem)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
            {
                return inner;
            }
        }
    }
    raw_ext
}

impl SymphoniaStream {
    fn open(
        path: &Path,
        prefer_32bit_container: bool,
        channel_guard_enabled: bool,
    ) -> AppResult<(Self, DecoderSpec)> {
        let ext_lower = effective_audio_extension(path);
        if matches!(ext_lower.as_str(), "ape" | "wv" | "opus") {
            return Err(AppError::AudioEngineUnavailable(
                UNSUPPORTED_COMPRESSED_CODEC_MSG.into(),
            ));
        }

        let (file_len, mss) =
            if let Some(prog_reader) = crate::audio::progressive_source::open_active_progressive_reader(path) {
                let len = prog_reader.total_bytes();
                (len, MediaSourceStream::new(Box::new(prog_reader), Default::default()))
            } else {
                let file = match File::open(path) {
                    Ok(f) => f,
                    Err(first_err) => {
                        let fallback = path
                            .to_str()
                            .and_then(|s| s.strip_suffix(".part"))
                            .map(Path::new);
                        if let Some(promoted) = fallback {
                            File::open(promoted).map_err(|_| {
                                AppError::Io(format!(
                                    "Failed to open audio file '{}': {first_err}",
                                    path.display()
                                ))
                            })?
                        } else {
                            return Err(AppError::Io(format!(
                                "Failed to open audio file '{}': {first_err}",
                                path.display()
                            )));
                        }
                    }
                };
                let len = file.metadata().map(|m| m.len()).unwrap_or(0);
                (len, MediaSourceStream::new(Box::new(file), Default::default()))
            };

        let mut hint = Hint::new();
        if !ext_lower.is_empty() {
            hint.with_extension(&ext_lower);
        }

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|e| {
                AppError::AudioEngineUnavailable(format!(
                    "Symphonia probe failed for '{}': {e}",
                    path.display()
                ))
            })?;

        let format = probed.format;
        let track = format
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .ok_or_else(|| {
                AppError::AudioEngineUnavailable(format!(
                    "No supported audio track found in '{}'",
                    path.display()
                ))
            })?;

        let track_id = track.id;
        let params = track.codec_params.clone();
        if params.codec == CODEC_TYPE_OPUS {
            return Err(AppError::AudioEngineUnavailable(
                UNSUPPORTED_COMPRESSED_CODEC_MSG.into(),
            ));
        }
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| {
                AppError::AudioEngineUnavailable(format!(
                    "Symphonia decoder init failed for '{}': {e}",
                    path.display()
                ))
            })?;

        let sample_rate = params.sample_rate.unwrap_or(44_100).max(1);
        let source_channels = params
            .channels
            .map(|c| c.count() as u16)
            .unwrap_or(2)
            .max(1);

        // 1ch Mono -> lossless dual-mono [M, M] stereo so Android Direct HAL stays in stereo bypass.
        // >2ch (e.g. 5.1ch) -> 0.0 dB Front L/R direct pass-through (zero -3 dB downmix scaling).
        let (output_channels, channel_guard_triggered) = if source_channels == 1 {
            (2u16, false)
        } else if source_channels > 2 && channel_guard_enabled {
            (2u16, true)
        } else {
            (source_channels, false)
        };

        let header_bps = params.bits_per_sample.unwrap_or(0) as u16;
        let (source_bit_depth, is_float) = detect_symphonia_codec_depth(params.codec, header_bps);

        let output_format = if prefer_32bit_container || source_bit_depth > 24 || is_float {
            OutputSampleFormat::Pcm32Le
        } else if source_bit_depth > 0 && source_bit_depth <= 16 {
            OutputSampleFormat::Pcm16Le
        } else {
            OutputSampleFormat::Pcm24PackedLe
        };

        let duration_secs = match (params.n_frames, params.time_base) {
            (Some(frames), Some(tb)) => {
                let t = tb.calc_time(frames);
                (t.seconds as f64) + t.frac
            }
            (Some(frames), None) => (frames as f64) / (sample_rate as f64),
            _ => 0.0,
        };

        let bitrate_kbps = if duration_secs > 0.0 && file_len > 0 {
            (((file_len as f64) * 8.0) / duration_secs / 1000.0).round() as u32
        } else {
            ((sample_rate as u64)
                .saturating_mul(source_bit_depth as u64)
                .saturating_mul(source_channels as u64)
                / 1000) as u32
        };

        let codec = match ext_lower.as_str() {
            "flac" => "FLAC".to_string(),
            "wav" if is_float => format!("WAV/{}f", source_bit_depth),
            "wav" => "WAV".to_string(),
            "aiff" | "aif" if is_float => format!("AIFF/{}f", source_bit_depth),
            "aiff" | "aif" => "AIFF".to_string(),
            "alac" => "ALAC".to_string(),
            "m4a" => "ALAC/M4A".to_string(),
            "mp3" => "MP3".to_string(),
            "ogg" => "OGG".to_string(),
            _ if is_float => format!("PCM/{}f", source_bit_depth),
            _ => "PCM".to_string(),
        };

        let decoder_name = "无损 PCM 解码".to_string();

        let bytes_per_frame = (output_channels as usize) * output_format.bytes_per_sample();
        let spec = DecoderSpec {
            codec,
            decoder_name,
            source_sample_rate: sample_rate,
            output_sample_rate: sample_rate,
            source_bit_depth,
            output_bit_depth: output_format.bit_depth(),
            channels: output_channels,
            source_channels,
            channel_guard_triggered,
            output_format,
            duration_secs,
            bitrate_kbps,
            is_dsd: false,
            is_dop: false,
            bytes_per_frame,
        };

        let stream = Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels: output_channels,
            output_format,
            time_base: params.time_base,
            duration_secs,
            current_frame: 0,
            skip_frames_remaining: 0,
            staging: Vec::with_capacity(65_536),
            staging_pos: 0,
            eof: false,
            consecutive_packet_errors: 0,
            recovered_packet_warnings: 0,
            last_peaks_dbfs: (-96.0, -96.0),
        };

        Ok((stream, spec))
    }

    fn current_position_secs(&self) -> f64 {
        let buffered_frames = self
            .staging
            .len()
            .saturating_sub(self.staging_pos)
            / ((self.channels as usize) * self.output_format.bytes_per_sample()).max(1);
        let played_frames = self
            .current_frame
            .saturating_add(self.skip_frames_remaining)
            .saturating_sub(buffered_frames as u64);
        (played_frames as f64) / (self.sample_rate as f64)
    }

    fn seek_secs(&mut self, target_secs: f64) -> AppResult<f64> {
        let raw_clamped = if target_secs.is_finite() && target_secs > 0.0 {
            target_secs
        } else {
            0.0
        };
        let clamped = if self.duration_secs > 0.0 && raw_clamped > self.duration_secs {
            self.duration_secs
        } else {
            raw_clamped
        };
        let whole = clamped.trunc() as u64;
        let frac = clamped - (whole as f64);
        let seek_res = self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: Time::new(whole, frac),
                track_id: Some(self.track_id),
            },
        );
        self.decoder.reset();
        self.staging.clear();
        self.staging_pos = 0;
        self.eof = false;
        self.skip_frames_remaining = 0;
        self.consecutive_packet_errors = 0;

        match seek_res {
            Ok(seeked) => {
                if let Some(tb) = self.time_base {
                    let t = tb.calc_time(seeked.actual_ts);
                    let secs = (t.seconds as f64) + t.frac;
                    self.current_frame = (secs * self.sample_rate as f64).round() as u64;
                } else {
                    self.current_frame = seeked.actual_ts;
                }
                let target_frame = (clamped * self.sample_rate as f64).round() as u64;
                self.skip_frames_remaining = target_frame.saturating_sub(self.current_frame);
                Ok(self.current_position_secs())
            }
            Err(SymphoniaError::SeekError(_)) => Ok(self.current_position_secs()),
            Err(e) => Err(AppError::AudioEngineUnavailable(format!(
                "Symphonia seek failed: {e}"
            ))),
        }
    }

    /// Decode the next audio packet directly from Symphonia's planar `AudioBufferRef`
    /// without an intermediate `SampleBuffer<i32>` copy. Writes straight into `direct_out`
    /// when it fits; otherwise spills into `self.staging` and returns `Ok(0)`.
    fn decode_next_packet_direct(
        &mut self,
        direct_out: &mut [u8],
    ) -> AppResult<(usize, f32, f32)> {
        self.staging.clear();
        self.staging_pos = 0;

        loop {
            let packet = match self.format.next_packet() {
                Ok(pkt) => pkt,
                Err(SymphoniaError::IoError(ref err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof = true;
                    self.skip_frames_remaining = 0;
                    return Ok((0, 0.0, 0.0));
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(SymphoniaError::DecodeError(msg)) => {
                    self.consecutive_packet_errors =
                        self.consecutive_packet_errors.saturating_add(1);
                    self.recovered_packet_warnings =
                        self.recovered_packet_warnings.saturating_add(1);
                    if self.consecutive_packet_errors > MAX_CONSECUTIVE_SYMPHONIA_PACKET_ERRORS {
                        return Err(AppError::AudioEngineUnavailable(format!(
                            "Symphonia packet read exceeded {MAX_CONSECUTIVE_SYMPHONIA_PACKET_ERRORS} consecutive corrupt frames: {msg}"
                        )));
                    }
                    self.decoder.reset();
                    continue;
                }
                Err(e) => {
                    return Err(AppError::AudioEngineUnavailable(format!(
                        "Symphonia packet read error: {e}"
                    )));
                }
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(SymphoniaError::DecodeError(msg)) => {
                    self.consecutive_packet_errors =
                        self.consecutive_packet_errors.saturating_add(1);
                    self.recovered_packet_warnings =
                        self.recovered_packet_warnings.saturating_add(1);
                    if self.consecutive_packet_errors > MAX_CONSECUTIVE_SYMPHONIA_PACKET_ERRORS {
                        return Err(AppError::AudioEngineUnavailable(format!(
                            "Symphonia decode exceeded {MAX_CONSECUTIVE_SYMPHONIA_PACKET_ERRORS} consecutive corrupt packets: {msg}"
                        )));
                    }
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(SymphoniaError::IoError(ref err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof = true;
                    self.skip_frames_remaining = 0;
                    return Ok((0, 0.0, 0.0));
                }
                Err(e) => {
                    return Err(AppError::AudioEngineUnavailable(format!(
                        "Symphonia decode error: {e}"
                    )));
                }
            };

            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            self.consecutive_packet_errors = 0;

            let skip = self.skip_frames_remaining.min(frames as u64) as usize;
            if skip > 0 {
                self.skip_frames_remaining -= skip as u64;
                self.current_frame = self.current_frame.saturating_add(skip as u64);
                if skip == frames {
                    continue;
                }
            }

            let keep_frames = frames - skip;
            let dst_ch = self.channels as usize;
            let packet_bytes = keep_frames * dst_ch * self.output_format.bytes_per_sample();
            self.current_frame = self.current_frame.saturating_add(keep_frames as u64);

            if direct_out.len() >= packet_bytes {
                let (peak_l, peak_r) = pack_audio_buffer_ref_direct(
                    decoded,
                    skip,
                    dst_ch,
                    self.output_format,
                    &mut direct_out[..packet_bytes],
                );
                return Ok((packet_bytes, peak_l, peak_r));
            } else {
                self.staging.resize(packet_bytes, 0);
                let (peak_l, peak_r) = pack_audio_buffer_ref_direct(
                    decoded,
                    skip,
                    dst_ch,
                    self.output_format,
                    &mut self.staging[..packet_bytes],
                );
                return Ok((0, peak_l, peak_r));
            }
        }
    }

    fn pull_bytes(&mut self, out: &mut [u8]) -> AppResult<usize> {
        let frame_bytes = (self.channels as usize) * self.output_format.bytes_per_sample();
        if frame_bytes == 0 || out.len() < frame_bytes {
            return Ok(0);
        }
        let max_aligned = (out.len() / frame_bytes) * frame_bytes;
        let mut written = 0usize;
        let mut max_peak_l: f32 = 0.0;
        let mut max_peak_r: f32 = 0.0;
        let mut had_staged_drain = false;

        while written < max_aligned {
            if self.staging_pos < self.staging.len() {
                let avail = self.staging.len() - self.staging_pos;
                let take = avail.min(max_aligned - written);
                out[written..written + take]
                    .copy_from_slice(&self.staging[self.staging_pos..self.staging_pos + take]);
                self.staging_pos += take;
                written += take;
                had_staged_drain = true;
            } else if self.eof {
                break;
            } else {
                let (direct_written, pl, pr) =
                    self.decode_next_packet_direct(&mut out[written..max_aligned])?;
                if pl > max_peak_l {
                    max_peak_l = pl;
                }
                if pr > max_peak_r {
                    max_peak_r = pr;
                }
                if direct_written > 0 {
                    written += direct_written;
                } else if self.eof {
                    break;
                }
            }
        }

        if written > 0 {
            if !had_staged_drain || max_peak_l > 0.0 || max_peak_r > 0.0 {
                self.last_peaks_dbfs = (linear_to_dbfs(max_peak_l), linear_to_dbfs(max_peak_r));
            }
        } else {
            self.last_peaks_dbfs = (-96.0, -96.0);
        }

        Ok(written)
    }
}

/// Lossless `16-bit -> 32-bit` MSB-aligned integer promotion (`(sample_i16 as i32) << 16`, `0.0 dB` bit-exact).
#[inline]
pub const fn promote_s16_to_s32_bit_exact(sample_i16: i16) -> i32 {
    (sample_i16 as i32) << 16
}

/// Lossless `24-bit -> 32-bit` MSB-aligned integer promotion (`sample_i24 << 8`, `0.0 dB` bit-exact).
#[inline]
pub const fn promote_s24_to_s32_bit_exact(sample_i24: i32) -> i32 {
    sample_i24 << 8
}

/// Losslessly widen a buffer of `Pcm16Le` samples (`[lo, hi]`) into `Pcm32Le` (`[0, 0, lo, hi]`)
/// with zero gain change (`0.0 dB`) and zero dithering.
pub fn promote_pcm16le_to_pcm32le(src_pcm16le: &[u8], out: &mut Vec<u8>) {
    let samples = src_pcm16le.len() / 2;
    out.reserve(samples * 4);
    for pair in src_pcm16le.chunks_exact(2) {
        let s16 = i16::from_le_bytes([pair[0], pair[1]]);
        let s32 = promote_s16_to_s32_bit_exact(s16);
        out.extend_from_slice(&s32.to_le_bytes());
    }
}

/// Losslessly widen a buffer of `Pcm16Le` samples (`[lo, hi]`) into `Pcm24PackedLe` (`[0, lo, hi]`)
/// with zero gain change (`0.0 dB`) and zero dithering.
pub fn promote_pcm16le_to_pcm24packed_le(src_pcm16le: &[u8], out: &mut Vec<u8>) {
    let samples = src_pcm16le.len() / 2;
    out.reserve(samples * 3);
    for pair in src_pcm16le.chunks_exact(2) {
        out.extend_from_slice(&[0x00, pair[0], pair[1]]);
    }
}

/// Losslessly widen a buffer of 24-bit packed LE samples (`Pcm24PackedLe` or `Dop24PackedLe`,
/// `[b0, b1, b2]`) into 32-bit MSB-aligned LE (`Pcm32Le` or `Dop32Le`, `[0, b0, b1, b2]`).
pub fn promote_pcm24packed_to_pcm32le(src_pcm24le: &[u8], out: &mut Vec<u8>) {
    let samples = src_pcm24le.len() / 3;
    out.reserve(samples * 4);
    for tri in src_pcm24le.chunks_exact(3) {
        out.extend_from_slice(&[0x00, tri[0], tri[1], tri[2]]);
    }
}

#[inline]
fn f64_to_s32_fullscale(v: f64) -> i32 {
    if v.is_nan() {
        return 0;
    }
    if v >= 1.0 {
        i32::MAX
    } else if v <= -1.0 {
        i32::MIN
    } else {
        (v * 2_147_483_648.0)
            .round()
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32
    }
}

#[inline]
fn write_s32_sample_bytes(s32: i32, fmt: OutputSampleFormat, dst: &mut [u8]) -> usize {
    match fmt {
        OutputSampleFormat::Pcm16Le => {
            let s16 = (s32 >> 16) as i16;
            dst[..2].copy_from_slice(&s16.to_le_bytes());
            2
        }
        OutputSampleFormat::Pcm24PackedLe | OutputSampleFormat::Dop24PackedLe => {
            let bytes = s32.to_le_bytes();
            dst[0] = bytes[1];
            dst[1] = bytes[2];
            dst[2] = bytes[3];
            3
        }
        OutputSampleFormat::Pcm32Le
        | OutputSampleFormat::Dop32Le
        | OutputSampleFormat::DsdNativeUac32 => {
            dst[..4].copy_from_slice(&s32.to_le_bytes());
            4
        }
    }
}

/// Bit-exact direct planar-to-interleaved packer reading straight from Symphonia `AudioBufferRef`.
///
/// Channel guarantees (REDLINE #0: zero EQ, zero `-3 dB` / `0.7071` downmix scaling):
/// - `1ch` Mono -> lossless dual-mono `[M, M]` when `dst_ch == 2`.
/// - `2ch` Stereo -> bit-exact `[L, R]`.
/// - `> 2ch` -> `0.0 dB` Front L/R (`chan(0)`, `chan(1)`) when `dst_ch == 2`.
fn pack_audio_buffer_ref_direct(
    decoded: AudioBufferRef<'_>,
    start_frame: usize,
    dst_ch: usize,
    fmt: OutputSampleFormat,
    dst: &mut [u8],
) -> (f32, f32) {
    let mut peak_l: f32 = 0.0;
    let mut peak_r: f32 = 0.0;

    macro_rules! pack_with {
        ($buf:expr, $conv:expr) => {{
            let buf = $buf;
            let src_ch = buf.spec().channels.count().max(1);
            let frames = buf.frames();
            let first = start_frame.min(frames);
            let mut offset = 0usize;
            for f in first..frames {
                for ch in 0..dst_ch {
                    let s_idx = if src_ch == 1 { 0 } else { ch.min(src_ch - 1) };
                    let s32: i32 = ($conv)(buf.chan(s_idx)[f]);
                    let amp = (s32.unsigned_abs() as f32) / 2_147_483_648.0;
                    if ch == 0 && amp > peak_l {
                        peak_l = amp;
                    } else if ch == 1 && amp > peak_r {
                        peak_r = amp;
                    }
                    offset += write_s32_sample_bytes(s32, fmt, &mut dst[offset..]);
                }
            }
        }};
    }

    match decoded {
        AudioBufferRef::S32(b) => pack_with!(b, |s: i32| s),
        AudioBufferRef::S24(b) => pack_with!(b, |s: symphonia::core::sample::i24| s.inner() << 8),
        AudioBufferRef::S16(b) => pack_with!(b, |s: i16| (s as i32) << 16),
        AudioBufferRef::S8(b) => pack_with!(b, |s: i8| (s as i32) << 24),
        AudioBufferRef::U8(b) => pack_with!(b, |s: u8| ((s as i32) - 128) << 24),
        AudioBufferRef::U16(b) => pack_with!(b, |s: u16| ((s as i32) - 32_768) << 16),
        AudioBufferRef::U24(b) => {
            pack_with!(b, |s: symphonia::core::sample::u24| ((s.inner() as i32)
                - 8_388_608)
                << 8)
        }
        AudioBufferRef::U32(b) => pack_with!(b, |s: u32| (s ^ 0x8000_0000) as i32),
        AudioBufferRef::F32(b) => pack_with!(b, |s: f32| f64_to_s32_fullscale(s as f64)),
        AudioBufferRef::F64(b) => pack_with!(b, |s: f64| f64_to_s32_fullscale(s)),
    }

    if dst_ch == 1 {
        peak_r = peak_l;
    }
    (peak_l, peak_r)
}

enum DecoderBackend {
    Symphonia(Box<SymphoniaStream>),
    Rf64 {
        stream: Rf64PcmStream,
        format: OutputSampleFormat,
    },
    Dop {
        stream: DopDirectStream,
        packing: DopPackingFormat,
    },
    DsdNativeUac32(DsdNativeUac32Stream),
    DsdPcm {
        stream: DsdPcmDirectStream,
        prefer_32bit: bool,
    },
    Sacd(SacdDirectTrackStream),
}

/// Unified bit-exact streaming audio decoder for all PCM, RF64/BW64 WAV, DSD, and SACD `.iso` formats.
pub struct AudioDecoder {
    backend: DecoderBackend,
    spec: DecoderSpec,
    peak_l_dbfs: f32,
    peak_r_dbfs: f32,
}

impl AudioDecoder {
    /// Open any supported lossless or audio file (`FLAC`, `WAV`, `RF64/BW64 WAV`, `AIFF`,
    /// `ALAC/M4A`, `MP3`, `OGG`, `DSF`, `DFF`, Scarlett Book SACD `.iso`).
    pub fn open(path: &Path, opts: &DecoderOpenOptions) -> AppResult<Self> {
        let ext = effective_audio_extension(path);

        let sacd_track = opts
            .sacd_track_no
            .or_else(|| parse_sacd_track_uri(opts.cue_path.as_deref()));

        let mut decoder = if ext == "iso" && (sacd_track.is_some() || is_sacd_iso_file(path)) {
            let track_no = sacd_track.unwrap_or(1);
            let engage_native = should_engage_native_dsd(opts);
            let engage_dop = !engage_native
                && should_engage_dop(
                    &opts.dsd_output_mode,
                    opts.direct_or_exclusive,
                    opts.bit_perfect_mode,
                    opts.hardware_supports_dop,
                );
            let mode = if engage_native {
                SacdDirectMode::NativeUac32
            } else if engage_dop {
                let packing = if opts.prefer_32bit_container {
                    DopPackingFormat::Aligned32Le
                } else {
                    DopPackingFormat::Packed24Le
                };
                SacdDirectMode::Dop(packing)
            } else {
                let resolved_rate = resolve_auto_dsd_pcm_rate(
                    2_822_400,
                    opts.dsd_pcm_target_rate,
                    &opts.supported_sample_rates,
                );
                SacdDirectMode::PcmFir64 {
                    target_rate: resolved_rate,
                    prefer_32bit: opts.prefer_32bit_container,
                }
            };

            let sacd = SacdDirectTrackStream::open(path, track_no, mode)?;
            let out_fmt = match mode {
                SacdDirectMode::NativeUac32 => OutputSampleFormat::DsdNativeUac32,
                SacdDirectMode::Dop(DopPackingFormat::Packed24Le) => {
                    OutputSampleFormat::Dop24PackedLe
                }
                SacdDirectMode::Dop(DopPackingFormat::Aligned32Le) => OutputSampleFormat::Dop32Le,
                SacdDirectMode::PcmFir64 {
                    prefer_32bit: true, ..
                } => OutputSampleFormat::Pcm32Le,
                SacdDirectMode::PcmFir64 {
                    prefer_32bit: false,
                    ..
                } => OutputSampleFormat::Pcm24PackedLe,
            };
            let src_sr = sacd.source_sample_rate();
            let out_sr = sacd.output_sample_rate();
            let duration = sacd.duration_secs();
            let is_dop = sacd.is_dop();
            let is_native = sacd.is_native_dsd();
            let spec = DecoderSpec {
                codec: dsd_tier_label(src_sr).to_string(),
                decoder_name: if is_native {
                    "原生 1-bit DSD".to_string()
                } else if is_dop {
                    "DoP v1.1 封装".to_string()
                } else {
                    "64 阶线性相位 FIR".to_string()
                },
                source_sample_rate: src_sr,
                output_sample_rate: out_sr,
                source_bit_depth: 1,
                output_bit_depth: out_fmt.bit_depth(),
                channels: 2,
                source_channels: 2,
                channel_guard_triggered: false,
                output_format: out_fmt,
                duration_secs: duration,
                bitrate_kbps: ((src_sr as u64) * 2 / 1000) as u32,
                is_dsd: true,
                is_dop,
                bytes_per_frame: 2 * out_fmt.bytes_per_sample(),
            };
            Self {
                backend: DecoderBackend::Sacd(sacd),
                spec,
                peak_l_dbfs: -96.0,
                peak_r_dbfs: -96.0,
            }
        } else if ext == "dsf" || ext == "dff" {
            let (dsd_reader, source) = open_and_parse_dsd_source_reader(path)?;
            let src_sr = source.dsd_sample_rate;
            let src_channels = source.channels;
            let bitrate_kbps = ((src_sr as u64) * (src_channels as u64) / 1000) as u32;

            let engage_native = should_engage_native_dsd(opts) && (src_sr % 32 == 0);
            let dop_rate_ok = dop_pcm_sample_rate(src_sr).is_ok();
            let engage_dop = !engage_native
                && dop_rate_ok
                && should_engage_dop(
                    &opts.dsd_output_mode,
                    opts.direct_or_exclusive,
                    opts.bit_perfect_mode,
                    opts.hardware_supports_dop,
                );

            if engage_native {
                let stream = DsdNativeUac32Stream::from_source_with_reader(source, dsd_reader)?;
                let out_sr = stream.uac32_sample_rate();
                let out_ch = stream.channels();
                let bytes_per_frame = stream.bytes_per_frame();
                let duration = stream.duration_secs();
                let spec = DecoderSpec {
                    codec: dsd_tier_label(src_sr).to_string(),
                    decoder_name: "原生 1-bit DSD".to_string(),
                    source_sample_rate: src_sr,
                    output_sample_rate: out_sr,
                    source_bit_depth: 1,
                    output_bit_depth: 32,
                    channels: out_ch,
                    source_channels: src_channels,
                    channel_guard_triggered: false,
                    output_format: OutputSampleFormat::DsdNativeUac32,
                    duration_secs: duration,
                    bitrate_kbps,
                    is_dsd: true,
                    is_dop: false,
                    bytes_per_frame,
                };
                Self {
                    backend: DecoderBackend::DsdNativeUac32(stream),
                    spec,
                    peak_l_dbfs: -96.0,
                    peak_r_dbfs: -96.0,
                }
            } else if engage_dop {
                let packing = if opts.prefer_32bit_container {
                    DopPackingFormat::Aligned32Le
                } else {
                    DopPackingFormat::Packed24Le
                };
                let out_fmt = match packing {
                    DopPackingFormat::Packed24Le => OutputSampleFormat::Dop24PackedLe,
                    DopPackingFormat::Aligned32Le => OutputSampleFormat::Dop32Le,
                };
                let dop_sr = source.dop_pcm_sample_rate;
                let duration = source.duration_secs;
                let stream = DopDirectStream::from_source_with_reader(source, dsd_reader);
                let spec = DecoderSpec {
                    codec: dsd_tier_label(src_sr).to_string(),
                    decoder_name: "DoP v1.1 封装".to_string(),
                    source_sample_rate: src_sr,
                    output_sample_rate: dop_sr,
                    source_bit_depth: 1,
                    output_bit_depth: out_fmt.bit_depth(),
                    channels: src_channels,
                    source_channels: src_channels,
                    channel_guard_triggered: false,
                    output_format: out_fmt,
                    duration_secs: duration,
                    bitrate_kbps,
                    is_dsd: true,
                    is_dop: true,
                    bytes_per_frame: (src_channels as usize) * out_fmt.bytes_per_sample(),
                };
                Self {
                    backend: DecoderBackend::Dop { stream, packing },
                    spec,
                    peak_l_dbfs: -96.0,
                    peak_r_dbfs: -96.0,
                }
            } else {
                let resolved_rate = resolve_auto_dsd_pcm_rate(
                    src_sr,
                    opts.dsd_pcm_target_rate,
                    &opts.supported_sample_rates,
                );
                let stream =
                    DsdPcmDirectStream::from_source_with_reader(source, dsd_reader, resolved_rate)?;
                let out_sr = stream.output_sample_rate();
                let duration = stream.duration_secs();
                let out_fmt = if opts.prefer_32bit_container {
                    OutputSampleFormat::Pcm32Le
                } else {
                    OutputSampleFormat::Pcm24PackedLe
                };
                let spec = DecoderSpec {
                    codec: dsd_tier_label(src_sr).to_string(),
                    decoder_name: "64 阶线性相位 FIR".to_string(),
                    source_sample_rate: src_sr,
                    output_sample_rate: out_sr,
                    source_bit_depth: 1,
                    output_bit_depth: out_fmt.bit_depth(),
                    channels: src_channels,
                    source_channels: src_channels,
                    channel_guard_triggered: false,
                    output_format: out_fmt,
                    duration_secs: duration,
                    bitrate_kbps,
                    is_dsd: true,
                    is_dop: false,
                    bytes_per_frame: (src_channels as usize) * out_fmt.bytes_per_sample(),
                };
                Self {
                    backend: DecoderBackend::DsdPcm {
                        stream,
                        prefer_32bit: opts.prefer_32bit_container,
                    },
                    spec,
                    peak_l_dbfs: -96.0,
                    peak_r_dbfs: -96.0,
                }
            }
        } else if is_rf64_or_bw64_wav(path) {
            let stream = Rf64PcmStream::open(path, opts.channel_guard_enabled)
                .map_err(AppError::AudioEngineUnavailable)?;
            let meta = stream.meta().clone();
            let out_fmt = if opts.prefer_32bit_container || meta.bits_per_sample > 24 || meta.is_float
            {
                OutputSampleFormat::Pcm32Le
            } else if meta.bits_per_sample <= 16 {
                OutputSampleFormat::Pcm16Le
            } else {
                OutputSampleFormat::Pcm24PackedLe
            };
            let out_ch = stream.output_channels();
            let guard_triggered = stream.channel_guard_triggered();
            let codec = if meta.is_float {
                format!("WAV/{}f", meta.bits_per_sample)
            } else {
                "WAV".to_string()
            };
            let decoder_name = "无损 PCM 解码".to_string();
            let bitrate_kbps = ((meta.sample_rate as u64)
                .saturating_mul(meta.bits_per_sample as u64)
                .saturating_mul(meta.channels as u64)
                / 1000) as u32;
            let spec = DecoderSpec {
                codec,
                decoder_name,
                source_sample_rate: meta.sample_rate,
                output_sample_rate: meta.sample_rate,
                source_bit_depth: meta.bits_per_sample,
                output_bit_depth: out_fmt.bit_depth(),
                channels: out_ch,
                source_channels: meta.channels,
                channel_guard_triggered: guard_triggered,
                output_format: out_fmt,
                duration_secs: meta.duration_secs,
                bitrate_kbps,
                is_dsd: false,
                is_dop: false,
                bytes_per_frame: (out_ch as usize) * out_fmt.bytes_per_sample(),
            };
            Self {
                backend: DecoderBackend::Rf64 {
                    stream,
                    format: out_fmt,
                },
                spec,
                peak_l_dbfs: -96.0,
                peak_r_dbfs: -96.0,
            }
        } else {
            let (sym, spec) = SymphoniaStream::open(
                path,
                opts.prefer_32bit_container,
                opts.channel_guard_enabled,
            )?;
            Self {
                backend: DecoderBackend::Symphonia(Box::new(sym)),
                spec,
                peak_l_dbfs: -96.0,
                peak_r_dbfs: -96.0,
            }
        };

        if opts.start_secs.is_finite() && opts.start_secs > 0.0 {
            let _ = decoder.seek_secs(opts.start_secs);
        }

        Ok(decoder)
    }

    pub fn spec(&self) -> &DecoderSpec {
        &self.spec
    }

    pub fn duration_secs(&self) -> f64 {
        self.spec.duration_secs
    }

    pub fn current_position_secs(&self) -> f64 {
        match &self.backend {
            DecoderBackend::Symphonia(s) => s.current_position_secs(),
            DecoderBackend::Rf64 { stream, .. } => stream.current_position_secs(),
            DecoderBackend::Dop { stream, .. } => stream.current_position_secs(),
            DecoderBackend::DsdNativeUac32(stream) => stream.current_position_secs(),
            DecoderBackend::DsdPcm { stream, .. } => stream.current_position_secs(),
            DecoderBackend::Sacd(s) => s.current_position_secs(),
        }
    }

    pub fn is_eof(&self) -> bool {
        match &self.backend {
            DecoderBackend::Symphonia(s) => s.eof && s.staging_pos >= s.staging.len(),
            DecoderBackend::Rf64 { stream, .. } => stream.is_eof(),
            DecoderBackend::Dop { stream, .. } => stream.is_eof(),
            DecoderBackend::DsdNativeUac32(stream) => stream.is_eof(),
            DecoderBackend::DsdPcm { stream, .. } => stream.is_eof(),
            DecoderBackend::Sacd(s) => s.is_eof(),
        }
    }

    /// Seek directly to `secs` seconds and return the actual landed position in seconds.
    pub fn seek_secs(&mut self, secs: f64) -> AppResult<f64> {
        let landed = match &mut self.backend {
            DecoderBackend::Symphonia(s) => s.seek_secs(secs)?,
            DecoderBackend::Rf64 { stream, .. } => stream
                .seek_secs(secs)
                .map_err(AppError::AudioEngineUnavailable)?,
            DecoderBackend::Dop { stream, .. } => stream.seek_secs(secs),
            DecoderBackend::DsdNativeUac32(stream) => stream.seek_secs(secs),
            DecoderBackend::DsdPcm { stream, .. } => stream.seek_secs(secs),
            DecoderBackend::Sacd(s) => s.seek_secs(secs),
        };
        self.peak_l_dbfs = -96.0;
        self.peak_r_dbfs = -96.0;
        Ok(landed)
    }

    /// Pull decoded bit-exact PCM, DoP, or native UAC32 DSD bytes directly into `out`. Returns `0` on EOF.
    /// Simultaneously updates read-only peak telemetry without modifying a single sample.
    pub fn pull_bytes(&mut self, out: &mut [u8]) -> AppResult<usize> {
        let (written, peaks) = match &mut self.backend {
            DecoderBackend::Symphonia(s) => {
                let n = s.pull_bytes(out)?;
                (n, s.last_peaks_dbfs)
            }
            DecoderBackend::Rf64 { stream, format } => {
                let res = match format {
                    OutputSampleFormat::Pcm16Le => stream.read_s16_le_bytes(out),
                    OutputSampleFormat::Pcm24PackedLe => stream.read_s24_packed_le_bytes(out),
                    _ => stream.read_s32_le_bytes(out),
                };
                let n = res.map_err(AppError::AudioEngineUnavailable)?;
                (n, stream.last_peaks_dbfs())
            }
            DecoderBackend::Dop { stream, packing } => {
                let n = stream.read_dop_bytes(out, *packing)?;
                (n, stream.last_peaks_dbfs())
            }
            DecoderBackend::DsdNativeUac32(stream) => {
                let n = stream.read_native_uac32_bytes(out)?;
                (n, stream.last_peaks_dbfs())
            }
            DecoderBackend::DsdPcm {
                stream,
                prefer_32bit,
            } => {
                let n = stream.read_pcm_bytes(out, *prefer_32bit)?;
                (n, stream.last_peaks_dbfs())
            }
            DecoderBackend::Sacd(s) => {
                let n = s.pull_bytes(out)?;
                (n, s.last_peaks_dbfs())
            }
        };

        if written > 0 {
            self.peak_l_dbfs = peaks.0;
            self.peak_r_dbfs = peaks.1;
        } else {
            self.peak_l_dbfs = -96.0;
            self.peak_r_dbfs = -96.0;
        }

        Ok(written)
    }

    /// Snapshot live DSD FIR shift-register history & DoP parity for click-free gapless handoff.
    #[inline]
    pub fn take_dsd_fir_state(&self) -> Option<DsdFirStateSnapshot> {
        match &self.backend {
            DecoderBackend::Dop { stream, .. } => stream.take_fir_state(),
            DecoderBackend::DsdPcm { stream, .. } => stream.take_fir_state(),
            DecoderBackend::DsdNativeUac32(stream) => stream.take_fir_state(),
            DecoderBackend::Sacd(s) => s.take_fir_state(),
            _ => None,
        }
    }

    /// Restore a previously captured DSD FIR shift-register history & DoP parity snapshot.
    #[inline]
    pub fn restore_dsd_fir_state(&mut self, snap: DsdFirStateSnapshot) {
        match &mut self.backend {
            DecoderBackend::Dop { stream, .. } => stream.restore_fir_state(snap),
            DecoderBackend::DsdPcm { stream, .. } => stream.restore_fir_state(snap),
            DecoderBackend::DsdNativeUac32(stream) => stream.restore_fir_state(snap),
            DecoderBackend::Sacd(s) => s.restore_fir_state(snap),
            _ => {}
        }
    }

    /// Drain remaining group-delay DSD FIR tail frames with `0x69` silence at EOF.
    #[inline]
    pub fn flush_dsd_tail_frames(&mut self) -> Vec<u8> {
        match &mut self.backend {
            DecoderBackend::Dop { stream, .. } => stream.flush_tail_frames(),
            DecoderBackend::DsdPcm { stream, .. } => stream.flush_tail_frames(),
            DecoderBackend::DsdNativeUac32(stream) => stream.flush_tail_frames(),
            DecoderBackend::Sacd(s) => s.flush_tail_frames(),
            _ => Vec::new(),
        }
    }

    /// Read-only left channel peak in dBFS (`-96.0..=0.0`).
    #[inline]
    pub fn peak_l_dbfs(&self) -> f32 {
        self.peak_l_dbfs
    }

    /// Read-only right channel peak in dBFS (`-96.0..=0.0`).
    #[inline]
    pub fn peak_r_dbfs(&self) -> f32 {
        self.peak_r_dbfs
    }

    /// Read-only `(peak_l_dbfs, peak_r_dbfs)` tuple.
    #[inline]
    pub fn peak_telemetry(&self) -> (f32, f32) {
        (self.peak_l_dbfs, self.peak_r_dbfs)
    }

    /// Drain and return the count of non-fatal mid-track corrupt packets skipped since the last check.
    #[inline]
    pub fn take_recovered_packet_warnings(&mut self) -> u32 {
        match &mut self.backend {
            DecoderBackend::Symphonia(s) => {
                let count = s.recovered_packet_warnings;
                s.recovered_packet_warnings = 0;
                count
            }
            _ => 0,
        }
    }

    /// True when this decoder is emitting DoP v1.1 frames and the next wire frame will carry `0xFA`.
    #[inline]
    pub fn next_marker_is_fa(&self) -> bool {
        match &self.backend {
            DecoderBackend::Dop { stream, .. } => stream.next_marker_is_fa(),
            DecoderBackend::Sacd(s) if s.is_dop() => s.next_marker_is_fa(),
            _ => false,
        }
    }

    /// Synchronize the next DoP v1.1 wire-frame marker parity (`false => 0x05`, `true => 0xFA`)
    /// across gapless DSD/SACD track stitches or DoP silence preambles.
    #[inline]
    pub fn set_next_marker_is_fa(&mut self, next_is_fa: bool) {
        match &mut self.backend {
            DecoderBackend::Dop { stream, .. } => stream.set_next_marker_is_fa(next_is_fa),
            DecoderBackend::Sacd(s) => s.set_next_marker_is_fa(next_is_fa),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write_test_wav_24bit(path: &Path, sample_rate: u32, frames: &[(i32, i32)]) {
        let data_bytes = (frames.len() * 6) as u32;
        let riff_size = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 6).to_le_bytes());
        buf.extend_from_slice(&6u16.to_le_bytes());
        buf.extend_from_slice(&24u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for &(l, r) in frames {
            buf.extend_from_slice(&l.to_le_bytes()[0..3]);
            buf.extend_from_slice(&r.to_le_bytes()[0..3]);
        }
        fs::write(path, &buf).unwrap();
    }

    fn write_test_wav_float32(path: &Path, sample_rate: u32, frames: &[(f32, f32)]) {
        let data_bytes = (frames.len() * 8) as u32;
        let riff_size = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&3u16.to_le_bytes()); // WAVE_FORMAT_IEEE_FLOAT
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 8).to_le_bytes());
        buf.extend_from_slice(&8u16.to_le_bytes());
        buf.extend_from_slice(&32u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for &(l, r) in frames {
            buf.extend_from_slice(&l.to_le_bytes());
            buf.extend_from_slice(&r.to_le_bytes());
        }
        fs::write(path, &buf).unwrap();
    }

    fn write_test_wav_mono_16bit(path: &Path, sample_rate: u32, samples: &[i16]) {
        let data_bytes = (samples.len() * 2) as u32;
        let riff_size = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // 1ch Mono
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in samples {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, &buf).unwrap();
    }

    fn write_test_rf64_multichannel(path: &Path, sample_rate: u32, frames: &[[i32; 6]]) {
        let data_bytes = (frames.len() * 6 * 4) as u64;
        let fmt_size: u32 = 40;
        let ds64_size: u32 = 28;
        let total_riff_size = 4u64 + (8 + ds64_size as u64) + (8 + fmt_size as u64) + 8 + data_bytes;
        let mut buf = Vec::with_capacity((total_riff_size + 8) as usize);
        buf.extend_from_slice(b"RF64");
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"ds64");
        buf.extend_from_slice(&ds64_size.to_le_bytes());
        buf.extend_from_slice(&total_riff_size.to_le_bytes());
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        buf.extend_from_slice(&(frames.len() as u64).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&fmt_size.to_le_bytes());
        buf.extend_from_slice(&0xFFFEu16.to_le_bytes());
        buf.extend_from_slice(&6u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 24).to_le_bytes());
        buf.extend_from_slice(&24u16.to_le_bytes());
        buf.extend_from_slice(&32u16.to_le_bytes());
        buf.extend_from_slice(&22u16.to_le_bytes());
        buf.extend_from_slice(&32u16.to_le_bytes());
        buf.extend_from_slice(&0x3Fu32.to_le_bytes()); // 5.1 mask
        buf.extend_from_slice(&[
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
            0x9B, 0x71,
        ]);
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        for f in frames {
            for &s in f {
                buf.extend_from_slice(&s.to_le_bytes());
            }
        }
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn wav_24bit_decodes_bit_exact_with_readonly_peak_telemetry() {
        let tmp = TempDir::new().unwrap();
        let wav = tmp.path().join("master_24_96.wav");
        let frames: Vec<(i32, i32)> = vec![
            (0x12_34_56, -0x01_02_03),
            (0x40_00_00, 0x20_00_00),
            (-0x40_00_00, -0x20_00_00),
            (0x00_00_01, -0x00_00_01),
        ];
        write_test_wav_24bit(&wav, 96_000, &frames);

        let default_opts = DecoderOpenOptions::default();
        assert!(default_opts.prefer_32bit_container);
        assert!(default_opts.channel_guard_enabled);
        let mut dec32 = AudioDecoder::open(&wav, &default_opts).unwrap();
        assert_eq!(dec32.spec().output_format, OutputSampleFormat::Pcm32Le);
        assert_eq!(dec32.spec().output_bit_depth, 32);
        assert_eq!(dec32.spec().bytes_per_frame, 8);
        assert_eq!(dec32.spec().output_sample_rate, 96_000);
        assert_eq!(dec32.spec().channels, 2);
        assert_eq!(dec32.spec().source_channels, 2);
        assert!(!dec32.spec().channel_guard_triggered);

        let mut out32 = vec![0u8; 64];
        let n32 = dec32.pull_bytes(&mut out32).unwrap();
        assert_eq!(n32, frames.len() * 8);
        for (idx, &(l, r)) in frames.iter().enumerate() {
            let base = idx * 8;
            assert_eq!(&out32[base..base + 4], &(l << 8).to_le_bytes());
            assert_eq!(&out32[base + 4..base + 8], &(r << 8).to_le_bytes());
        }

        let (pl, pr) = dec32.peak_telemetry();
        assert!((pl - (-6.02)).abs() < 0.1, "pl={pl}");
        assert!((pr - (-12.04)).abs() < 0.1, "pr={pr}");

        let packed24_opts = DecoderOpenOptions {
            prefer_32bit_container: false,
            ..Default::default()
        };
        let mut dec24 = AudioDecoder::open(&wav, &packed24_opts).unwrap();
        assert_eq!(dec24.spec().output_format, OutputSampleFormat::Pcm24PackedLe);
        let mut out24 = vec![0u8; 64];
        let n24 = dec24.pull_bytes(&mut out24).unwrap();
        assert_eq!(n24, frames.len() * 6);
        for (idx, &(l, r)) in frames.iter().enumerate() {
            let base = idx * 6;
            assert_eq!(&out24[base..base + 3], &l.to_le_bytes()[0..3]);
            assert_eq!(&out24[base + 3..base + 6], &r.to_le_bytes()[0..3]);
        }
    }

    #[test]
    fn float32_dxd_wav_reports_32bit_never_24bit_and_mono_dual_mono_and_rf64_guard() {
        let tmp = TempDir::new().unwrap();

        // 1) DXD 32f WAV must report source_bit_depth=32 and codec="WAV/32f" (never 24-bit!)
        let dxd = tmp.path().join("dxd_352k8_32f.wav");
        write_test_wav_float32(&dxd, 352_800, &[(0.5, -0.25), (1.0, -1.0)]);
        let mut dxd_dec = AudioDecoder::open(&dxd, &DecoderOpenOptions::default()).unwrap();
        assert_eq!(dxd_dec.spec().source_bit_depth, 32);
        assert_eq!(dxd_dec.spec().codec, "WAV/32f");
        assert_eq!(dxd_dec.spec().output_format, OutputSampleFormat::Pcm32Le);
        let mut buf = vec![0u8; 64];
        assert_eq!(dxd_dec.pull_bytes(&mut buf).unwrap(), 16);
        assert_eq!(
            i32::from_le_bytes(buf[0..4].try_into().unwrap()),
            1_073_741_824
        );

        // 2) 1ch Mono -> lossless dual-mono [M, M] stereo bypass
        let mono = tmp.path().join("mono.wav");
        write_test_wav_mono_16bit(&mono, 44_100, &[0x1234, -0x2345]);
        let mut mono_dec = AudioDecoder::open(&mono, &DecoderOpenOptions::default()).unwrap();
        assert_eq!(mono_dec.spec().source_channels, 1);
        assert_eq!(mono_dec.spec().channels, 2);
        assert!(!mono_dec.spec().channel_guard_triggered);
        assert_eq!(mono_dec.pull_bytes(&mut buf).unwrap(), 16);
        assert_eq!(&buf[0..4], &buf[4..8]);
        assert_eq!(&buf[8..12], &buf[12..16]);

        // 3) RF64 6ch (5.1) -> 0.0 dB Front L/R pass-through with channel_guard_triggered=true
        let rf64 = tmp.path().join("surround.rf64.wav");
        write_test_rf64_multichannel(
            &rf64,
            96_000,
            &[[1_000_000_000, -1_000_000_000, 500, 600, 700, 800]],
        );
        let mut rf_dec = AudioDecoder::open(&rf64, &DecoderOpenOptions::default()).unwrap();
        assert_eq!(rf_dec.spec().source_channels, 6);
        assert_eq!(rf_dec.spec().channels, 2);
        assert!(rf_dec.spec().channel_guard_triggered);
        assert_eq!(rf_dec.pull_bytes(&mut buf).unwrap(), 8);
        assert_eq!(
            i32::from_le_bytes(buf[0..4].try_into().unwrap()),
            1_000_000_000
        );
        assert_eq!(
            i32::from_le_bytes(buf[4..8].try_into().unwrap()),
            -1_000_000_000
        );
    }

    fn write_test_wav_16bit(path: &Path, sample_rate: u32, frames: &[(i16, i16)]) {
        let data_bytes = (frames.len() * 4) as u32;
        let riff_size = 36 + data_bytes;
        let mut buf = Vec::with_capacity(44 + data_bytes as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&(sample_rate * 4).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_bytes.to_le_bytes());
        for &(l, r) in frames {
            buf.extend_from_slice(&l.to_le_bytes());
            buf.extend_from_slice(&r.to_le_bytes());
        }
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn lossless_s16_and_s24_to_s32le_bit_exact_promotion() {
        let tmp = TempDir::new().unwrap();
        let wav16 = tmp.path().join("redbook_16_44k1.wav");
        let frames16: Vec<(i16, i16)> = vec![(0x1234, -0x4321), (i16::MAX, i16::MIN), (-1, 0)];
        write_test_wav_16bit(&wav16, 44_100, &frames16);

        let opts32 = DecoderOpenOptions {
            prefer_32bit_container: true,
            ..Default::default()
        };
        let mut dec16 = AudioDecoder::open(&wav16, &opts32).unwrap();
        assert_eq!(dec16.spec().source_bit_depth, 16);
        assert_eq!(dec16.spec().output_bit_depth, 32);
        assert_eq!(dec16.spec().output_format, OutputSampleFormat::Pcm32Le);

        let mut out = vec![0u8; 64];
        let n = dec16.pull_bytes(&mut out).unwrap();
        assert_eq!(n, frames16.len() * 8);
        for (idx, &(l16, r16)) in frames16.iter().enumerate() {
            let base = idx * 8;
            let l32 = i32::from_le_bytes(out[base..base + 4].try_into().unwrap());
            let r32 = i32::from_le_bytes(out[base + 4..base + 8].try_into().unwrap());
            assert_eq!(l32, (l16 as i32) << 16);
            assert_eq!(r32, (r16 as i32) << 16);
        }

        let wav24 = tmp.path().join("master_24_96_to_32.wav");
        let frames24 = vec![(0x12_34_56, -0x01_02_03)];
        write_test_wav_24bit(&wav24, 96_000, &frames24);
        let mut dec24 = AudioDecoder::open(&wav24, &opts32).unwrap();
        assert_eq!(dec24.spec().output_format, OutputSampleFormat::Pcm32Le);
        let n24 = dec24.pull_bytes(&mut out).unwrap();
        assert_eq!(n24, 8);
        assert_eq!(&out[0..4], &[0x00, 0x56, 0x34, 0x12]);
        assert_eq!(&out[4..8], &(-0x01_02_03i32 << 8).to_le_bytes());
    }

    #[test]
    fn unsupported_ape_wv_opus_return_explicit_chinese_guidance() {
        let tmp = TempDir::new().unwrap();
        for ext in ["ape", "wv", "opus"] {
            let p = tmp.path().join(format!("track.{ext}"));
            fs::write(&p, b"dummy").unwrap();
            let err = match AudioDecoder::open(&p, &DecoderOpenOptions::default()) {
                Ok(_) => panic!("expected unsupported codec error for .{ext}"),
                Err(e) => e,
            };
            assert!(
                err.to_string().contains(UNSUPPORTED_COMPRESSED_CODEC_MSG),
                "unexpected error for .{ext}: {err}"
            );
        }
    }

    #[test]
    fn output_sample_format_native_uac32_roundtrip() {
        let fmt = OutputSampleFormat::DsdNativeUac32;
        assert_eq!(fmt.bytes_per_sample(), 4);
        assert_eq!(fmt.bit_depth(), 32);
        assert!(!fmt.is_dop());
        assert!(fmt.is_native_dsd());
        assert_eq!(fmt.as_str(), "DSD_NATIVE_UAC32");
        assert_eq!(
            OutputSampleFormat::from_wire_format_str("DSD_NATIVE_UAC32", false),
            fmt
        );
        assert_eq!(
            OutputSampleFormat::from_wire_format_str("native_dsd", false),
            fmt
        );
    }

    #[test]
    fn dsf_decoder_defaults_to_dop32le_preserves_parity_and_clamps_dsd64_decimation() {
        let tmp = TempDir::new().unwrap();
        let dsf = tmp.path().join("short_dsd64.dsf");

        let block_size = 4096u32;
        let left_raw = [0x80u8, 0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x01];
        let right_raw = [0x01u8, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80];
        let sample_count = (left_raw.len() as u64) * 8;
        let data_payload = (left_raw.len() + right_raw.len()) as u64;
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
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&block_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(12 + data_payload).to_le_bytes());
        buf.extend_from_slice(&left_raw);
        buf.extend_from_slice(&right_raw);
        fs::write(&dsf, &buf).unwrap();

        // 1. Default open -> DoP32Le (`8 B/frame`, `[0x00, lsb, msb, 0x05/0xFA]`)
        let mut dec = AudioDecoder::open(&dsf, &DecoderOpenOptions::default()).unwrap();
        assert!(dec.spec().is_dop);
        assert_eq!(dec.spec().output_format, OutputSampleFormat::Dop32Le);
        assert_eq!(dec.spec().bytes_per_frame, 8);

        let mut frame_buf = [0u8; 8];
        assert_eq!(dec.pull_bytes(&mut frame_buf).unwrap(), 8);
        assert_eq!(&frame_buf[0..4], &[0x00, 0x02, 0x01, 0x05]);
        assert!(dec.next_marker_is_fa());

        dec.seek_secs(0.0).unwrap();
        assert_eq!(dec.pull_bytes(&mut frame_buf).unwrap(), 8);
        assert_eq!(&frame_buf[0..4], &[0x00, 0x02, 0x01, 0xFA]);
        assert!(!dec.next_marker_is_fa());

        // 2. Non-direct / Bluetooth route MUST block raw DoP AND enforce >= 16:1 decimation
        //    (clamping requested DSD64 352.8 kHz down to 176.4 kHz to avoid 50-85 kHz SDM noise).
        let bt_opts = DecoderOpenOptions {
            dsd_output_mode: "dop".to_string(),
            direct_or_exclusive: false,
            dsd_pcm_target_rate: 352_800,
            ..Default::default()
        };
        let mut bt_dec = AudioDecoder::open(&dsf, &bt_opts).unwrap();
        assert!(!bt_dec.spec().is_dop);
        assert!(bt_dec.spec().is_dsd);
        assert_eq!(bt_dec.spec().output_sample_rate, 176_400);
        assert_eq!(bt_dec.spec().output_format, OutputSampleFormat::Pcm32Le);
        let mut pcm_out = [0u8; 64];
        assert!(bt_dec.pull_bytes(&mut pcm_out).unwrap() > 0);
    }

    #[test]
    fn symphonia_seek_and_skip_frames_remaining_are_sample_exact() {
        let tmp = TempDir::new().unwrap();
        let wav = tmp.path().join("ramp_16_44k1.wav");
        let sr = 44_100u32;
        let total_frames = 10_000usize;
        let frames: Vec<(i16, i16)> = (0..total_frames)
            .map(|i| {
                let l = (i as i16).wrapping_add(1);
                let r = -(l);
                (l, r)
            })
            .collect();
        write_test_wav_16bit(&wav, sr, &frames);

        // 1. Sample-exact seek_secs across arbitrary mid-packet timestamps
        let mut dec = AudioDecoder::open(&wav, &DecoderOpenOptions::default()).unwrap();
        for &target_frame in &[123usize, 2_205, 5_432, 9_990] {
            let target_secs = (target_frame as f64) / (sr as f64);
            let landed = dec.seek_secs(target_secs).unwrap();
            assert!(
                (landed - target_secs).abs() < (0.5 / sr as f64),
                "landed={landed}, target={target_secs}"
            );
            let mut out = [0u8; 32]; // 4 frames of 32-bit stereo
            let n = dec.pull_bytes(&mut out).unwrap();
            assert_eq!(n, 32);
            for k in 0..4usize {
                let (exp_l, exp_r) = frames[target_frame + k];
                let got_l = i32::from_le_bytes(out[k * 8..k * 8 + 4].try_into().unwrap());
                let got_r = i32::from_le_bytes(out[k * 8 + 4..k * 8 + 8].try_into().unwrap());
                assert_eq!(got_l, promote_s16_to_s32_bit_exact(exp_l));
                assert_eq!(got_r, promote_s16_to_s32_bit_exact(exp_r));
            }
        }

        // 2. Direct SymphoniaStream verification of packet-start landing + skip_frames_remaining
        //    (simulates FLAC/ALAC SeekMode::Accurate landing up to 4095 frames early on packet start).
        let (mut sym, _) = SymphoniaStream::open(&wav, true, true).unwrap();
        sym.skip_frames_remaining = 4_095;
        assert!(
            (sym.current_position_secs() - (4_095.0 / sr as f64)).abs() < (0.5 / sr as f64),
            "position must reflect target frame before first pull"
        );
        let mut out = [0u8; 16]; // 2 frames (forces staging path)
        assert_eq!(sym.pull_bytes(&mut out).unwrap(), 16);
        assert_eq!(sym.skip_frames_remaining, 0);
        for k in 0..2usize {
            let (exp_l, exp_r) = frames[4_095 + k];
            let got_l = i32::from_le_bytes(out[k * 8..k * 8 + 4].try_into().unwrap());
            let got_r = i32::from_le_bytes(out[k * 8 + 4..k * 8 + 8].try_into().unwrap());
            assert_eq!(got_l, promote_s16_to_s32_bit_exact(exp_l));
            assert_eq!(got_r, promote_s16_to_s32_bit_exact(exp_r));
        }
        assert!(
            (sym.current_position_secs() - (4_097.0 / sr as f64)).abs() < (0.5 / sr as f64),
            "position after pulling 2 frames must advance to 4097"
        );

        // 3. Skipping past EOF terminates cleanly with 0 bytes and clears skip_frames_remaining.
        sym.seek_secs(0.0).unwrap();
        sym.skip_frames_remaining = (total_frames as u64) + 500;
        assert_eq!(sym.pull_bytes(&mut out).unwrap(), 0);
        assert!(sym.eof);
        assert_eq!(sym.skip_frames_remaining, 0);
    }
}
