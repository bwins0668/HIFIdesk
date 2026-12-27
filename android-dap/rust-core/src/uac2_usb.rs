//! Linux `usbfs` `ioctl` USB Audio Class 1.0 / 2.0 kernel-bypass exclusive DAC driver.
//!
//! Architecture:
//! - Receives an opened USB device file descriptor from Android's `UsbDeviceConnection.fileDescriptor`.
//! - Detaches `snd-usb-audio` (`USBDEVFS_DISCONNECT`), claims AudioControl + AudioStreaming
//!   interfaces (`USBDEVFS_CLAIMINTERFACE`), selects the optimal alternate setting
//!   (`USBDEVFS_SETINTERFACE`), programs the UAC2 `CLOCK_SOURCE` (`CS_SAM_FREQ_CONTROL`) or UAC1
//!   endpoint sample-rate clock (`44.1 kHz .. 768 kHz`) via `USBDEVFS_CONTROL`, and streams bit-exact
//!   PCM / DoP v1.1 / Native DSD frames via asynchronous ring-buffered `USBDEVFS_SUBMITURB` /
//!   `USBDEVFS_REAPURB` isochronous URBs.
//! - ZERO digital volume attenuation, ZERO EQ, ZERO resampling (Redline #0).
//! - All descriptor parsing, UAC2 `GET_RANGE` decoding, control packet synthesis, alternate setting
//!   selection, and fractional ISO packet pacing are pure Rust and unit-tested on every host OS.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
#[cfg(target_os = "android")]
use std::thread;
use std::thread::JoinHandle;

use serde::{Deserialize, Serialize};
use serde_json::json;
#[cfg(any(target_os = "linux", target_os = "android"))]
use tracing::debug;
use tracing::info;
#[cfg(target_os = "android")]
use tracing::warn;

use crate::error::{AppError, AppResult};
use crate::models::EventSink;

/// Canonical reverse-JNI event topic emitted immediately when the native `usbfs` ISO reaper
/// detects a physical USB-C OTG disconnect (`ENODEV` / `ESHUTDOWN` / `EPROTO` / `EBADF` / `ENXIO`).
pub const USB_DAC_DISCONNECTED_EVENT: &str = "usb:dac-disconnected";

/// Canonical reverse-JNI event topic emitted whenever external USB DAC hardware register volume
/// (`FEATURE_UNIT` `FU_VOLUME_CONTROL` / `FU_MUTE_CONTROL`) changes.
pub const USB_HW_VOLUME_CHANGED_EVENT: &str = "usb:hw-volume-changed";

/// Duration (milliseconds) of zero-DC format-aware silence (`0x69` Native DSD, alternating
/// `0x05/0xFA` + `0x6969` DoP, `0x00` PCM) flushed before `altsetting = 0` or clock switch.
pub const ANTI_POP_DRAIN_MS: u32 = 16;

/// Canonical audiophile PCM & DoP / Native DSD clock rates supported by UAC2 hardware (44.1k–768k).
pub const AUDIOPHILE_SAMPLE_RATES: [u32; 10] = [
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000,
];

// USB standard descriptor types
const USB_DT_DEVICE: u8 = 0x01;
const USB_DT_CONFIG: u8 = 0x02;
const USB_DT_INTERFACE: u8 = 0x04;
const USB_DT_ENDPOINT: u8 = 0x05;
const USB_DT_CS_INTERFACE: u8 = 0x24;
const USB_DT_CS_ENDPOINT: u8 = 0x25;

// USB Audio Class codes
const USB_CLASS_AUDIO: u8 = 0x01;
const USB_SUBCLASS_AUDIOCONTROL: u8 = 0x01;
const USB_SUBCLASS_AUDIOSTREAMING: u8 = 0x02;
const UAC_PROTOCOL_V2: u8 = 0x20;

// Class-specific AudioControl subtypes (UAC1 & UAC2)
const UAC_CS_INPUT_TERMINAL: u8 = 0x02;
const UAC_CS_OUTPUT_TERMINAL: u8 = 0x03;
const UAC_CS_FEATURE_UNIT: u8 = 0x06;
const UAC2_CS_CLOCK_SOURCE: u8 = 0x0A;
const UAC2_CS_CLOCK_SELECTOR: u8 = 0x0B;
const UAC2_CS_CLOCK_MULTIPLIER: u8 = 0x0C;

// USB Terminal Type for USB Streaming (`0x0101`)
const UAC_TERMINAL_USB_STREAMING: u16 = 0x0101;

// Class-specific AudioStreaming & Endpoint subtypes
const UAC_AS_GENERAL: u8 = 0x01;
const UAC_FORMAT_TYPE: u8 = 0x02;
const UAC_EP_GENERAL: u8 = 0x01;

// UAC2 format types & vendor/ALSA Native DSD format identifiers
const UAC2_FORMAT_TYPE_I: u8 = 0x01;
const UAC2_FORMAT_TYPE_IV: u8 = 0x04;
const UAC2_FORMAT_TYPE_I_DSD_U32: u8 = 0x81;

// UAC2 format bits in `bmFormats` (Type I)
const UAC2_FORMAT_TYPE_I_PCM: u32 = 1 << 0;
const UAC2_FORMAT_TYPE_I_RAW_DATA: u32 = 1 << 31;

/// Standard 1-bit DSD silence byte (`0110_1001`, 50% duty cycle, zero DC offset).
/// NEVER fill `0x00` during DSD or DoP underruns (causes `-1.0` full-scale DC blast).
pub const DSD_SILENCE_BYTE: u8 = 0x69;

/// DoP v1.1 alternating MSB marker byte for even frames.
pub const DOP_MARKER_EVEN: u8 = 0x05;

/// DoP v1.1 alternating MSB marker byte for odd frames.
pub const DOP_MARKER_ODD: u8 = 0xFA;

// UAC1/UAC2 control request constants
const USB_DIR_IN: u8 = 0x80;
const USB_DIR_OUT: u8 = 0x00;
const USB_TYPE_CLASS: u8 = 0x20;
const USB_RECIP_INTERFACE: u8 = 0x01;
const USB_RECIP_ENDPOINT: u8 = 0x02;

const UAC2_REQ_CUR: u8 = 0x01;
const UAC2_REQ_RANGE: u8 = 0x02;
const UAC2_CS_SAM_FREQ_CONTROL: u8 = 0x01;
const UAC2_CX_CLOCK_SELECTOR_CONTROL: u8 = 0x01;

const UAC1_SET_CUR: u8 = 0x01;
const UAC1_GET_CUR: u8 = 0x81;
const UAC1_GET_MIN: u8 = 0x82;
const UAC1_GET_MAX: u8 = 0x83;
const UAC1_GET_RES: u8 = 0x84;
const UAC1_EP_CS_SAMPLING_FREQ_CONTROL: u8 = 0x01;
const UAC_FU_MUTE_CONTROL: u8 = 0x01;
const UAC_FU_VOLUME_CONTROL: u8 = 0x02;

/// USB Audio Class `0x8000` (`-32768`) sentinel meaning `-infinity dB` (hardware silence).
const UAC_VOL_NEG_INF_RAW: i16 = i16::MIN;
/// Minimum finite `1/256 dB` hardware attenuation (`-127.0 dB`) used when clamping `-inf`.
const UAC_VOL_MIN_FINITE_RAW: i16 = -32_512;

// Linux `<asm-generic/errno.h>` USB disconnect error codes (portable across host OS unit tests)
pub const LINUX_USBFS_ENXIO: i32 = 6;
pub const LINUX_USBFS_EBADF: i32 = 9;
pub const LINUX_USBFS_EXDEV: i32 = 18;
pub const LINUX_USBFS_ENODEV: i32 = 19;
pub const LINUX_USBFS_EPIPE: i32 = 32;
pub const LINUX_USBFS_EPROTO: i32 = 71;
pub const LINUX_USBFS_ECONNRESET: i32 = 104;
pub const LINUX_USBFS_ESHUTDOWN: i32 = 108;

// Linux `<linux/usb/ch9.h>` `enum usb_device_speed` returned by `USBDEVFS_GET_SPEED`
pub const LINUX_USB_SPEED_LOW: i32 = 1;
pub const LINUX_USB_SPEED_FULL: i32 = 2;
pub const LINUX_USB_SPEED_HIGH: i32 = 3;
pub const LINUX_USB_SPEED_SUPER: i32 = 5;
pub const LINUX_USB_SPEED_SUPER_PLUS: i32 = 6;

// Isochronous streaming constants
pub const ISO_URB_COUNT: usize = 4;
pub const ISO_PACKETS_PER_URB: usize = 8;

// ============================================================================
// Linux `usbfs` (`<linux/usbdevice_fs.h>`) Exact C ABI Structs & IOCTL Numbers
// ============================================================================

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;
const USBFS_MAGIC: u32 = b'U' as u32;

const fn ioc(dir: u32, ty: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (ty << 8) | nr
}

const fn io_none(ty: u32, nr: u32) -> u32 {
    ioc(IOC_NONE, ty, nr, 0)
}

const fn ior<T>(ty: u32, nr: u32) -> u32 {
    ioc(IOC_READ, ty, nr, size_of::<T>())
}

const fn iow<T>(ty: u32, nr: u32) -> u32 {
    ioc(IOC_WRITE, ty, nr, size_of::<T>())
}

const fn iowr<T>(ty: u32, nr: u32) -> u32 {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size_of::<T>())
}

pub const USBDEVFS_URB_TYPE_ISO: u8 = 0;
pub const USBDEVFS_URB_ISO_ASAP: u32 = 0x02;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UsbdevfsCtrlTransfer {
    pub b_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
    pub timeout: u32,
    pub data: *mut c_void,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UsbdevfsSetInterface {
    pub interface: u32,
    pub altsetting: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UsbdevfsIoctl {
    pub ifno: i32,
    pub ioctl_code: i32,
    pub data: *mut c_void,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct UsbdevfsIsoPacketDesc {
    pub length: u32,
    pub actual_length: u32,
    pub status: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UsbdevfsUrb {
    pub urb_type: u8,
    pub endpoint: u8,
    pub status: i32,
    pub flags: u32,
    pub buffer: *mut c_void,
    pub buffer_length: i32,
    pub actual_length: i32,
    pub start_frame: i32,
    pub number_of_packets: i32,
    pub error_count: i32,
    pub signr: u32,
    pub usercontext: *mut c_void,
}

#[repr(C)]
pub struct UsbdevfsIsoUrb<const N: usize> {
    pub header: UsbdevfsUrb,
    pub iso_frame_desc: [UsbdevfsIsoPacketDesc; N],
}

pub const USBDEVFS_CONTROL: u32 = iowr::<UsbdevfsCtrlTransfer>(USBFS_MAGIC, 0);
pub const USBDEVFS_SETINTERFACE: u32 = ior::<UsbdevfsSetInterface>(USBFS_MAGIC, 4);
pub const USBDEVFS_SUBMITURB: u32 = ior::<UsbdevfsUrb>(USBFS_MAGIC, 10);
pub const USBDEVFS_DISCARDURB: u32 = io_none(USBFS_MAGIC, 11);
pub const USBDEVFS_REAPURB: u32 = iow::<*mut c_void>(USBFS_MAGIC, 12);
pub const USBDEVFS_REAPURBNDELAY: u32 = iow::<*mut c_void>(USBFS_MAGIC, 13);
pub const USBDEVFS_CLAIMINTERFACE: u32 = ior::<u32>(USBFS_MAGIC, 15);
pub const USBDEVFS_RELEASEINTERFACE: u32 = ior::<u32>(USBFS_MAGIC, 16);
pub const USBDEVFS_IOCTL: u32 = iowr::<UsbdevfsIoctl>(USBFS_MAGIC, 18);
pub const USBDEVFS_CLEAR_HALT: u32 = ior::<u32>(USBFS_MAGIC, 21);
pub const USBDEVFS_DISCONNECT: u32 = io_none(USBFS_MAGIC, 22);
pub const USBDEVFS_GET_SPEED: u32 = io_none(USBFS_MAGIC, 31);

// ============================================================================
// Pure-Rust UAC 1.0 / 2.0 Topology Models & Descriptor Parser
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UacVersion {
    Uac1,
    Uac2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UacSyncType {
    None,
    Asynchronous,
    Adaptive,
    Synchronous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UacStreamFormat {
    Pcm,
    NativeDsdRaw,
    /// UAC2 32-bit Native DSD AltSetting (`DSD_U32` / `bFormatType == 0x81` / dual `RAW_DATA|PCM`
    /// 4-byte subslot endpoints common on XMOS, Amanero, FiiO, and Topping DACs).
    DsdNativeUac32,
}

impl UacStreamFormat {
    /// Returns `true` for any Native DSD AltSetting (`NativeDsdRaw` or `DsdNativeUac32`).
    #[inline]
    pub const fn is_native_dsd(self) -> bool {
        matches!(self, Self::NativeDsdRaw | Self::DsdNativeUac32)
    }
}

/// Wire stream encoding mode controlling format-aware underrun silence fill and AltSetting choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UsbStreamMode {
    /// Linear PCM (underrun fills `0x00`).
    Pcm,
    /// DoP v1.1 DSD-over-PCM (underrun fills parity-continuous `0x05`/`0xFA` + `0x69`).
    Dop,
    /// Raw Native DSD (underrun fills `0x69` — NEVER `0x00`).
    NativeDsd,
}

impl Default for UsbStreamMode {
    fn default() -> Self {
        Self::Pcm
    }
}

impl UsbStreamMode {
    #[inline]
    pub const fn is_native_dsd(self) -> bool {
        matches!(self, Self::NativeDsd)
    }

    #[inline]
    pub const fn initial_fill_byte(self) -> u8 {
        match self {
            Self::NativeDsd => DSD_SILENCE_BYTE,
            Self::Pcm | Self::Dop => 0x00,
        }
    }
}

/// Abstraction over an attached exclusive external USB DAC transport (e.g. [`Uac2Driver`]) so
/// `AudioEngineCoordinator` can inspect attachment/exclusivity, reconfigure sample rate/format/mode
/// across gapless auto-advance boundaries, and stop/drain the USB stream on EOS without depending
/// directly on concrete driver internals.
pub trait ExternalUsbTransport: Send + Sync {
    /// Returns `true` if an external USB DAC is currently attached.
    fn is_attached(&self) -> bool;

    /// Returns `true` if kernel-bypass exclusive `usbfs` streaming is active on the attached DAC.
    fn is_exclusive_active(&self) -> bool;

    /// Returns the current USB DAC session telemetry snapshot.
    fn session_info(&self) -> UsbDacSessionInfo;

    /// Reconfigure the USB DAC AltSetting, format, and hardware clock rate.
    fn reconfigure_stream(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        native_dsd: bool,
    ) -> AppResult<UsbDacSessionInfo>;

    /// Reconfigure the USB DAC with an explicit [`UsbStreamMode`] (`Pcm` / `Dop` / `NativeDsd`).
    fn reconfigure_stream_with_mode(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        mode: UsbStreamMode,
    ) -> AppResult<UsbDacSessionInfo> {
        self.reconfigure_stream(sample_rate, bit_depth, channels, mode.is_native_dsd())
    }

    /// Stop active isochronous streaming and discard/drain all in-flight URBs on EOS or stop.
    fn stop_and_drain(&self);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacClockSource {
    pub clock_id: u8,
    pub attributes: u8,
    pub controls: u8,
    pub is_programmable_freq: bool,
    #[serde(default)]
    pub assoc_terminal: u8,
    #[serde(default)]
    pub supported_sample_rates: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacClockSelector {
    pub selector_id: u8,
    pub source_ids: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacClockMultiplier {
    pub multiplier_id: u8,
    pub source_id: u8,
    pub controls: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacInputTerminal {
    pub terminal_id: u8,
    pub terminal_type: u16,
    pub assoc_terminal: u8,
    pub clock_source_id: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacOutputTerminal {
    pub terminal_id: u8,
    pub terminal_type: u16,
    pub source_id: u8,
    pub clock_source_id: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacFeatureUnit {
    pub unit_id: u8,
    pub source_id: u8,
    pub has_master_mute: bool,
    pub has_master_volume: bool,
    pub channel_mute_mask: u32,
    pub channel_volume_mask: u32,
}

impl UacFeatureUnit {
    /// Returns `true` if this `FEATURE_UNIT` exposes writable hardware volume control
    /// on Master Channel (`0`) or individual output channels (`1..=8`).
    pub fn supports_volume(&self) -> bool {
        self.has_master_volume || (self.channel_volume_mask & 0xFF) != 0
    }

    /// Returns `true` if this `FEATURE_UNIT` exposes writable hardware mute control.
    pub fn supports_mute(&self) -> bool {
        self.has_master_mute || (self.channel_mute_mask & 0xFF) != 0
    }

    /// Target UAC channel indices for hardware volume writes (`[0]` for Master, else `[1, 2, ...]`).
    pub fn volume_channels(&self) -> Vec<u8> {
        if self.has_master_volume {
            return vec![0];
        }
        let mut out = Vec::new();
        for bit in 0..8u8 {
            if (self.channel_volume_mask & (1u32 << bit)) != 0 {
                out.push(bit + 1);
            }
        }
        out
    }

    /// Target UAC channel indices for hardware mute writes (`[0]` for Master, else `[1, 2, ...]`).
    pub fn mute_channels(&self) -> Vec<u8> {
        if self.has_master_mute {
            return vec![0];
        }
        let mut out = Vec::new();
        for bit in 0..8u8 {
            if (self.channel_mute_mask & (1u32 << bit)) != 0 {
                out.push(bit + 1);
            }
        }
        out
    }
}

/// Hardware `FEATURE_UNIT` attenuator range in standard USB Audio Class `1/256 dB` units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacHardwareVolumeRange {
    pub min_raw: i16,
    pub max_raw: i16,
    pub res_raw: u16,
}

/// Live external USB DAC hardware register volume state (REDLINE #0: zero PCM/DSD sample scaling).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbHardwareVolumeState {
    pub supported: bool,
    pub mute_supported: bool,
    pub muted: bool,
    pub unit_id: u8,
    pub channels: Vec<u8>,
    pub min_raw: i16,
    pub max_raw: i16,
    pub res_raw: u16,
    pub current_raw: i16,
    pub min_db: f32,
    pub max_db: f32,
    pub step_db: f32,
    pub current_db: f32,
    pub safety_clamped_on_attach: bool,
}

impl Default for UsbHardwareVolumeState {
    fn default() -> Self {
        Self {
            supported: false,
            mute_supported: false,
            muted: false,
            unit_id: 0,
            channels: Vec::new(),
            min_raw: 0,
            max_raw: 0,
            res_raw: 256,
            current_raw: 0,
            min_db: 0.0,
            max_db: 0.0,
            step_db: 1.0,
            current_db: 0.0,
            safety_clamped_on_attach: false,
        }
    }
}

impl UsbHardwareVolumeState {
    pub fn from_range(
        unit_id: u8,
        channels: Vec<u8>,
        mute_supported: bool,
        range: UacHardwareVolumeRange,
        current_raw: i16,
    ) -> Self {
        let min_raw = range.min_raw.max(UAC_VOL_MIN_FINITE_RAW);
        let max_raw = range.max_raw.max(min_raw);
        let res_raw = range.res_raw.max(1);
        let snapped = snap_uac_volume_raw(
            current_raw,
            UacHardwareVolumeRange {
                min_raw,
                max_raw,
                res_raw,
            },
        );
        Self {
            supported: !channels.is_empty(),
            mute_supported,
            muted: false,
            unit_id,
            channels,
            min_raw,
            max_raw,
            res_raw,
            current_raw: snapped,
            min_db: uac_raw_to_db(min_raw),
            max_db: uac_raw_to_db(max_raw),
            step_db: (res_raw as f32) / 256.0,
            current_db: uac_raw_to_db(snapped),
            safety_clamped_on_attach: false,
        }
    }

    #[inline]
    pub fn range(&self) -> UacHardwareVolumeRange {
        UacHardwareVolumeRange {
            min_raw: self.min_raw,
            max_raw: self.max_raw,
            res_raw: self.res_raw.max(1),
        }
    }
}

/// Multi-hop resolved UAC2 clock path (`CLOCK_SOURCE` -> `CLOCK_MULTIPLIER` / `CLOCK_SELECTOR`* -> `TERMINAL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uac2ResolvedClockRoute {
    pub clock_source_id: u8,
    pub is_programmable_freq: bool,
    /// Ordered `(selector_id, 1-based_pin_index)` pairs from upstream source toward downstream terminal.
    pub selector_hops: Vec<(u8, u8)>,
    pub multiplier_ids: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacAltSetting {
    pub interface_num: u8,
    pub alt_setting: u8,
    pub channels: u8,
    pub subslot_bytes: u8,
    pub bit_resolution: u8,
    pub format: UacStreamFormat,
    pub iso_out_endpoint: u8,
    pub max_packet_size: u16,
    pub interval: u8,
    pub sync_type: UacSyncType,
    pub feedback_in_endpoint: Option<u8>,
    #[serde(default)]
    pub feedback_max_packet_size: u16,
    #[serde(default)]
    pub terminal_link: u8,
    #[serde(default = "default_true_bool")]
    pub supports_ep_sample_rate_ctrl: bool,
    pub discrete_sample_rates: Vec<u32>,
    pub continuous_rate_range: Option<(u32, u32)>,
}

const fn default_true_bool() -> bool {
    true
}

impl UacAltSetting {
    /// Whether this alt-setting supports the requested sample rate according to descriptors.
    pub fn supports_rate(&self, rate: u32) -> bool {
        if let Some((lo, hi)) = self.continuous_rate_range {
            if rate >= lo && rate <= hi {
                return true;
            }
        }
        if !self.discrete_sample_rates.is_empty() {
            return self.discrete_sample_rates.contains(&rate);
        }
        // UAC2 stores sample rates on the Clock Source (`GET_RANGE`), not inside the alt-setting.
        true
    }

    /// Maximum packet payload bytes per microframe/frame (bits 0..10 * (1 + additional transactions)).
    pub fn effective_max_packet_bytes(&self) -> usize {
        let base = (self.max_packet_size & 0x07FF) as usize;
        let mult = (((self.max_packet_size >> 11) & 0x03) as usize) + 1;
        base.saturating_mul(mult)
    }

    /// Whether this PCM alt-setting can carry DoP v1.1 (24-bit or 32-bit container, >= 2 channels).
    pub fn supports_dop(&self) -> bool {
        self.format == UacStreamFormat::Pcm
            && self.channels >= 2
            && self.bit_resolution >= 24
            && self.subslot_bytes >= 3
    }

    /// Whether this alt-setting can carry 32-bit (`4-byte` subslot) Native DSD (`DsdNativeUac32`)
    /// without frame stride mismatch (`DsdNativeUac32Stream` emits 4-byte 32-bit words per channel).
    pub fn supports_native_dsd_4byte(&self) -> bool {
        self.format.is_native_dsd() && self.subslot_bytes == 4
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UacDeviceTopology {
    pub uac_version: UacVersion,
    pub is_high_speed: bool,
    #[serde(default)]
    pub configuration_value: u8,
    pub control_interface: u8,
    #[serde(default = "default_true_bool")]
    pub has_control_interface: bool,
    pub streaming_interfaces: Vec<u8>,
    pub clock_sources: Vec<UacClockSource>,
    pub clock_selectors: Vec<UacClockSelector>,
    #[serde(default)]
    pub clock_multipliers: Vec<UacClockMultiplier>,
    #[serde(default)]
    pub input_terminals: Vec<UacInputTerminal>,
    #[serde(default)]
    pub output_terminals: Vec<UacOutputTerminal>,
    #[serde(default)]
    pub feature_units: Vec<UacFeatureUnit>,
    pub alt_settings: Vec<UacAltSetting>,
    pub supported_sample_rates: Vec<u32>,
    pub supports_dop: bool,
    pub supports_native_dsd: bool,
    pub max_bit_depth: u16,
    pub max_sample_rate: u32,
}

impl UacDeviceTopology {
    /// Supported wire bit depths (`16`, `24`, `32`) derived from parsed `UacAltSetting` subslot widths.
    pub fn supported_bit_depths(&self) -> Vec<u16> {
        let mut depths = BTreeSet::new();
        let has_pcm = self
            .alt_settings
            .iter()
            .any(|a| a.format == UacStreamFormat::Pcm);
        for alt in &self.alt_settings {
            if has_pcm && alt.format != UacStreamFormat::Pcm {
                continue;
            }
            let bits = (alt.subslot_bytes as u16).saturating_mul(8);
            if bits > 0 {
                depths.insert(bits);
            }
        }
        depths.into_iter().collect()
    }

    /// Returns `true` if USB descriptors expose a 4-byte subslot 32-bit Native DSD (`DsdNativeUac32`) AltSetting.
    pub fn supports_native_dsd_uac32(&self) -> bool {
        self.alt_settings
            .iter()
            .any(|a| a.format == UacStreamFormat::DsdNativeUac32 && a.subslot_bytes == 4)
    }

    /// Preferred parsed 4-byte Native DSD AltSetting format, if advertised by USB descriptors.
    pub fn native_dsd_format(&self) -> Option<UacStreamFormat> {
        self.alt_settings
            .iter()
            .filter(|a| a.supports_native_dsd_4byte())
            .map(|a| a.format)
            .find(|&f| f == UacStreamFormat::DsdNativeUac32)
            .or_else(|| {
                self.alt_settings
                    .iter()
                    .filter(|a| a.supports_native_dsd_4byte())
                    .map(|a| a.format)
                    .next()
            })
    }

    /// Checks whether the topology as a whole supports `rate_hz` across descriptors and probed clock sources.
    pub fn supports_carrier_rate(&self, rate_hz: u32) -> bool {
        if rate_hz == 0 {
            return false;
        }
        if !self.supported_sample_rates.is_empty() {
            self.supported_sample_rates.contains(&rate_hz)
        } else {
            self.alt_settings.iter().any(|a| a.supports_rate(rate_hz))
        }
    }

    /// Negotiate the optimal bit-exact USB wire format with strict audiophile priority:
    /// 1. Native DSD Raw (`0x81` `DsdNativeUac32` > Type-I `RAW_DATA` `NativeDsdRaw`) at `dsd_rate / 32`
    /// 2. DoP v1.1 (`UsbStreamMode::Dop`) at `dsd_rate / 16`
    /// 3. Highest bit-exact linear PCM (`UsbStreamMode::Pcm`)
    pub fn negotiate_stream_format(
        &self,
        source_rate_hz: u32,
        source_bit_depth: u16,
        source_channels: u16,
        is_dsd_source: bool,
    ) -> Option<(UsbStreamMode, u32, &UacAltSetting)> {
        let ch = source_channels.max(1);
        let dsd = is_dsd_source || source_bit_depth == 1 || source_rate_hz >= 2_822_400;

        if dsd {
            // 1. Priority #1: Native DSD Raw (32-bit 4-byte subslot @ dsd_rate / 32)
            if source_rate_hz >= 32 && source_rate_hz % 32 == 0 {
                let uac32_rate = source_rate_hz / 32;
                if self.supports_carrier_rate(uac32_rate) {
                    if let Some(alt) = select_best_alt_setting_for_mode(
                        self,
                        uac32_rate,
                        32,
                        ch.max(2),
                        UsbStreamMode::NativeDsd,
                    ) {
                        return Some((UsbStreamMode::NativeDsd, uac32_rate, alt));
                    }
                }
            }

            // 2. Priority #2: DoP v1.1 (24/32-bit container @ dsd_rate / 16)
            if source_rate_hz >= 16 && source_rate_hz % 16 == 0 {
                let dop_rate = source_rate_hz / 16;
                if self.supports_carrier_rate(dop_rate) {
                    if let Some(alt) = select_best_alt_setting_for_mode(
                        self,
                        dop_rate,
                        24,
                        ch.max(2),
                        UsbStreamMode::Dop,
                    ) {
                        return Some((UsbStreamMode::Dop, dop_rate, alt));
                    }
                }
            }

            // 3. Priority #3: Highest bit-exact linear PCM in matching clock family
            let is_48k_family = source_rate_hz % 48_000 == 0;
            let family_candidates: &[u32] = if is_48k_family {
                &[768_000, 384_000, 192_000, 96_000, 48_000]
            } else {
                &[705_600, 352_800, 176_400, 88_200, 44_100]
            };
            let target_pcm_bits = self.max_bit_depth.max(24);
            for &cand_rate in family_candidates {
                if self.supports_carrier_rate(cand_rate) {
                    if let Some(alt) = select_best_alt_setting_for_mode(
                        self,
                        cand_rate,
                        target_pcm_bits,
                        ch,
                        UsbStreamMode::Pcm,
                    ) {
                        return Some((UsbStreamMode::Pcm, cand_rate, alt));
                    }
                }
            }
            if let Some(&fallback_rate) = self.supported_sample_rates.iter().max() {
                if let Some(alt) = select_best_alt_setting_for_mode(
                    self,
                    fallback_rate,
                    target_pcm_bits,
                    ch,
                    UsbStreamMode::Pcm,
                ) {
                    return Some((UsbStreamMode::Pcm, fallback_rate, alt));
                }
            }
            return None;
        }

        // Linear PCM source: exact rate first, else highest supported same-family or available rate
        let wanted_bits = source_bit_depth.max(16);
        if self.supports_carrier_rate(source_rate_hz) {
            if let Some(alt) = select_best_alt_setting_for_mode(
                self,
                source_rate_hz,
                wanted_bits,
                ch,
                UsbStreamMode::Pcm,
            ) {
                return Some((UsbStreamMode::Pcm, source_rate_hz, alt));
            }
        }
        for &cand in self.supported_sample_rates.iter().rev() {
            if let Some(alt) =
                select_best_alt_setting_for_mode(self, cand, wanted_bits, ch, UsbStreamMode::Pcm)
            {
                return Some((UsbStreamMode::Pcm, cand, alt));
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UacControlPacket {
    pub bm_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub data: Vec<u8>,
}

/// Public session status serialized to Kotlin / UI (`camelCase`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbDacSessionInfo {
    pub connected: bool,
    pub fd_valid: bool,
    pub vid: u16,
    pub pid: u16,
    pub product_name: String,
    pub uac_version: String,
    pub active_sample_rate: u32,
    pub active_bit_depth: u16,
    pub active_channels: u16,
    pub active_interface: u8,
    pub active_alt_setting: u8,
    pub iso_out_endpoint: u8,
    pub feedback_in_endpoint: Option<u8>,
    pub sync_mode: String,
    pub clock_source_id: Option<u8>,
    pub supports_dop: bool,
    pub supports_native_dsd: bool,
    pub supported_sample_rates: Vec<u32>,
    #[serde(default)]
    pub supported_bit_depths: Vec<u16>,
    pub kernel_bypass_active: bool,
    pub streaming: bool,
    pub frames_written: u64,
    pub underruns: u64,
    #[serde(default)]
    pub hardware_disconnected: bool,
    #[serde(default)]
    pub last_disconnect_errno: i32,
    #[serde(default)]
    pub hw_volume_supported: bool,
    #[serde(default)]
    pub hw_volume_db: f32,
    #[serde(default)]
    pub hw_volume: UsbHardwareVolumeState,
}

impl UsbDacSessionInfo {
    /// Supported wire subslot bit depths (`16`, `24`, `32`) parsed from `UacAltSetting` descriptors.
    pub fn supported_bit_depths(&self) -> Vec<u16> {
        if !self.supported_bit_depths.is_empty() {
            return self.supported_bit_depths.clone();
        }
        if self.connected && self.active_bit_depth > 0 {
            vec![self.active_bit_depth]
        } else {
            Vec::new()
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CandidateFeedbackEp {
    ep_addr: u8,
    usage: u8,
    max_packet_size: u16,
}

#[derive(Debug)]
struct PendingAltSetting {
    interface_num: u8,
    alt_setting: u8,
    protocol: u8,
    terminal_link: u8,
    channels: u8,
    subslot_bytes: u8,
    bit_resolution: u8,
    format: Option<UacStreamFormat>,
    rejected_non_pcm: bool,
    has_dual_raw_pcm: bool,
    has_format_type_iv: bool,
    iso_out_endpoint: Option<u8>,
    max_packet_size: u16,
    interval: u8,
    sync_type: UacSyncType,
    synch_address: Option<u8>,
    candidate_feedback_eps: Vec<CandidateFeedbackEp>,
    supports_ep_sample_rate_ctrl: bool,
    last_endpoint_was_iso_out: bool,
    discrete_sample_rates: Vec<u32>,
    continuous_rate_range: Option<(u32, u32)>,
}

impl Default for PendingAltSetting {
    fn default() -> Self {
        Self {
            interface_num: 0,
            alt_setting: 0,
            protocol: 0,
            terminal_link: 0,
            channels: 0,
            subslot_bytes: 0,
            bit_resolution: 0,
            format: None,
            rejected_non_pcm: false,
            has_dual_raw_pcm: false,
            has_format_type_iv: false,
            iso_out_endpoint: None,
            max_packet_size: 0,
            interval: 1,
            sync_type: UacSyncType::None,
            synch_address: None,
            candidate_feedback_eps: Vec::new(),
            supports_ep_sample_rate_ctrl: true,
            last_endpoint_was_iso_out: false,
            discrete_sample_rates: Vec::new(),
            continuous_rate_range: None,
        }
    }
}

impl Default for UacSyncType {
    fn default() -> Self {
        Self::None
    }
}

impl PendingAltSetting {
    fn finalize(self) -> Option<UacAltSetting> {
        if self.rejected_non_pcm {
            return None;
        }
        let iso_out_endpoint = self.iso_out_endpoint?;
        if self.channels == 0 || self.subslot_bytes == 0 {
            return None;
        }
        let bit_resolution = if self.bit_resolution > 0 {
            self.bit_resolution
        } else {
            self.subslot_bytes.saturating_mul(8)
        };
        let format = if let Some(explicit) = self.format {
            if explicit == UacStreamFormat::DsdNativeUac32 && self.subslot_bytes != 4 {
                UacStreamFormat::NativeDsdRaw
            } else {
                explicit
            }
        } else if self.has_dual_raw_pcm {
            if self.subslot_bytes == 4 && bit_resolution == 32 {
                UacStreamFormat::DsdNativeUac32
            } else {
                UacStreamFormat::NativeDsdRaw
            }
        } else if self.has_format_type_iv {
            if self.subslot_bytes == 4 && bit_resolution == 32 {
                UacStreamFormat::DsdNativeUac32
            } else {
                UacStreamFormat::NativeDsdRaw
            }
        } else if bit_resolution == 1 {
            UacStreamFormat::NativeDsdRaw
        } else {
            UacStreamFormat::Pcm
        };

        // Resolve explicit feedback ISO IN endpoint deterministically regardless of IN/OUT
        // descriptor order, honoring UAC1 `bSynchAddress` and UAC2 explicit feedback usage (`0x01`),
        // plus Savitech/XMOS async endpoints that set `usage == 0x00` with 3..8-byte feedback packets.
        let mut feedback_in_endpoint: Option<u8> = None;
        let mut feedback_max_packet_size: u16 = 0;

        if let Some(synch_ep) = self.synch_address.filter(|&ep| (ep & 0x80) != 0) {
            if let Some(matched) = self
                .candidate_feedback_eps
                .iter()
                .find(|c| c.ep_addr == synch_ep)
            {
                feedback_in_endpoint = Some(matched.ep_addr);
                feedback_max_packet_size = matched.max_packet_size & 0x07FF;
            } else if self.sync_type == UacSyncType::Asynchronous {
                feedback_in_endpoint = Some(synch_ep);
            }
        }

        if feedback_in_endpoint.is_none() {
            if let Some(explicit_fb) = self
                .candidate_feedback_eps
                .iter()
                .find(|c| c.usage == 0x01)
            {
                feedback_in_endpoint = Some(explicit_fb.ep_addr);
                feedback_max_packet_size = explicit_fb.max_packet_size & 0x07FF;
            } else if self.sync_type == UacSyncType::Asynchronous {
                if let Some(async_small_in) = self.candidate_feedback_eps.iter().find(|c| {
                    let pkt = c.max_packet_size & 0x07FF;
                    c.usage == 0x00 && (3..=8).contains(&pkt)
                }) {
                    feedback_in_endpoint = Some(async_small_in.ep_addr);
                    feedback_max_packet_size = async_small_in.max_packet_size & 0x07FF;
                }
            }
        }

        Some(UacAltSetting {
            interface_num: self.interface_num,
            alt_setting: self.alt_setting,
            channels: self.channels,
            subslot_bytes: self.subslot_bytes,
            bit_resolution,
            format,
            iso_out_endpoint,
            max_packet_size: self.max_packet_size,
            interval: self.interval.max(1),
            sync_type: self.sync_type,
            feedback_in_endpoint,
            feedback_max_packet_size,
            terminal_link: self.terminal_link,
            supports_ep_sample_rate_ctrl: self.supports_ep_sample_rate_ctrl,
            discrete_sample_rates: self.discrete_sample_rates,
            continuous_rate_range: self.continuous_rate_range,
        })
    }
}

fn decode_sync_type(bm_attributes: u8) -> UacSyncType {
    match (bm_attributes >> 2) & 0x03 {
        1 => UacSyncType::Asynchronous,
        2 => UacSyncType::Adaptive,
        3 => UacSyncType::Synchronous,
        _ => UacSyncType::None,
    }
}

#[derive(Default)]
struct RawConfigAccum {
    config_value: u8,
    uac_version: Option<UacVersion>,
    control_interface: Option<u8>,
    clock_sources: Vec<UacClockSource>,
    clock_selectors: Vec<UacClockSelector>,
    clock_multipliers: Vec<UacClockMultiplier>,
    input_terminals: Vec<UacInputTerminal>,
    output_terminals: Vec<UacOutputTerminal>,
    feature_units: Vec<UacFeatureUnit>,
    alt_settings: Vec<UacAltSetting>,
}

/// Infer whether a parsed UAC topology operates at USB High-Speed/SuperSpeed (`8,000` microframes/sec)
/// vs Full-Speed (`1,000` frames/sec) when Linux `USBDEVFS_GET_SPEED` is unavailable (offline tests).
///
/// Fixes a critical UAC 1.0 bug where USB 2.0 Full-Speed classic R2R DACs set `bcdUSB = 0x0200`
/// while running at `12 Mbps` (`1,000` frames/sec): sizing packets for `8,000` microframes/sec
/// would send 1/8th the required samples per `1 ms` frame.
fn infer_descriptor_high_speed(
    bcd_usb: Option<u16>,
    uac_version: UacVersion,
    alt_settings: &[UacAltSetting],
) -> bool {
    if let Some(bcd) = bcd_usb {
        if bcd < 0x0200 {
            return false;
        }
    }
    if uac_version == UacVersion::Uac2 {
        return true;
    }
    // UAC 1.0 with bcdUSB >= 0x0200 (or omitted device descriptor):
    // If any endpoint uses High-Speed high-bandwidth transactions (bits 12:11 != 0) or has a
    // `wMaxPacketSize` too small to carry its declared rate at 1,000 frames/sec, it is High-Speed;
    // otherwise classic UAC 1.0 operates at Full-Speed (1,000 frames/sec).
    let mut saw_rate_budget = false;
    for alt in alt_settings {
        if ((alt.max_packet_size >> 11) & 0x03) != 0 {
            return true;
        }
        let max_alt_rate = alt
            .discrete_sample_rates
            .iter()
            .copied()
            .max()
            .or_else(|| alt.continuous_rate_range.map(|(_, hi)| hi))
            .unwrap_or(0);
        let frame_bytes = (alt.channels as usize).saturating_mul(alt.subslot_bytes as usize);
        let max_pkt = alt.effective_max_packet_bytes();
        if max_alt_rate > 0 && frame_bytes > 0 && max_pkt > 0 {
            saw_rate_budget = true;
            let fs_needed = ((max_alt_rate as usize) + 999) / 1000 * frame_bytes;
            if fs_needed > max_pkt {
                return true;
            }
        }
    }
    if saw_rate_budget {
        false
    } else {
        bcd_usb.unwrap_or(0x0200) >= 0x0200
    }
}

fn finalize_config_topology(
    cfg: RawConfigAccum,
    bcd_usb: Option<u16>,
) -> Option<UacDeviceTopology> {
    if cfg.alt_settings.is_empty() {
        return None;
    }
    let mut uac_version = cfg.uac_version.unwrap_or(UacVersion::Uac1);
    if !cfg.clock_sources.is_empty()
        || !cfg.clock_selectors.is_empty()
        || !cfg.clock_multipliers.is_empty()
    {
        uac_version = UacVersion::Uac2;
    }
    let is_high_speed = infer_descriptor_high_speed(bcd_usb, uac_version, &cfg.alt_settings);

    // Claim ONLY AudioStreaming interfaces that actually expose at least one playback (ISO OUT)
    // AltSetting. Never claim inline-remote HID (0x03), DFU, Vendor, or capture-only Mic interfaces!
    let mut playback_streaming_ifaces = BTreeSet::new();
    for alt in &cfg.alt_settings {
        playback_streaming_ifaces.insert(alt.interface_num);
    }

    let mut rates_set = BTreeSet::new();
    for alt in &cfg.alt_settings {
        for &r in &alt.discrete_sample_rates {
            rates_set.insert(r);
        }
        if let Some((lo, hi)) = alt.continuous_rate_range {
            let mut matched_std = false;
            for &cand in &AUDIOPHILE_SAMPLE_RATES {
                if cand >= lo && cand <= hi {
                    rates_set.insert(cand);
                    matched_std = true;
                }
            }
            if !matched_std && lo > 0 && hi >= lo {
                rates_set.insert(lo);
                rates_set.insert(hi);
            }
        }
    }

    // UAC2 devices advertise exact clock frequencies via `GET_RANGE`; until queried on hardware,
    // keep a conservative placeholder set filtered by max packet bandwidth.
    if rates_set.is_empty() && uac_version == UacVersion::Uac2 {
        let max_pkt = cfg
            .alt_settings
            .iter()
            .map(UacAltSetting::effective_max_packet_bytes)
            .max()
            .unwrap_or(0);
        let pkts_per_sec = if is_high_speed { 8000usize } else { 1000usize };
        for &cand in &AUDIOPHILE_SAMPLE_RATES {
            let needed =
                ((cand as usize) + (pkts_per_sec - 1)) / pkts_per_sec * 2 * 3;
            if max_pkt == 0 || needed <= max_pkt {
                rates_set.insert(cand);
            }
        }
    }

    let supported_sample_rates: Vec<u32> = rates_set.into_iter().collect();
    let max_sample_rate = supported_sample_rates.iter().copied().max().unwrap_or(0);
    let max_bit_depth = cfg
        .alt_settings
        .iter()
        .filter(|a| a.format == UacStreamFormat::Pcm)
        .map(|a| a.bit_resolution as u16)
        .max()
        .unwrap_or(16);
    let supports_dop = cfg.alt_settings.iter().any(UacAltSetting::supports_dop)
        && supported_sample_rates.iter().any(|&r| r >= 176_400);
    let supports_native_dsd = cfg
        .alt_settings
        .iter()
        .any(UacAltSetting::supports_native_dsd_4byte);

    Some(UacDeviceTopology {
        uac_version,
        is_high_speed,
        configuration_value: cfg.config_value,
        control_interface: cfg.control_interface.unwrap_or(0),
        has_control_interface: cfg.control_interface.is_some(),
        streaming_interfaces: playback_streaming_ifaces.into_iter().collect(),
        clock_sources: cfg.clock_sources,
        clock_selectors: cfg.clock_selectors,
        clock_multipliers: cfg.clock_multipliers,
        input_terminals: cfg.input_terminals,
        output_terminals: cfg.output_terminals,
        feature_units: cfg.feature_units,
        alt_settings: cfg.alt_settings,
        supported_sample_rates,
        supports_dop,
        supports_native_dsd,
        max_bit_depth,
        max_sample_rate,
    })
}

/// Parse a raw USB descriptor stream (device + one or more configuration descriptors concatenated,
/// as returned by `usbfs` `pread()` or `GET_DESCRIPTOR`) into a [`UacDeviceTopology`].
pub fn parse_uac_descriptors(raw: &[u8]) -> AppResult<UacDeviceTopology> {
    parse_uac_descriptors_for_config(raw, None)
}

/// Parse a raw USB descriptor stream, optionally selecting the exact active `bConfigurationValue`
/// when a composite/dual-mode USB DAC exposes multiple configurations (e.g. UAC2 Config 1 + UAC1 Config 2).
pub fn parse_uac_descriptors_for_config(
    raw: &[u8],
    preferred_config_value: Option<u8>,
) -> AppResult<UacDeviceTopology> {
    if raw.len() < 4 {
        return Err(AppError::InvalidInput(
            "USB 描述符长度不足，无法识别音频设备".to_string(),
        ));
    }

    let mut bcd_usb: Option<u16> = None;
    let mut configs: Vec<RawConfigAccum> = Vec::new();
    let mut cur_cfg = RawConfigAccum::default();
    let mut saw_config_desc = false;

    let mut cur_iface_class: u8 = 0;
    let mut cur_iface_subclass: u8 = 0;
    let mut cur_iface_protocol: u8 = 0;
    let mut pending: Option<PendingAltSetting> = None;

    let mut offset = 0usize;
    while offset + 2 <= raw.len() {
        let len = raw[offset] as usize;
        if len < 2 || offset + len > raw.len() {
            break;
        }
        let desc = &raw[offset..offset + len];
        let dtype = desc[1];
        offset += len;

        match dtype {
            USB_DT_DEVICE if len >= 18 => {
                bcd_usb = Some(u16::from_le_bytes([desc[2], desc[3]]));
            }
            USB_DT_CONFIG if len >= 9 => {
                if let Some(prev) = pending.take().and_then(PendingAltSetting::finalize) {
                    cur_cfg.alt_settings.push(prev);
                }
                if saw_config_desc {
                    configs.push(cur_cfg);
                    cur_cfg = RawConfigAccum::default();
                }
                saw_config_desc = true;
                cur_cfg.config_value = desc[5];
                cur_iface_class = 0;
                cur_iface_subclass = 0;
                cur_iface_protocol = 0;
            }
            USB_DT_INTERFACE if len >= 9 => {
                if let Some(prev) = pending.take().and_then(PendingAltSetting::finalize) {
                    cur_cfg.alt_settings.push(prev);
                }

                let iface_num = desc[2];
                let alt_num = desc[3];
                cur_iface_class = desc[5];
                cur_iface_subclass = desc[6];
                cur_iface_protocol = desc[7];

                if cur_iface_class == USB_CLASS_AUDIO {
                    if cur_iface_protocol == UAC_PROTOCOL_V2 {
                        cur_cfg.uac_version = Some(UacVersion::Uac2);
                    } else if cur_cfg.uac_version.is_none() {
                        cur_cfg.uac_version = Some(UacVersion::Uac1);
                    }
                    if cur_iface_subclass == USB_SUBCLASS_AUDIOCONTROL
                        && cur_cfg.control_interface.is_none()
                    {
                        cur_cfg.control_interface = Some(iface_num);
                    } else if cur_iface_subclass == USB_SUBCLASS_AUDIOSTREAMING && alt_num > 0 {
                        pending = Some(PendingAltSetting {
                            interface_num: iface_num,
                            alt_setting: alt_num,
                            protocol: cur_iface_protocol,
                            ..Default::default()
                        });
                    }
                }
            }
            USB_DT_CS_INTERFACE if len >= 3 && cur_iface_class == USB_CLASS_AUDIO => {
                let subtype = desc[2];
                if cur_iface_subclass == USB_SUBCLASS_AUDIOCONTROL {
                    if cur_iface_protocol == UAC_PROTOCOL_V2 {
                        cur_cfg.uac_version = Some(UacVersion::Uac2);
                        match subtype {
                            UAC_CS_INPUT_TERMINAL if len >= 9 => {
                                let terminal_id = desc[3];
                                let terminal_type = u16::from_le_bytes([desc[4], desc[5]]);
                                let assoc_terminal = desc[6];
                                let clock_source_id = desc[7];
                                cur_cfg.input_terminals.push(UacInputTerminal {
                                    terminal_id,
                                    terminal_type,
                                    assoc_terminal,
                                    clock_source_id,
                                });
                            }
                            UAC_CS_OUTPUT_TERMINAL if len >= 10 => {
                                let terminal_id = desc[3];
                                let terminal_type = u16::from_le_bytes([desc[4], desc[5]]);
                                let source_id = desc[7];
                                let clock_source_id = desc[8];
                                cur_cfg.output_terminals.push(UacOutputTerminal {
                                    terminal_id,
                                    terminal_type,
                                    source_id,
                                    clock_source_id,
                                });
                            }
                            UAC_CS_FEATURE_UNIT if len >= 9 => {
                                let unit_id = desc[3];
                                let source_id = desc[4];
                                let master_bma =
                                    u32::from_le_bytes([desc[5], desc[6], desc[7], desc[8]]);
                                let has_master_mute = (master_bma & 0x03) == 0x03;
                                let has_master_volume = ((master_bma >> 2) & 0x03) == 0x03;
                                let mut ch_mute_mask = 0u32;
                                let mut ch_vol_mask = 0u32;
                                // Standard UAC2 includes 1-byte `iFeature` (`len = 6 + 4*N`);
                                // tolerate quirky dongles omitting `iFeature` (`len = 5 + 4*N`).
                                let payload_end = if (len - 5) % 4 == 0 {
                                    len
                                } else {
                                    len.saturating_sub(1)
                                };
                                let mut pos = 9usize;
                                let mut ch_idx = 0u32;
                                while pos + 4 <= payload_end && ch_idx < 32 {
                                    let bma = u32::from_le_bytes([
                                        desc[pos],
                                        desc[pos + 1],
                                        desc[pos + 2],
                                        desc[pos + 3],
                                    ]);
                                    if (bma & 0x03) == 0x03 {
                                        ch_mute_mask |= 1u32 << ch_idx;
                                    }
                                    if ((bma >> 2) & 0x03) == 0x03 {
                                        ch_vol_mask |= 1u32 << ch_idx;
                                    }
                                    pos += 4;
                                    ch_idx += 1;
                                }
                                cur_cfg.feature_units.push(UacFeatureUnit {
                                    unit_id,
                                    source_id,
                                    has_master_mute,
                                    has_master_volume,
                                    channel_mute_mask: ch_mute_mask,
                                    channel_volume_mask: ch_vol_mask,
                                });
                            }
                            UAC2_CS_CLOCK_SOURCE if len >= 8 => {
                                let clock_id = desc[3];
                                let attributes = desc[4];
                                let controls = desc[5];
                                let assoc_terminal = desc[6];
                                // `bmControls` bits 1:0 == 0b11 means read/write frequency control
                                let is_programmable_freq = (controls & 0x03) == 0x03;
                                cur_cfg.clock_sources.push(UacClockSource {
                                    clock_id,
                                    attributes,
                                    controls,
                                    is_programmable_freq,
                                    assoc_terminal,
                                    supported_sample_rates: Vec::new(),
                                });
                            }
                            UAC2_CS_CLOCK_SELECTOR if len >= 6 => {
                                let selector_id = desc[3];
                                let nr_in = desc[4] as usize;
                                let mut source_ids = Vec::with_capacity(nr_in);
                                for idx in 0..nr_in {
                                    if let Some(&sid) = desc.get(5 + idx) {
                                        source_ids.push(sid);
                                    }
                                }
                                cur_cfg.clock_selectors.push(UacClockSelector {
                                    selector_id,
                                    source_ids,
                                });
                            }
                            UAC2_CS_CLOCK_MULTIPLIER if len >= 7 => {
                                let multiplier_id = desc[3];
                                let source_id = desc[4];
                                let controls = desc[5];
                                cur_cfg.clock_multipliers.push(UacClockMultiplier {
                                    multiplier_id,
                                    source_id,
                                    controls,
                                });
                            }
                            _ => {}
                        }
                    } else {
                        // UAC1 AudioControl class-specific descriptors
                        match subtype {
                            UAC_CS_INPUT_TERMINAL if len >= 8 => {
                                let terminal_id = desc[3];
                                let terminal_type = u16::from_le_bytes([desc[4], desc[5]]);
                                let assoc_terminal = desc[6];
                                cur_cfg.input_terminals.push(UacInputTerminal {
                                    terminal_id,
                                    terminal_type,
                                    assoc_terminal,
                                    clock_source_id: 0,
                                });
                            }
                            UAC_CS_OUTPUT_TERMINAL if len >= 9 => {
                                let terminal_id = desc[3];
                                let terminal_type = u16::from_le_bytes([desc[4], desc[5]]);
                                let source_id = desc[7];
                                cur_cfg.output_terminals.push(UacOutputTerminal {
                                    terminal_id,
                                    terminal_type,
                                    source_id,
                                    clock_source_id: 0,
                                });
                            }
                            UAC_CS_FEATURE_UNIT if len >= 7 => {
                                let unit_id = desc[3];
                                let source_id = desc[4];
                                let ctrl_size = (desc[5] as usize).max(1);
                                let payload_end = if ctrl_size >= 2
                                    && (len - 7) % ctrl_size != 0
                                    && (len - 6) % ctrl_size == 0
                                {
                                    len
                                } else {
                                    len.saturating_sub(1)
                                };
                                if 6 + ctrl_size <= len {
                                    let master_b0 = desc[6];
                                    let has_master_mute = (master_b0 & 0x01) != 0;
                                    let has_master_volume = (master_b0 & 0x02) != 0;
                                    let mut ch_mute_mask = 0u32;
                                    let mut ch_vol_mask = 0u32;
                                    let mut pos = 6 + ctrl_size;
                                    let mut ch_idx = 0u32;
                                    while pos + ctrl_size <= payload_end && ch_idx < 32 {
                                        let b0 = desc[pos];
                                        if (b0 & 0x01) != 0 {
                                            ch_mute_mask |= 1u32 << ch_idx;
                                        }
                                        if (b0 & 0x02) != 0 {
                                            ch_vol_mask |= 1u32 << ch_idx;
                                        }
                                        pos += ctrl_size;
                                        ch_idx += 1;
                                    }
                                    cur_cfg.feature_units.push(UacFeatureUnit {
                                        unit_id,
                                        source_id,
                                        has_master_mute,
                                        has_master_volume,
                                        channel_mute_mask: ch_mute_mask,
                                        channel_volume_mask: ch_vol_mask,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                } else if cur_iface_subclass == USB_SUBCLASS_AUDIOSTREAMING {
                    if let Some(ref mut p) = pending {
                        if p.protocol == UAC_PROTOCOL_V2 {
                            // UAC2 AudioStreaming class-specific descriptors
                            if subtype == UAC_AS_GENERAL && len >= 16 {
                                p.terminal_link = desc[3];
                                let b_format_type = desc[5];
                                let bm_formats =
                                    u32::from_le_bytes([desc[6], desc[7], desc[8], desc[9]]);
                                let nr_channels = desc[10];
                                p.channels = nr_channels;
                                if b_format_type == UAC2_FORMAT_TYPE_I_DSD_U32 {
                                    p.format = Some(UacStreamFormat::DsdNativeUac32);
                                } else if b_format_type == UAC2_FORMAT_TYPE_IV {
                                    p.has_format_type_iv = true;
                                } else if (bm_formats & UAC2_FORMAT_TYPE_I_RAW_DATA) != 0
                                    && (bm_formats & UAC2_FORMAT_TYPE_I_PCM) == 0
                                {
                                    p.format = Some(UacStreamFormat::NativeDsdRaw);
                                } else if (bm_formats & UAC2_FORMAT_TYPE_I_RAW_DATA) != 0
                                    && (bm_formats & UAC2_FORMAT_TYPE_I_PCM) != 0
                                {
                                    // Dual-flagged RAW_DATA | PCM endpoint: finalized as `DsdNativeUac32`
                                    // for 4-byte / 32-bit subslots or `NativeDsdRaw` otherwise.
                                    p.has_dual_raw_pcm = true;
                                } else if (bm_formats & UAC2_FORMAT_TYPE_I_PCM) != 0 {
                                    p.format = Some(UacStreamFormat::Pcm);
                                } else if bm_formats != 0 {
                                    // Reject IEEE_FLOAT-only / IEC61937 compressed non-PCM AltSettings
                                    p.rejected_non_pcm = true;
                                }
                            } else if subtype == UAC_FORMAT_TYPE && len >= 6 {
                                let format_type = desc[3];
                                if format_type == UAC2_FORMAT_TYPE_I
                                    || format_type == UAC2_FORMAT_TYPE_I_DSD_U32
                                    || format_type == UAC2_FORMAT_TYPE_IV
                                {
                                    p.subslot_bytes = desc[4];
                                    p.bit_resolution = desc[5];
                                    if format_type == UAC2_FORMAT_TYPE_I_DSD_U32 {
                                        p.format = Some(UacStreamFormat::DsdNativeUac32);
                                    } else if format_type == UAC2_FORMAT_TYPE_IV {
                                        p.has_format_type_iv = true;
                                    } else if desc[5] == 1 && p.format.is_none() {
                                        p.format = Some(UacStreamFormat::NativeDsdRaw);
                                    }
                                } else {
                                    p.rejected_non_pcm = true;
                                }
                            }
                        } else {
                            // UAC1 AudioStreaming class-specific descriptors
                            if subtype == UAC_AS_GENERAL && len >= 7 {
                                p.terminal_link = desc[3];
                                let format_tag = u16::from_le_bytes([desc[5], desc[6]]);
                                if format_tag == 0x0001 {
                                    p.format = Some(UacStreamFormat::Pcm);
                                } else if format_tag != 0x0000 {
                                    // Reject non-linear PCM UAC1 formats (e.g. IEEE_FLOAT, AC-3, MPEG)
                                    p.rejected_non_pcm = true;
                                }
                            } else if subtype == UAC_FORMAT_TYPE && len >= 8 {
                                let format_type = desc[3];
                                if format_type == 1 {
                                    p.channels = desc[4];
                                    p.subslot_bytes = desc[5];
                                    p.bit_resolution = desc[6];
                                    let sam_freq_type = desc[7];
                                    if sam_freq_type == 0 && len >= 14 {
                                        let lo = (desc[8] as u32)
                                            | ((desc[9] as u32) << 8)
                                            | ((desc[10] as u32) << 16);
                                        let hi = (desc[11] as u32)
                                            | ((desc[12] as u32) << 8)
                                            | ((desc[13] as u32) << 16);
                                        p.continuous_rate_range = Some((lo, hi));
                                    } else if sam_freq_type > 0 {
                                        let count = sam_freq_type as usize;
                                        for i in 0..count {
                                            let base = 8 + i * 3;
                                            if base + 3 <= len {
                                                let rate = (desc[base] as u32)
                                                    | ((desc[base + 1] as u32) << 8)
                                                    | ((desc[base + 2] as u32) << 16);
                                                if rate > 0 {
                                                    p.discrete_sample_rates.push(rate);
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    p.rejected_non_pcm = true;
                                }
                            }
                        }
                    }
                }
            }
            USB_DT_ENDPOINT if len >= 7 && cur_iface_class == USB_CLASS_AUDIO => {
                if cur_iface_subclass == USB_SUBCLASS_AUDIOSTREAMING {
                    if let Some(ref mut p) = pending {
                        let ep_addr = desc[2];
                        let bm_attr = desc[3];
                        let max_pkt = u16::from_le_bytes([desc[4], desc[5]]);
                        let interval = desc[6];

                        let transfer_type = bm_attr & 0x03;
                        p.last_endpoint_was_iso_out = false;
                        if transfer_type == 0x01 {
                            let is_in = (ep_addr & 0x80) != 0;
                            let usage = (bm_attr >> 4) & 0x03;
                            if !is_in && p.iso_out_endpoint.is_none() {
                                p.iso_out_endpoint = Some(ep_addr);
                                p.max_packet_size = max_pkt;
                                p.interval = interval;
                                p.sync_type = decode_sync_type(bm_attr);
                                p.last_endpoint_was_iso_out = true;
                                // UAC1 9-byte Audio Endpoint Descriptor carries `bSynchAddress` at byte 8.
                                if len >= 9 && desc[8] != 0 {
                                    p.synch_address = Some(desc[8]);
                                }
                            } else if is_in {
                                p.candidate_feedback_eps.push(CandidateFeedbackEp {
                                    ep_addr,
                                    usage,
                                    max_packet_size: max_pkt,
                                });
                            }
                        }
                    }
                }
            }
            USB_DT_CS_ENDPOINT if len >= 4 && cur_iface_class == USB_CLASS_AUDIO => {
                if cur_iface_subclass == USB_SUBCLASS_AUDIOSTREAMING {
                    if let Some(ref mut p) = pending {
                        let subtype = desc[2];
                        if subtype == UAC_EP_GENERAL && p.last_endpoint_was_iso_out {
                            let bm_attributes = desc[3];
                            if p.protocol != UAC_PROTOCOL_V2 {
                                // UAC1 `EP_GENERAL` `bmAttributes` bit 0 == `SAMPLING_FREQ_CONTROL` support.
                                // Classic fixed-rate-per-altsetting R2R DACs set bit 0 == 0 and STALL
                                // EP0 if sent `SET_CUR(SAMPLING_FREQ_CONTROL)`.
                                p.supports_ep_sample_rate_ctrl = (bm_attributes & 0x01) != 0;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(prev) = pending.take().and_then(PendingAltSetting::finalize) {
        cur_cfg.alt_settings.push(prev);
    }
    configs.push(cur_cfg);

    let mut built_topologies: Vec<UacDeviceTopology> = configs
        .into_iter()
        .filter_map(|c| finalize_config_topology(c, bcd_usb))
        .collect();

    if built_topologies.is_empty() {
        return Err(AppError::AudioEngineUnavailable(
            "未在 USB 描述符中检测到可用的 UAC1/UAC2 音频输出端点".to_string(),
        ));
    }

    if let Some(pref_cfg) = preferred_config_value.filter(|&v| v > 0) {
        if let Some(idx) = built_topologies
            .iter()
            .position(|t| t.configuration_value == pref_cfg)
        {
            return Ok(built_topologies.swap_remove(idx));
        }
    }

    // When multiple configurations exist and active config was not specified, prefer UAC2 over UAC1 fallback.
    if let Some(uac2_idx) = built_topologies
        .iter()
        .position(|t| t.uac_version == UacVersion::Uac2)
    {
        return Ok(built_topologies.swap_remove(uac2_idx));
    }

    Ok(built_topologies.swap_remove(0))
}

/// Decode a UAC2 `GET_RANGE` Layout-3 parameter block returned by `CS_SAM_FREQ_CONTROL`.
///
/// Format (UAC2 Spec 5.2.3.1.2):
/// `[wNumSubRanges: u16 LE]` followed by `N` tuples of `(dMIN: u32 LE, dMAX: u32 LE, dRES: u32 LE)`.
pub fn parse_uac2_sample_rate_ranges(buf: &[u8]) -> Vec<u32> {
    if buf.len() < 2 {
        return Vec::new();
    }
    let num_subranges = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let mut out = BTreeSet::new();
    let max_entries = ((buf.len() - 2) / 12).min(num_subranges);

    for i in 0..max_entries {
        let base = 2 + i * 12;
        let d_min = u32::from_le_bytes([buf[base], buf[base + 1], buf[base + 2], buf[base + 3]]);
        let d_max = u32::from_le_bytes([
            buf[base + 4],
            buf[base + 5],
            buf[base + 6],
            buf[base + 7],
        ]);
        let d_res = u32::from_le_bytes([
            buf[base + 8],
            buf[base + 9],
            buf[base + 10],
            buf[base + 11],
        ]);
        if d_min == 0 || d_max < d_min {
            continue;
        }
        if d_min == d_max {
            out.insert(d_min);
            continue;
        }
        for &rate in &AUDIOPHILE_SAMPLE_RATES {
            if rate >= d_min && rate <= d_max {
                if d_res == 0 || (rate - d_min) % d_res == 0 {
                    out.insert(rate);
                }
            }
        }
    }

    out.into_iter().collect()
}

/// Select the highest-fidelity alternate setting matching format, channels, bit-depth, and rate.
///
/// For Native DSD (`want_native_dsd == true`), strictly requires `alt.subslot_bytes == 4` because
/// `DsdNativeUac32Stream` emits 4-byte 32-bit words per channel, preventing frame stride mismatch
/// on 3-byte subslot USB descriptors.
pub fn select_best_alt_setting(
    topology: &UacDeviceTopology,
    target_rate: u32,
    target_bits: u16,
    target_channels: u16,
    want_native_dsd: bool,
) -> Option<&UacAltSetting> {
    let mode = if want_native_dsd {
        UsbStreamMode::NativeDsd
    } else {
        UsbStreamMode::Pcm
    };
    select_best_alt_setting_for_mode(topology, target_rate, target_bits, target_channels, mode)
}

/// Select the highest-fidelity alternate setting for an explicit [`UsbStreamMode`]:
/// - [`UsbStreamMode::NativeDsd`]: strictly 4-byte subslot Native DSD (`0x81` `DsdNativeUac32` > `RAW_DATA`).
/// - [`UsbStreamMode::Dop`]: strictly DoP-capable PCM (`>= 2ch`, `>= 24-bit`, `subslot_bytes >= 3`).
/// - [`UsbStreamMode::Pcm`]: lossless bit-exact container (`bit_resolution >= target_bits`),
///   preferring `Asynchronous` clock sync over `Adaptive`/`Synchronous`.
pub fn select_best_alt_setting_for_mode(
    topology: &UacDeviceTopology,
    target_rate: u32,
    target_bits: u16,
    target_channels: u16,
    mode: UsbStreamMode,
) -> Option<&UacAltSetting> {
    let want_native_dsd = mode.is_native_dsd();
    topology
        .alt_settings
        .iter()
        .filter(|a| match mode {
            UsbStreamMode::NativeDsd => a.supports_native_dsd_4byte(),
            UsbStreamMode::Dop => a.supports_dop(),
            UsbStreamMode::Pcm => a.format == UacStreamFormat::Pcm,
        })
        .filter(|a| a.channels as u16 >= target_channels.max(1))
        .filter(|a| a.supports_rate(target_rate))
        .max_by_key(|a| {
            let exact_ch = u8::from(a.channels as u16 == target_channels);
            let uac32_bonus =
                u8::from(want_native_dsd && a.format == UacStreamFormat::DsdNativeUac32);
            let lossless_depth = u8::from((a.bit_resolution as u16) >= target_bits);
            let async_bonus = u8::from(a.sync_type == UacSyncType::Asynchronous);
            let bit_fit = if (a.bit_resolution as u16) >= target_bits {
                // Prefer exact match, else smallest superset (e.g. 24-bit in 24/32-bit container)
                100u16.saturating_sub((a.bit_resolution as u16).saturating_sub(target_bits))
            } else {
                a.bit_resolution as u16
            };
            (
                exact_ch,
                uac32_bonus,
                lossless_depth,
                async_bonus,
                bit_fit,
                a.subslot_bytes,
                a.effective_max_packet_bytes(),
            )
        })
}

/// Build UAC2 `SET_CUR` control request for `CS_SAM_FREQ_CONTROL` (`44.1k–768kHz`).
pub fn build_uac2_set_sample_rate_ctrl(
    control_iface: u8,
    clock_id: u8,
    sample_rate: u32,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_CUR,
        w_value: (UAC2_CS_SAM_FREQ_CONTROL as u16) << 8,
        w_index: ((clock_id as u16) << 8) | (control_iface as u16),
        data: sample_rate.to_le_bytes().to_vec(),
    }
}

/// Build UAC2 `GET_RANGE` control request for `CS_SAM_FREQ_CONTROL`.
pub fn build_uac2_get_sample_rate_range_ctrl(
    control_iface: u8,
    clock_id: u8,
    max_len: usize,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_RANGE,
        w_value: (UAC2_CS_SAM_FREQ_CONTROL as u16) << 8,
        w_index: ((clock_id as u16) << 8) | (control_iface as u16),
        data: vec![0u8; max_len.clamp(16, 512)],
    }
}

/// Build UAC2 `SET_CUR` control request selecting a clock input pin on a `CLOCK_SELECTOR`.
pub fn build_uac2_set_clock_selector_ctrl(
    control_iface: u8,
    selector_id: u8,
    pin_index: u8,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_CUR,
        w_value: (UAC2_CX_CLOCK_SELECTOR_CONTROL as u16) << 8,
        w_index: ((selector_id as u16) << 8) | (control_iface as u16),
        data: vec![pin_index.max(1)],
    }
}

fn walk_clock_graph_upstream(
    topology: &UacDeviceTopology,
    entity_id: u8,
    visited: &mut Vec<u8>,
    selector_stack: &mut Vec<(u8, u8)>,
    multiplier_stack: &mut Vec<u8>,
    out_routes: &mut Vec<Uac2ResolvedClockRoute>,
) {
    if entity_id == 0 || visited.contains(&entity_id) || visited.len() >= 12 {
        return;
    }
    visited.push(entity_id);

    if let Some(src) = topology
        .clock_sources
        .iter()
        .find(|c| c.clock_id == entity_id)
    {
        let mut hops = selector_stack.clone();
        // Order from upstream (closest to CLOCK_SOURCE) toward downstream (closest to TERMINAL).
        hops.reverse();
        let mut mults = multiplier_stack.clone();
        mults.reverse();
        out_routes.push(Uac2ResolvedClockRoute {
            clock_source_id: src.clock_id,
            is_programmable_freq: src.is_programmable_freq,
            selector_hops: hops,
            multiplier_ids: mults,
        });
    } else if let Some(mult) = topology
        .clock_multipliers
        .iter()
        .find(|m| m.multiplier_id == entity_id)
    {
        multiplier_stack.push(mult.multiplier_id);
        walk_clock_graph_upstream(
            topology,
            mult.source_id,
            visited,
            selector_stack,
            multiplier_stack,
            out_routes,
        );
        multiplier_stack.pop();
    } else if let Some(sel) = topology
        .clock_selectors
        .iter()
        .find(|s| s.selector_id == entity_id)
    {
        for (idx, &pin_src_id) in sel.source_ids.iter().enumerate() {
            let pin = idx.saturating_add(1).min(u8::MAX as usize) as u8;
            selector_stack.push((sel.selector_id, pin));
            walk_clock_graph_upstream(
                topology,
                pin_src_id,
                visited,
                selector_stack,
                multiplier_stack,
                out_routes,
            );
            selector_stack.pop();
        }
    }

    visited.pop();
}

/// Discover all multi-hop UAC2 clock routes (`CLOCK_SOURCE` -> `CLOCK_MULTIPLIER` / `CLOCK_SELECTOR`
/// -> `INPUT_TERMINAL` / `OUTPUT_TERMINAL`) reachable by USB Streaming playback endpoints,
/// excluding unrelated microphone capture clocks whenever USB Streaming terminals are declared.
pub fn resolve_uac2_playback_clock_routes(
    topology: &UacDeviceTopology,
    terminal_link_hint: Option<u8>,
) -> Vec<Uac2ResolvedClockRoute> {
    let mut root_clock_entities = Vec::new();

    if let Some(tid) = terminal_link_hint.filter(|&id| id > 0) {
        if let Some(it) = topology
            .input_terminals
            .iter()
            .find(|t| t.terminal_id == tid && t.clock_source_id > 0)
        {
            root_clock_entities.push(it.clock_source_id);
        }
    }

    if root_clock_entities.is_empty() {
        for it in &topology.input_terminals {
            if it.terminal_type == UAC_TERMINAL_USB_STREAMING && it.clock_source_id > 0 {
                if !root_clock_entities.contains(&it.clock_source_id) {
                    root_clock_entities.push(it.clock_source_id);
                }
            }
        }
    }

    if root_clock_entities.is_empty() {
        for alt in &topology.alt_settings {
            if alt.terminal_link > 0 {
                if let Some(it) = topology
                    .input_terminals
                    .iter()
                    .find(|t| t.terminal_id == alt.terminal_link && t.clock_source_id > 0)
                {
                    if !root_clock_entities.contains(&it.clock_source_id) {
                        root_clock_entities.push(it.clock_source_id);
                    }
                }
            }
        }
    }

    if root_clock_entities.is_empty() {
        for ot in &topology.output_terminals {
            if ot.terminal_type != UAC_TERMINAL_USB_STREAMING && ot.clock_source_id > 0 {
                if !root_clock_entities.contains(&ot.clock_source_id) {
                    root_clock_entities.push(ot.clock_source_id);
                }
            }
        }
    }

    let mut routes = Vec::new();
    for root_id in root_clock_entities {
        let mut visited = Vec::new();
        let mut sel_stack = Vec::new();
        let mut mult_stack = Vec::new();
        walk_clock_graph_upstream(
            topology,
            root_id,
            &mut visited,
            &mut sel_stack,
            &mut mult_stack,
            &mut routes,
        );
    }

    // Fallback for synthetic/minimal UAC2 descriptors that omit Input/Output Terminal descriptors.
    if routes.is_empty() {
        for cs in &topology.clock_sources {
            let sel_pkts = collect_multi_hop_selector_hops_for_clock(topology, cs.clock_id);
            let mut mults = Vec::new();
            for m in &topology.clock_multipliers {
                if m.source_id == cs.clock_id {
                    mults.push(m.multiplier_id);
                }
            }
            routes.push(Uac2ResolvedClockRoute {
                clock_source_id: cs.clock_id,
                is_programmable_freq: cs.is_programmable_freq,
                selector_hops: sel_pkts,
                multiplier_ids: mults,
            });
        }
    }

    routes
}

/// Select the optimal UAC2 clock route for `sample_rate` (supporting dual-oscillator `44.1k` vs
/// `48k` crystal `CLOCK_SELECTOR` switching as well as intermediate `CLOCK_MULTIPLIER` hops).
pub fn select_uac2_clock_route_for_rate(
    topology: &UacDeviceTopology,
    terminal_link_hint: Option<u8>,
    sample_rate: u32,
) -> Option<Uac2ResolvedClockRoute> {
    let routes = resolve_uac2_playback_clock_routes(topology, terminal_link_hint);
    if routes.is_empty() {
        return None;
    }

    routes
        .into_iter()
        .max_by_key(|route| {
            let cs_opt = topology
                .clock_sources
                .iter()
                .find(|c| c.clock_id == route.clock_source_id);
            let explicit_rate_match = cs_opt.is_some_and(|cs| {
                !cs.supported_sample_rates.is_empty()
                    && cs.supported_sample_rates.contains(&sample_rate)
            });
            let rate_not_contradicted = cs_opt.is_some_and(|cs| {
                cs.supported_sample_rates.is_empty()
                    || cs.supported_sample_rates.contains(&sample_rate)
            });
            (
                u8::from(explicit_rate_match),
                u8::from(rate_not_contradicted),
                u8::from(route.is_programmable_freq),
            )
        })
}

fn collect_multi_hop_selector_hops_for_clock(
    topology: &UacDeviceTopology,
    clock_id: u8,
) -> Vec<(u8, u8)> {
    // Propagate downstream from `clock_id` through any `CLOCK_MULTIPLIER` and cascaded
    // `CLOCK_SELECTOR` nodes so multi-hop `CLOCK_SOURCE -> CLOCK_MULTIPLIER -> CLOCK_SELECTOR`
    // and `CLOCK_SOURCE -> CLOCK_SELECTOR_A -> CLOCK_SELECTOR_B` chains resolve every pin in order.
    let mut active_entities = vec![clock_id];
    let mut hops: Vec<(u8, u8)> = Vec::new();

    for _depth in 0..8 {
        let mut progressed = false;
        for mult in &topology.clock_multipliers {
            if active_entities.contains(&mult.source_id)
                && !active_entities.contains(&mult.multiplier_id)
            {
                active_entities.push(mult.multiplier_id);
                progressed = true;
            }
        }
        for sel in &topology.clock_selectors {
            if hops.iter().any(|&(sid, _)| sid == sel.selector_id) {
                continue;
            }
            if let Some(pin_idx) = sel
                .source_ids
                .iter()
                .position(|id| active_entities.contains(id))
            {
                let pin = pin_idx.saturating_add(1).min(u8::MAX as usize) as u8;
                hops.push((sel.selector_id, pin));
                if !active_entities.contains(&sel.selector_id) {
                    active_entities.push(sel.selector_id);
                }
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    hops
}

/// Build UAC2 `SET_CUR` control packets for every `CLOCK_SELECTOR` governing `clock_id`
/// (including multi-hop chains through `CLOCK_MULTIPLIER` and cascaded `CLOCK_SELECTOR` units).
///
/// If no selector lists `clock_id` directly or transitively, falls back to the first declared
/// selector's primary input pin (`1`).
pub fn build_uac2_clock_selector_packets(
    topology: &UacDeviceTopology,
    clock_id: u8,
) -> Vec<UacControlPacket> {
    let hops = collect_multi_hop_selector_hops_for_clock(topology, clock_id);
    let mut packets: Vec<UacControlPacket> = hops
        .into_iter()
        .map(|(selector_id, pin)| {
            build_uac2_set_clock_selector_ctrl(topology.control_interface, selector_id, pin)
        })
        .collect();

    if packets.is_empty() {
        if let Some(sel) = topology.clock_selectors.first() {
            if !sel.source_ids.is_empty() {
                packets.push(build_uac2_set_clock_selector_ctrl(
                    topology.control_interface,
                    sel.selector_id,
                    1,
                ));
            }
        }
    }
    packets
}

/// Build UAC1 `SET_CUR` endpoint control request for `SAMPLING_FREQ_CONTROL` (3-byte LE rate).
pub fn build_uac1_set_sample_rate_ctrl(iso_out_ep: u8, sample_rate: u32) -> UacControlPacket {
    let b = sample_rate.to_le_bytes();
    UacControlPacket {
        bm_request_type: USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_ENDPOINT,
        b_request: UAC1_SET_CUR,
        w_value: (UAC1_EP_CS_SAMPLING_FREQ_CONTROL as u16) << 8,
        w_index: iso_out_ep as u16,
        data: vec![b[0], b[1], b[2]],
    }
}

/// Build UAC1/UAC2 hardware `FEATURE_UNIT` `FU_MUTE_CONTROL` (`SET_CUR`) packet (`0` = unmuted, `1` = muted).
///
/// REDLINE #0: Hardware-only DAC mute register control; NEVER touches PCM/DoP/DSD sample bytes.
pub fn build_uac_feature_unit_mute_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
    muted: bool,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_CUR,
        w_value: ((UAC_FU_MUTE_CONTROL as u16) << 8) | (channel as u16),
        w_index: ((unit_id as u16) << 8) | (control_iface as u16),
        data: vec![u8::from(muted)],
    }
}

/// Build UAC1/UAC2 hardware `FEATURE_UNIT` `FU_VOLUME_CONTROL` (`SET_CUR`) packet in `1/256 dB`
/// hardware attenuator steps (`0x0000` = `0.00 dB`).
///
/// REDLINE #0: Hardware-only UAC `FEATURE_UNIT` attenuator control; ZERO software volume scaling.
pub fn build_uac_feature_unit_volume_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
    volume_1_256_db: i16,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_OUT | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_CUR,
        w_value: ((UAC_FU_VOLUME_CONTROL as u16) << 8) | (channel as u16),
        w_index: ((unit_id as u16) << 8) | (control_iface as u16),
        data: volume_1_256_db.to_le_bytes().to_vec(),
    }
}

/// Convert a UAC1/UAC2 signed `1/256 dB` raw register value to decibels.
/// Handles the USB Audio spec `-inf` sentinel (`0x8000` / `-32768`) cleanly as `-128.0 dB`.
#[inline]
pub fn uac_raw_to_db(raw: i16) -> f32 {
    if raw == UAC_VOL_NEG_INF_RAW {
        -128.0
    } else {
        (raw as f32) / 256.0
    }
}

/// Convert decibels to a finite UAC1/UAC2 signed `1/256 dB` register value (never emitting `-inf`).
#[inline]
pub fn db_to_uac_raw(db: f32) -> i16 {
    if !db.is_finite() {
        return 0;
    }
    let clamped = db.clamp(-127.0, 127.0);
    let rounded = (clamped * 256.0).round() as i32;
    rounded.clamp(UAC_VOL_MIN_FINITE_RAW as i32, i16::MAX as i32) as i16
}

/// Clamp and snap `target_raw` (`1/256 dB`) onto hardware `range` (`min_raw..=max_raw`, `res_raw`),
/// rejecting the `-inf` (`-32768`) sentinel so hardware stays smoothly controllable.
pub fn snap_uac_volume_raw(target_raw: i16, range: UacHardwareVolumeRange) -> i16 {
    let min = range.min_raw.max(UAC_VOL_MIN_FINITE_RAW) as i32;
    let max = (range.max_raw as i32).max(min);
    let clamped = (target_raw as i32).clamp(min, max);
    let res = range.res_raw.max(1) as i32;
    if res <= 1 {
        return clamped as i16;
    }
    let offset = clamped - min;
    let steps = (offset + (res / 2)) / res;
    let snapped = (min + steps * res).clamp(min, max);
    snapped as i16
}

/// Build UAC2 `GET_RANGE` control request for `FU_VOLUME_CONTROL` (Layout 2 parameter block).
pub fn build_uac2_get_volume_range_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
    max_len: usize,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_RANGE,
        w_value: ((UAC_FU_VOLUME_CONTROL as u16) << 8) | (channel as u16),
        w_index: ((unit_id as u16) << 8) | (control_iface as u16),
        data: vec![0u8; max_len.clamp(8, 256)],
    }
}

/// Build UAC2 `GET_CUR` control request for `FU_VOLUME_CONTROL` (2-byte signed LE `1/256 dB`).
pub fn build_uac2_get_volume_cur_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request: UAC2_REQ_CUR,
        w_value: ((UAC_FU_VOLUME_CONTROL as u16) << 8) | (channel as u16),
        w_index: ((unit_id as u16) << 8) | (control_iface as u16),
        data: vec![0u8; 2],
    }
}

fn build_uac1_get_volume_req(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
    b_request: u8,
) -> UacControlPacket {
    UacControlPacket {
        bm_request_type: USB_DIR_IN | USB_TYPE_CLASS | USB_RECIP_INTERFACE,
        b_request,
        w_value: ((UAC_FU_VOLUME_CONTROL as u16) << 8) | (channel as u16),
        w_index: ((unit_id as u16) << 8) | (control_iface as u16),
        data: vec![0u8; 2],
    }
}

/// Build UAC1 `GET_MIN` (`0x82`) control request for `FU_VOLUME_CONTROL`.
pub fn build_uac1_get_volume_min_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
) -> UacControlPacket {
    build_uac1_get_volume_req(control_iface, unit_id, channel, UAC1_GET_MIN)
}

/// Build UAC1 `GET_MAX` (`0x83`) control request for `FU_VOLUME_CONTROL`.
pub fn build_uac1_get_volume_max_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
) -> UacControlPacket {
    build_uac1_get_volume_req(control_iface, unit_id, channel, UAC1_GET_MAX)
}

/// Build UAC1 `GET_RES` (`0x84`) control request for `FU_VOLUME_CONTROL`.
pub fn build_uac1_get_volume_res_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
) -> UacControlPacket {
    build_uac1_get_volume_req(control_iface, unit_id, channel, UAC1_GET_RES)
}

/// Build UAC1 `GET_CUR` (`0x81`) control request for `FU_VOLUME_CONTROL`.
pub fn build_uac1_get_volume_cur_ctrl(
    control_iface: u8,
    unit_id: u8,
    channel: u8,
) -> UacControlPacket {
    build_uac1_get_volume_req(control_iface, unit_id, channel, UAC1_GET_CUR)
}

/// Decode a UAC2 `GET_RANGE` Layout-2 parameter block for `FU_VOLUME_CONTROL`:
/// `[wNumSubRanges: u16 LE]` followed by `N` tuples `(wMIN: i16 LE, wMAX: i16 LE, wRES: u16 LE)`.
pub fn parse_uac2_volume_range(buf: &[u8]) -> Option<UacHardwareVolumeRange> {
    if buf.len() < 8 {
        return None;
    }
    let num_subranges = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    if num_subranges == 0 {
        return None;
    }
    let count = ((buf.len() - 2) / 6).min(num_subranges);
    if count == 0 {
        return None;
    }
    let mut best_min: Option<i16> = None;
    let mut best_max: Option<i16> = None;
    let mut best_res: Option<u16> = None;

    for i in 0..count {
        let base = 2 + i * 6;
        let raw_min = i16::from_le_bytes([buf[base], buf[base + 1]]);
        let raw_max = i16::from_le_bytes([buf[base + 2], buf[base + 3]]);
        let raw_res = u16::from_le_bytes([buf[base + 4], buf[base + 5]]);
        if raw_max == UAC_VOL_NEG_INF_RAW {
            continue;
        }
        let finite_min = if raw_min == UAC_VOL_NEG_INF_RAW {
            UAC_VOL_MIN_FINITE_RAW
        } else {
            raw_min.max(UAC_VOL_MIN_FINITE_RAW)
        };
        if raw_max < finite_min {
            continue;
        }
        best_min = Some(best_min.map_or(finite_min, |m| m.min(finite_min)));
        best_max = Some(best_max.map_or(raw_max, |m| m.max(raw_max)));
        if raw_res > 0 {
            best_res = Some(best_res.map_or(raw_res, |r| r.min(raw_res)));
        }
    }

    let min_raw = best_min?;
    let max_raw = best_max?;
    if max_raw < min_raw {
        return None;
    }
    Some(UacHardwareVolumeRange {
        min_raw,
        max_raw,
        res_raw: best_res.unwrap_or(256).max(1),
    })
}

/// Decode UAC1 `GET_MIN` / `GET_MAX` / `GET_RES` 2-byte signed/unsigned LE responses into a range.
pub fn parse_uac1_volume_range(
    min_buf: &[u8],
    max_buf: &[u8],
    res_buf: &[u8],
) -> Option<UacHardwareVolumeRange> {
    if min_buf.len() < 2 || max_buf.len() < 2 {
        return None;
    }
    let raw_min = i16::from_le_bytes([min_buf[0], min_buf[1]]);
    let raw_max = i16::from_le_bytes([max_buf[0], max_buf[1]]);
    if raw_max == UAC_VOL_NEG_INF_RAW {
        return None;
    }
    let min_raw = if raw_min == UAC_VOL_NEG_INF_RAW {
        UAC_VOL_MIN_FINITE_RAW
    } else {
        raw_min.max(UAC_VOL_MIN_FINITE_RAW)
    };
    if raw_max < min_raw {
        return None;
    }
    let res_raw = if res_buf.len() >= 2 {
        u16::from_le_bytes([res_buf[0], res_buf[1]])
    } else {
        256
    };
    Some(UacHardwareVolumeRange {
        min_raw,
        max_raw: raw_max,
        res_raw: if res_raw == 0 { 256 } else { res_raw },
    })
}

/// Collect every `FEATURE_UNIT` sitting on an audio playback chain (walking upstream from
/// non-USB-Streaming OutputTerminals such as Headphones/Speaker/Line-Out) while explicitly
/// rejecting capture/microphone FUs wired from non-USB inputs or feeding USB capture outputs.
pub(crate) fn playback_path_feature_units(topology: &UacDeviceTopology) -> Vec<&UacFeatureUnit> {
    let usb_in_ids: Vec<u8> = topology
        .input_terminals
        .iter()
        .filter(|it| it.terminal_type == UAC_TERMINAL_USB_STREAMING)
        .map(|it| it.terminal_id)
        .collect();
    let capture_in_ids: Vec<u8> = topology
        .input_terminals
        .iter()
        .filter(|it| it.terminal_type != UAC_TERMINAL_USB_STREAMING)
        .map(|it| it.terminal_id)
        .collect();
    let playback_out_sources: Vec<u8> = topology
        .output_terminals
        .iter()
        .filter(|ot| ot.terminal_type != UAC_TERMINAL_USB_STREAMING)
        .map(|ot| ot.source_id)
        .collect();
    let capture_out_sources: Vec<u8> = topology
        .output_terminals
        .iter()
        .filter(|ot| ot.terminal_type == UAC_TERMINAL_USB_STREAMING)
        .map(|ot| ot.source_id)
        .collect();

    // Walk upstream from non-USB-Streaming OutputTerminals (Headphones / Speaker / Line-Out)
    // to collect every FeatureUnit sitting on an audio playback chain (including multi-hop chains).
    let mut playback_chain_fu_ids: Vec<u8> = Vec::new();
    for &start_id in &playback_out_sources {
        let mut cursor = start_id;
        let mut hops = 0usize;
        while cursor > 0 && hops < 8 {
            hops += 1;
            if let Some(fu) = topology.feature_units.iter().find(|u| u.unit_id == cursor) {
                if !playback_chain_fu_ids.contains(&fu.unit_id) {
                    playback_chain_fu_ids.push(fu.unit_id);
                }
                cursor = fu.source_id;
            } else {
                break;
            }
        }
    }

    let is_fu_on_playback_path = |fu: &UacFeatureUnit| -> bool {
        // Explicit reject: wired from a non-USB input (microphone/line-in) or feeding USB capture out
        if capture_in_ids.contains(&fu.source_id) {
            return false;
        }
        if capture_out_sources.contains(&fu.unit_id) && !playback_chain_fu_ids.contains(&fu.unit_id)
        {
            return false;
        }
        if !playback_chain_fu_ids.is_empty() || !usb_in_ids.is_empty() {
            return playback_chain_fu_ids.contains(&fu.unit_id)
                || usb_in_ids.contains(&fu.source_id);
        }
        // Minimal descriptor with zero terminal declarations: allow declared FeatureUnit.
        topology.input_terminals.is_empty() && topology.output_terminals.is_empty()
    };

    topology
        .feature_units
        .iter()
        .filter(|fu| is_fu_on_playback_path(fu))
        .collect()
}

/// Resolve the active playback-path `FEATURE_UNIT` supporting hardware volume control.
pub fn resolve_playback_volume_feature_unit(
    topology: &UacDeviceTopology,
) -> Option<&UacFeatureUnit> {
    if !topology.has_control_interface || topology.feature_units.is_empty() {
        return None;
    }

    let candidates: Vec<&UacFeatureUnit> = playback_path_feature_units(topology)
        .into_iter()
        .filter(|fu| fu.supports_volume())
        .collect();

    candidates
        .iter()
        .copied()
        .find(|fu| fu.has_master_volume)
        .or_else(|| candidates.first().copied())
}

/// Resolve the exact mute control channels (`[0]` for master-mute DACs or `[1, 2, ...]` for
/// per-channel mute DACs) for the active playback `FEATURE_UNIT`, falling back to `fallback_channels`.
pub(crate) fn resolve_playback_mute_channels(
    topology: &UacDeviceTopology,
    fallback_channels: &[u8],
) -> Vec<u8> {
    resolve_playback_volume_feature_unit(topology)
        .map(UacFeatureUnit::mute_channels)
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| fallback_channels.to_vec())
}

/// Synthesize unmute (`FU_MUTE_CONTROL = 0`) packets for playback-path `FEATURE_UNIT`s so
/// USB-C dongles that power-on muted (e.g. CX31993 / ALC5686 / Savitech) unmute cleanly in hardware.
/// Traverses multi-hop playback chains while strictly excluding capture/microphone FeatureUnits.
pub fn build_playback_feature_unit_unmute_packets(
    topology: &UacDeviceTopology,
) -> Vec<UacControlPacket> {
    if !topology.has_control_interface || topology.feature_units.is_empty() {
        return Vec::new();
    }

    let mut pkts = Vec::new();
    for fu in playback_path_feature_units(topology) {
        if fu.has_master_mute {
            pkts.push(build_uac_feature_unit_mute_ctrl(
                topology.control_interface,
                fu.unit_id,
                0,
                false,
            ));
        }
        for ch_bit in 0..8u8 {
            if (fu.channel_mute_mask & (1u32 << ch_bit)) != 0 {
                pkts.push(build_uac_feature_unit_mute_ctrl(
                    topology.control_interface,
                    fu.unit_id,
                    ch_bit + 1,
                    false,
                ));
            }
        }
    }
    pkts
}

// ============================================================================
// Lossless Bit-Exact Subslot Repacker (REDLINE #0: Zero EQ, Zero DSP, 0.0 dB)
// ============================================================================

/// Map a logical source PCM / DoP bit depth (`16`, `24`, `32`) to its packed byte width (`2`, `3`, `4`).
#[inline]
pub const fn bit_depth_to_subslot_bytes(bit_depth: u16) -> u8 {
    match bit_depth {
        0..=16 => 2,
        17..=24 => 3,
        _ => 4,
    }
}

#[inline]
fn repack_single_sample(src: &[u8], dst: &mut [u8], src_w: usize, dst_w: usize) {
    match (src_w, dst_w) {
        (2, 4) => {
            dst[0] = 0x00;
            dst[1] = 0x00;
            dst[2] = src[0];
            dst[3] = src[1];
        }
        (3, 4) => {
            dst[0] = 0x00;
            dst[1] = src[0];
            dst[2] = src[1];
            dst[3] = src[2];
        }
        (2, 3) => {
            dst[0] = 0x00;
            dst[1] = src[0];
            dst[2] = src[1];
        }
        (4, 3) => {
            dst[0] = src[1];
            dst[1] = src[2];
            dst[2] = src[3];
        }
        (3, 2) => {
            dst[0] = src[1];
            dst[1] = src[2];
        }
        (4, 2) => {
            dst[0] = src[2];
            dst[1] = src[3];
        }
        _ if dst_w == src_w => {
            dst[..dst_w].copy_from_slice(&src[..src_w]);
        }
        _ if dst_w > src_w => {
            let pad = dst_w - src_w;
            dst[..pad].fill(0);
            dst[pad..dst_w].copy_from_slice(&src[..src_w]);
        }
        _ => {
            let skip = src_w - dst_w;
            dst[..dst_w].copy_from_slice(&src[skip..src_w]);
        }
    }
}

/// Losslessly repack little-endian PCM / DoP v1.1 samples from `src_subslot_bytes` (`2`, `3`, `4`)
/// into `dst_subslot_bytes` (`2`, `3`, `4`) with strict MSB alignment and ZERO gain/DSP scaling:
/// - `2 -> 4` (`16-bit -> 32-bit`): `[b0, b1] -> [0x00, 0x00, b0, b1]` (`<< 16`)
/// - `3 -> 4` (`24-bit / DoP -> 32-bit`): `[b0, b1, b2] -> [0x00, b0, b1, b2]` (`<< 8`, preserves DoP `0x05`/`0xFA` in MSB `byte[3]`)
/// - `2 -> 3` (`16-bit -> 24-bit`): `[b0, b1] -> [0x00, b0, b1]` (`<< 8`)
/// - `4 -> 3` / `3 -> 2` / `4 -> 2`: takes top MSB bytes `[b1, b2, b3]` / `[b1, b2]` / `[b2, b3]`.
pub fn repack_pcm_subslots(
    src: &[u8],
    dst: &mut [u8],
    src_subslot_bytes: u8,
    dst_subslot_bytes: u8,
) -> usize {
    let src_w = src_subslot_bytes as usize;
    let dst_w = dst_subslot_bytes as usize;
    if src_w == 0 || dst_w == 0 {
        return 0;
    }
    let samples = (src.len() / src_w).min(dst.len() / dst_w);
    match (src_subslot_bytes, dst_subslot_bytes) {
        (s, d) if s == d => {
            let total = samples * src_w;
            dst[..total].copy_from_slice(&src[..total]);
            return total;
        }
        (2, 4) => {
            for i in 0..samples {
                let s = i * 2;
                let d = i * 4;
                dst[d] = 0x00;
                dst[d + 1] = 0x00;
                dst[d + 2] = src[s];
                dst[d + 3] = src[s + 1];
            }
        }
        (3, 4) => {
            for i in 0..samples {
                let s = i * 3;
                let d = i * 4;
                dst[d] = 0x00;
                dst[d + 1] = src[s];
                dst[d + 2] = src[s + 1];
                dst[d + 3] = src[s + 2];
            }
        }
        (2, 3) => {
            for i in 0..samples {
                let s = i * 2;
                let d = i * 3;
                dst[d] = 0x00;
                dst[d + 1] = src[s];
                dst[d + 2] = src[s + 1];
            }
        }
        (4, 3) => {
            for i in 0..samples {
                let s = i * 4;
                let d = i * 3;
                dst[d] = src[s + 1];
                dst[d + 1] = src[s + 2];
                dst[d + 2] = src[s + 3];
            }
        }
        (3, 2) => {
            for i in 0..samples {
                let s = i * 3;
                let d = i * 2;
                dst[d] = src[s + 1];
                dst[d + 1] = src[s + 2];
            }
        }
        (4, 2) => {
            for i in 0..samples {
                let s = i * 4;
                let d = i * 2;
                dst[d] = src[s + 2];
                dst[d + 1] = src[s + 3];
            }
        }
        _ => {
            for i in 0..samples {
                let s = i * src_w;
                let d = i * dst_w;
                repack_single_sample(&src[s..s + src_w], &mut dst[d..d + dst_w], src_w, dst_w);
            }
        }
    }
    samples * dst_w
}

/// Repack `frames` multi-channel frames from `(src_channels, src_subslot_bytes)` into
/// `(wire_channels, wire_subslot_bytes)` with zero heap allocation.
pub fn repack_frames_to_wire(
    src: &[u8],
    dst: &mut [u8],
    frames: usize,
    src_channels: u16,
    src_subslot_bytes: u8,
    wire_channels: u16,
    wire_subslot_bytes: u8,
) -> usize {
    let src_ch = src_channels as usize;
    let wire_ch = wire_channels as usize;
    let src_w = src_subslot_bytes as usize;
    let wire_w = wire_subslot_bytes as usize;
    if frames == 0 || src_ch == 0 || wire_ch == 0 || src_w == 0 || wire_w == 0 {
        return 0;
    }
    let src_frame_bytes = src_ch * src_w;
    let wire_frame_bytes = wire_ch * wire_w;
    let safe_frames = frames
        .min(src.len() / src_frame_bytes)
        .min(dst.len() / wire_frame_bytes);

    if src_ch == wire_ch {
        return repack_pcm_subslots(
            &src[..safe_frames * src_frame_bytes],
            &mut dst[..safe_frames * wire_frame_bytes],
            src_subslot_bytes,
            wire_subslot_bytes,
        );
    }

    for f in 0..safe_frames {
        let s_base = f * src_frame_bytes;
        let d_base = f * wire_frame_bytes;
        let copy_ch = src_ch.min(wire_ch);
        for ch in 0..copy_ch {
            let s_off = s_base + ch * src_w;
            let d_off = d_base + ch * wire_w;
            repack_single_sample(
                &src[s_off..s_off + src_w],
                &mut dst[d_off..d_off + wire_w],
                src_w,
                wire_w,
            );
        }
        if src_ch == 1 && wire_ch >= 2 {
            // Bit-exact mono -> stereo L/R duplication (0.0 dB, zero attenuation)
            for ch in 1..2 {
                let d_off = d_base + ch * wire_w;
                dst.copy_within(d_base..d_base + wire_w, d_off);
            }
            if wire_ch > 2 {
                dst[d_base + 2 * wire_w..d_base + wire_frame_bytes].fill(0);
            }
        } else if wire_ch > copy_ch {
            dst[d_base + copy_ch * wire_w..d_base + wire_frame_bytes].fill(0);
        }
    }
    safe_frames * wire_frame_bytes
}

/// Sync DoP alternating marker parity from the last complete frame inside `buf[..filled]`.
/// If the last frame carried `0x05`, sets `*dop_next_odd = true` (next frame must carry `0xFA`);
/// if `0xFA`, sets `*dop_next_odd = false` (next frame must carry `0x05`).
#[inline]
pub fn sync_dop_parity_from_buffer(
    buf: &[u8],
    filled: usize,
    channels: u16,
    subslot_bytes: u8,
    dop_next_odd: &mut bool,
) {
    let ch = channels as usize;
    let w = subslot_bytes as usize;
    let frame_bytes = ch.saturating_mul(w);
    if frame_bytes == 0 || w == 0 || filled < frame_bytes || filled > buf.len() {
        return;
    }
    let last_frame_idx = (filled / frame_bytes) - 1;
    let marker_pos = last_frame_idx * frame_bytes + (w - 1);
    match buf[marker_pos] {
        DOP_MARKER_EVEN => *dop_next_odd = true,
        DOP_MARKER_ODD => *dop_next_odd = false,
        _ => {}
    }
}

/// Fill underrun tail `buf[filled..]` with format-aware silence:
/// - [`UsbStreamMode::Pcm`]: `0x00`.
/// - [`UsbStreamMode::NativeDsd`]: `0x69` (`DSD_SILENCE_BYTE`, NEVER `0x00`).
/// - [`UsbStreamMode::Dop`]: parity-continuous DoP v1.1 silence (`[0x69, 0x69, marker]` for 3B or
///   `[0x00, 0x69, 0x69, marker]` for 4B, alternating `0x05` / `0xFA` per frame synced to the last
///   complete frame inside `buf[..filled]`).
pub fn fill_underrun_silence(
    buf: &mut [u8],
    filled: usize,
    channels: u16,
    subslot_bytes: u8,
    mode: UsbStreamMode,
    dop_next_odd: &mut bool,
) {
    let start = filled.min(buf.len());
    if start >= buf.len() {
        if mode == UsbStreamMode::Dop {
            sync_dop_parity_from_buffer(buf, start, channels, subslot_bytes, dop_next_odd);
        }
        return;
    }

    match mode {
        UsbStreamMode::Pcm => {
            buf[start..].fill(0x00);
        }
        UsbStreamMode::NativeDsd => {
            buf[start..].fill(DSD_SILENCE_BYTE);
        }
        UsbStreamMode::Dop => {
            sync_dop_parity_from_buffer(buf, start, channels, subslot_bytes, dop_next_odd);
            let ch = (channels as usize).max(1);
            let w = (subslot_bytes as usize).max(1);
            let frame_bytes = ch * w;
            let mut pos = start;
            while pos < buf.len() {
                let in_frame = pos % frame_bytes;
                let in_sample = in_frame % w;
                let marker = if *dop_next_odd {
                    DOP_MARKER_ODD
                } else {
                    DOP_MARKER_EVEN
                };
                buf[pos] = if in_sample == w - 1 {
                    marker
                } else if w == 4 && in_sample == 0 {
                    // 32-bit MSB-aligned DoP container keeps LSB pad byte at 0x00.
                    0x00
                } else {
                    DSD_SILENCE_BYTE
                };
                if in_frame + 1 == frame_bytes {
                    *dop_next_odd = !*dop_next_odd;
                }
                pos += 1;
            }
        }
    }
}

/// Pre-allocated scratch-buffer repacker guaranteeing ZERO heap allocations inside `-19` ISO loops
/// and format-aware underrun silence (`0x69` Native DSD, parity-continuous DoP `0x05`/`0xFA` +
/// `0x69`, `0x00` PCM).
#[derive(Debug, Clone)]
pub struct SubslotScratchRepacker {
    src_channels: u16,
    src_subslot_bytes: u8,
    wire_channels: u16,
    wire_subslot_bytes: u8,
    mode: UsbStreamMode,
    dop_next_odd: bool,
    scratch: Vec<u8>,
}

impl SubslotScratchRepacker {
    pub fn new(
        max_frames_per_urb: usize,
        src_channels: u16,
        src_subslot_bytes: u8,
        wire_channels: u16,
        wire_subslot_bytes: u8,
    ) -> Self {
        Self::new_with_mode(
            max_frames_per_urb,
            src_channels,
            src_subslot_bytes,
            wire_channels,
            wire_subslot_bytes,
            UsbStreamMode::Pcm,
        )
    }

    pub fn new_with_mode(
        max_frames_per_urb: usize,
        src_channels: u16,
        src_subslot_bytes: u8,
        wire_channels: u16,
        wire_subslot_bytes: u8,
        mode: UsbStreamMode,
    ) -> Self {
        let src_ch = src_channels.max(1);
        let src_w = src_subslot_bytes.max(1);
        let wire_ch = wire_channels.max(1);
        let wire_w = wire_subslot_bytes.max(1);
        let passthrough = src_ch == wire_ch && src_w == wire_w;
        let scratch_len = if passthrough {
            0
        } else {
            max_frames_per_urb
                .saturating_mul(src_ch as usize)
                .saturating_mul(src_w as usize)
        };
        Self {
            src_channels: src_ch,
            src_subslot_bytes: src_w,
            wire_channels: wire_ch,
            wire_subslot_bytes: wire_w,
            mode,
            dop_next_odd: false,
            scratch: vec![mode.initial_fill_byte(); scratch_len],
        }
    }

    #[inline]
    pub fn mode(&self) -> UsbStreamMode {
        self.mode
    }

    #[inline]
    pub fn set_mode(&mut self, mode: UsbStreamMode) {
        if self.mode != mode {
            self.mode = mode;
            self.dop_next_odd = false;
        }
    }

    #[inline]
    pub fn next_dop_marker(&self) -> u8 {
        if self.dop_next_odd {
            DOP_MARKER_ODD
        } else {
            DOP_MARKER_EVEN
        }
    }

    #[inline]
    pub fn is_passthrough(&self) -> bool {
        self.src_channels == self.wire_channels && self.src_subslot_bytes == self.wire_subslot_bytes
    }

    #[inline]
    pub fn scratch_capacity(&self) -> usize {
        self.scratch.capacity()
    }

    /// Pull `frames` of source audio from `pull_cb` and populate `wire_out` with MSB-aligned wire
    /// frames. On underrun, fills strictly format-aware silence (`0x69` for Native DSD,
    /// parity-continuous `0x05`/`0xFA` + `0x69` for DoP, `0x00` for PCM).
    /// Returns `(wire_bytes_written, had_underrun)`.
    pub fn pull_and_fill_wire<F>(
        &mut self,
        wire_out: &mut [u8],
        frames: usize,
        pull_cb: &mut F,
    ) -> (usize, bool)
    where
        F: FnMut(&mut [u8]) -> usize,
    {
        let wire_frame_bytes = (self.wire_channels as usize) * (self.wire_subslot_bytes as usize);
        if wire_frame_bytes == 0 || frames == 0 || wire_out.is_empty() {
            return (0, false);
        }
        let actual_frames = frames.min(wire_out.len() / wire_frame_bytes);
        let total_wire_bytes = actual_frames * wire_frame_bytes;
        if total_wire_bytes == 0 {
            return (0, false);
        }

        // Strict 4-byte subslot guard for Native DSD UAC32: never run PCM MSB byte-truncation on
        // raw 1-bit DSD words if a non-4-byte subslot is ever supplied; emit safe 0x69 silence.
        if self.mode.is_native_dsd()
            && (self.src_subslot_bytes != 4 || self.wire_subslot_bytes != 4)
        {
            wire_out[..total_wire_bytes].fill(DSD_SILENCE_BYTE);
            return (total_wire_bytes, true);
        }

        if self.is_passthrough() {
            let got = pull_cb(&mut wire_out[..total_wire_bytes]).min(total_wire_bytes);
            let underrun = got < total_wire_bytes;
            if underrun || self.mode == UsbStreamMode::Dop {
                fill_underrun_silence(
                    &mut wire_out[..total_wire_bytes],
                    got,
                    self.wire_channels,
                    self.wire_subslot_bytes,
                    self.mode,
                    &mut self.dop_next_odd,
                );
            }
            return (total_wire_bytes, underrun);
        }

        let src_frame_bytes = (self.src_channels as usize) * (self.src_subslot_bytes as usize);
        let src_bytes_needed = actual_frames * src_frame_bytes;
        debug_assert!(
            self.scratch.len() >= src_bytes_needed,
            "SubslotScratchRepacker pre-allocated scratch must cover URB frame budget"
        );
        if self.scratch.len() < src_bytes_needed {
            self.scratch
                .resize(src_bytes_needed, self.mode.initial_fill_byte());
        }

        let got = pull_cb(&mut self.scratch[..src_bytes_needed]).min(src_bytes_needed);
        let underrun = got < src_bytes_needed;
        if underrun || self.mode == UsbStreamMode::Dop {
            fill_underrun_silence(
                &mut self.scratch[..src_bytes_needed],
                got,
                self.src_channels,
                self.src_subslot_bytes,
                self.mode,
                &mut self.dop_next_odd,
            );
        }
        repack_frames_to_wire(
            &self.scratch[..src_bytes_needed],
            &mut wire_out[..total_wire_bytes],
            actual_frames,
            self.src_channels,
            self.src_subslot_bytes,
            self.wire_channels,
            self.wire_subslot_bytes,
        );
        (total_wire_bytes, underrun)
    }

    /// Populate `wire_out` with `frames` of zero-DC format-aware anti-pop silence (`0x69` for
    /// Native DSD, parity-continuous alternating `0x05/0xFA` + `0x6969` for DoP, `0x00` for PCM)
    /// before resetting `altsetting = 0`, pausing/stopping, or reprogramming the DAC clock.
    ///
    /// When `align_even_dop_end == true` in DoP mode and closing on an odd marker (`0xFA` still
    /// pending), appends 1 extra frame if buffer capacity permits so DoP terminates cleanly on
    /// a completed `0x05, 0xFA` pair.
    pub fn fill_anti_pop_silence_wire(
        &mut self,
        wire_out: &mut [u8],
        frames: usize,
        align_even_dop_end: bool,
    ) -> (usize, usize) {
        let wire_frame_bytes = (self.wire_channels as usize) * (self.wire_subslot_bytes as usize);
        if wire_frame_bytes == 0 || frames == 0 || wire_out.is_empty() {
            return (0, 0);
        }
        let max_frames = wire_out.len() / wire_frame_bytes;
        if max_frames == 0 {
            return (0, 0);
        }
        let mut actual_frames = frames.min(max_frames);
        if align_even_dop_end && self.mode == UsbStreamMode::Dop {
            // If `dop_next_odd` is currently false (`0x05`), an odd `actual_frames` leaves
            // `dop_next_odd == true` (unpaired `0x05` without `0xFA`); if `dop_next_odd` is true
            // (`0xFA`), an even `actual_frames` leaves `dop_next_odd == true`. Adjust by +1/-1
            // so `dop_next_odd` lands on `false` (completed `0x05, 0xFA` pair).
            let ends_odd = if self.dop_next_odd {
                actual_frames % 2 == 0
            } else {
                actual_frames % 2 == 1
            };
            if ends_odd {
                if actual_frames < max_frames {
                    actual_frames += 1;
                } else if actual_frames > 1 {
                    actual_frames -= 1;
                }
            }
        }
        let total_wire_bytes = actual_frames * wire_frame_bytes;
        fill_underrun_silence(
            &mut wire_out[..total_wire_bytes],
            0,
            self.wire_channels,
            self.wire_subslot_bytes,
            self.mode,
            &mut self.dop_next_odd,
        );
        (total_wire_bytes, actual_frames)
    }
}

/// Compute the number of zero-DC anti-pop silence URBs required to cover [`ANTI_POP_DRAIN_MS`]
/// (minimum `ISO_URB_COUNT` so every previously queued music URB is drained and succeeded by silence).
pub const fn anti_pop_drain_urb_count(packets_per_sec: u32, packets_per_urb: usize) -> usize {
    let ppu = if packets_per_urb == 0 {
        ISO_PACKETS_PER_URB
    } else {
        packets_per_urb
    };
    let packets_needed =
        (((packets_per_sec as usize) * (ANTI_POP_DRAIN_MS as usize)) + 999) / 1000;
    let urbs = (packets_needed + ppu - 1) / ppu;
    if urbs < ISO_URB_COUNT {
        ISO_URB_COUNT
    } else if urbs > 32 {
        32
    } else {
        urbs
    }
}

/// Returns `true` when `raw_errno` (positive POSIX/Linux `errno` or `|urb.status|`) indicates
/// physical USB-C OTG cable removal, port shutdown, or dead `usbfs` handle requiring immediate
/// 0%-CPU reaper exit (`ENODEV`, `ESHUTDOWN`, `EPROTO`, `EBADF`, `ENXIO`, `ECONNRESET`, `EXDEV`).
#[inline]
pub fn is_fatal_usb_disconnect_errno(raw_errno: i32) -> bool {
    let code = (raw_errno as i64).unsigned_abs() as i32;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if matches!(
            code,
            libc::ENODEV
                | libc::ESHUTDOWN
                | libc::EPROTO
                | libc::EBADF
                | libc::ENXIO
                | libc::ECONNRESET
                | libc::EXDEV
        ) {
            return true;
        }
    }
    matches!(
        code,
        LINUX_USBFS_ENODEV
            | LINUX_USBFS_ESHUTDOWN
            | LINUX_USBFS_EPROTO
            | LINUX_USBFS_EBADF
            | LINUX_USBFS_ENXIO
            | LINUX_USBFS_ECONNRESET
            | LINUX_USBFS_EXDEV
    )
}

// ============================================================================
// Exact Fractional Isochronous Packet Pacer & UAC1/UAC2 Async Feedback (`0x81`)
// ============================================================================

/// Maximum relative clock drift (`±2%`) accepted from an asynchronous USB DAC feedback endpoint.
pub const UAC_FEEDBACK_CLAMP_PCT: u64 = 2;

/// Decode a raw USB Audio Class feedback packet into instantaneous `samples_per_packet`
/// without clamping:
/// - 3-byte `10.14` fixed-point (UAC1 / Full-Speed `1 ms` frames): `raw24 / 2^14`
/// - 4-byte `16.16` fixed-point (UAC2 / High-Speed `125 µs` microframes): `raw32 / 2^16`
pub fn decode_uac_feedback_fixed_point(raw_packet: &[u8]) -> Option<f64> {
    if raw_packet.len() >= 4 {
        let raw32 =
            u32::from_le_bytes([raw_packet[0], raw_packet[1], raw_packet[2], raw_packet[3]]);
        if raw32 == 0 {
            return None;
        }
        Some((raw32 as f64) / 65_536.0)
    } else if raw_packet.len() == 3 {
        let raw24 = (raw_packet[0] as u32)
            | ((raw_packet[1] as u32) << 8)
            | ((raw_packet[2] as u32) << 16);
        if raw24 == 0 {
            return None;
        }
        Some((raw24 as f64) / 16_384.0)
    } else {
        None
    }
}

/// Clamp a Q16.16 `samples_per_packet` value safely within `±2%` of nominal `sample_rate / packets_per_sec`.
pub fn clamp_uac_feedback_q16_16(
    raw_q16_16: u64,
    nominal_sample_rate: u32,
    packets_per_sec: u32,
) -> Option<u32> {
    if raw_q16_16 == 0 || nominal_sample_rate == 0 || packets_per_sec == 0 {
        return None;
    }
    let denom = (packets_per_sec as u64) * 100;
    let lo_pct = 100u64.saturating_sub(UAC_FEEDBACK_CLAMP_PCT);
    let hi_pct = 100u64.saturating_add(UAC_FEEDBACK_CLAMP_PCT);
    let min_q16 = (((nominal_sample_rate as u64) * lo_pct * 65_536 + (denom / 2)) / denom).max(1);
    let max_q16 = (((nominal_sample_rate as u64) * hi_pct * 65_536 + (denom / 2)) / denom)
        .min(u32::MAX as u64);
    Some(raw_q16_16.clamp(min_q16, max_q16) as u32)
}

/// Parse a 3-byte `10.14` or 4-byte `16.16` UAC async feedback packet into a `±2%`-clamped Q16.16
/// `samples_per_packet` value.
pub fn parse_and_clamp_uac_feedback_q16_16(
    raw_packet: &[u8],
    nominal_sample_rate: u32,
    packets_per_sec: u32,
) -> Option<u32> {
    let raw_q16: u64 = if raw_packet.len() >= 4 {
        u32::from_le_bytes([raw_packet[0], raw_packet[1], raw_packet[2], raw_packet[3]]) as u64
    } else if raw_packet.len() == 3 {
        let raw24 = (raw_packet[0] as u32)
            | ((raw_packet[1] as u32) << 8)
            | ((raw_packet[2] as u32) << 16);
        (raw24 as u64) << 2
    } else {
        return None;
    };
    clamp_uac_feedback_q16_16(raw_q16, nominal_sample_rate, packets_per_sec)
}

/// Parse a 3-byte `10.14` or 4-byte `16.16` UAC async feedback packet into `±2%`-clamped
/// instantaneous `samples_per_packet` (`samples_per_microframe` on High-Speed USB).
pub fn parse_and_clamp_uac_feedback_rate(
    raw_packet: &[u8],
    nominal_sample_rate: u32,
    packets_per_sec: u32,
) -> Option<f64> {
    parse_and_clamp_uac_feedback_q16_16(raw_packet, nominal_sample_rate, packets_per_sec)
        .map(|q16| (q16 as f64) / 65_536.0)
}

/// Deterministic Bresenham-style fractional frame pacer for USB ISO microframes/frames.
///
/// Example: `44_100 Hz` over High-Speed USB (`8_000` microframes/sec):
/// `44_100 / 8_000 = 5` frames base + `4100 / 8000` fractional => exact 5 or 6 frames per
/// microframe totaling **exactly** 44,100 frames every second with zero rounding drift.
/// When asynchronous UAC1/UAC2 `Ff` feedback (`0x81`) is active, paces directly from the
/// `±2%`-clamped Q16.16 DAC master clock rate with sub-sample fractional accumulation.
#[derive(Debug, Clone)]
pub struct IsoPacer {
    pub sample_rate: u32,
    pub packets_per_sec: u32,
    pub frame_bytes: usize,
    pub max_packet_bytes: usize,
    base_frames: u32,
    rem_step: u32,
    acc: u32,
    feedback_q16_16: Option<u32>,
    fb_acc_q16: u32,
}

impl IsoPacer {
    pub fn new(
        sample_rate: u32,
        channels: u16,
        subslot_bytes: u8,
        is_high_speed: bool,
        b_interval: u8,
        max_packet_bytes: usize,
    ) -> AppResult<Self> {
        if sample_rate == 0 || channels == 0 || subslot_bytes == 0 {
            return Err(AppError::InvalidInput(
                "USB ISO 节拍器参数无效（采样率/声道/字节宽不能为 0）".to_string(),
            ));
        }
        let exp = b_interval.saturating_sub(1).min(4) as u32;
        let packets_per_sec = if is_high_speed {
            (8_000u32 >> exp).max(1)
        } else {
            (1_000u32 >> exp).max(1)
        };
        let frame_bytes = (channels as usize).saturating_mul(subslot_bytes as usize);
        let base_frames = sample_rate / packets_per_sec;
        let rem_step = sample_rate % packets_per_sec;
        let max_needed_bytes = ((base_frames + u32::from(rem_step > 0)) as usize)
            .saturating_mul(frame_bytes);
        if max_packet_bytes > 0 && max_needed_bytes > max_packet_bytes {
            return Err(AppError::AudioEngineUnavailable(format!(
                "USB 端点最大包长不足: 需要 {max_needed_bytes} 字节/微帧，硬件仅支持 {max_packet_bytes} 字节"
            )));
        }

        Ok(Self {
            sample_rate,
            packets_per_sec,
            frame_bytes,
            max_packet_bytes,
            base_frames,
            rem_step,
            acc: 0,
            feedback_q16_16: None,
            fb_acc_q16: 0,
        })
    }

    /// Apply a raw 3-byte `10.14` or 4-byte `16.16` UAC async feedback packet (`0x81`), clamping
    /// safely within `±2%` of nominal `sample_rate` (and hardware `max_packet_bytes`).
    pub fn apply_feedback_packet(&mut self, raw_packet: &[u8]) -> Option<f64> {
        let clamped_q16 = parse_and_clamp_uac_feedback_q16_16(
            raw_packet,
            self.sample_rate,
            self.packets_per_sec,
        )?;
        self.apply_clamped_q16_internal(clamped_q16)
    }

    /// Validate and apply a live `usbfs` feedback URB payload with malformed-packet outlier
    /// rejection and Linux `snd-usb-audio` shift-quirk normalization:
    /// - Rejects `0` and all-ones (`0xFF_FFFF` / `0xFFFF_FFFF`) bus glitches (`None`).
    /// - Normalizes 4-byte zero-padded `10.14` feedback (`raw << 2`) and High-Speed `samples/ms`
    ///   feedback (`raw >> 3`) when within `±10%` of nominal `sample_rate / packets_per_sec`.
    /// - Rejects corrupt feedback outliers beyond `±10%` of nominal (`None`) so garbage feedback
    ///   packets never pin URB pacing at `±2%` FIFO overrun/underrun.
    pub fn apply_usb_feedback_urb_payload(&mut self, raw_packet: &[u8]) -> Option<f64> {
        if self.sample_rate == 0 || self.packets_per_sec == 0 {
            return None;
        }
        let raw_q16: u64 = if raw_packet.len() >= 4 {
            let v = u32::from_le_bytes([raw_packet[0], raw_packet[1], raw_packet[2], raw_packet[3]]);
            if v == 0 || v == u32::MAX {
                return None;
            }
            v as u64
        } else if raw_packet.len() == 3 {
            let v = (raw_packet[0] as u32)
                | ((raw_packet[1] as u32) << 8)
                | ((raw_packet[2] as u32) << 16);
            if v == 0 || v == 0x00FF_FFFF {
                return None;
            }
            (v as u64) << 2
        } else {
            return None;
        };

        let nominal_q16 =
            (((self.sample_rate as u64) << 16) + (self.packets_per_sec as u64 / 2))
                / (self.packets_per_sec as u64);
        if nominal_q16 == 0 {
            return None;
        }
        let lo_10pct = (nominal_q16 * 90) / 100;
        let hi_10pct = (nominal_q16 * 110 + 99) / 100;

        let normalized_q16 = if (lo_10pct..=hi_10pct).contains(&raw_q16) {
            raw_q16
        } else if raw_packet.len() >= 4 && (lo_10pct..=hi_10pct).contains(&(raw_q16 << 2)) {
            // Quirk: 10.14 format zero-extended into a 4-byte feedback packet
            raw_q16 << 2
        } else if self.packets_per_sec >= 8_000
            && (lo_10pct..=hi_10pct).contains(&(raw_q16 >> 3))
        {
            // Quirk: DAC reports frames per 1 ms instead of per 125 us microframe
            raw_q16 >> 3
        } else {
            return None;
        };

        let clamped_q16 = clamp_uac_feedback_q16_16(
            normalized_q16,
            self.sample_rate,
            self.packets_per_sec,
        )?;
        self.apply_clamped_q16_internal(clamped_q16)
    }

    /// Apply an already-decoded Q16.16 feedback rate (`samples_per_packet * 65536`), clamped within `±2%`.
    pub fn apply_feedback_q16_16(&mut self, raw_q16_16: u32) -> Option<f64> {
        let clamped_q16 = clamp_uac_feedback_q16_16(
            raw_q16_16 as u64,
            self.sample_rate,
            self.packets_per_sec,
        )?;
        self.apply_clamped_q16_internal(clamped_q16)
    }

    fn apply_clamped_q16_internal(&mut self, mut clamped_q16: u32) -> Option<f64> {
        if self.max_packet_bytes > 0 && self.frame_bytes > 0 {
            let max_hw_frames = (self.max_packet_bytes / self.frame_bytes) as u64;
            if max_hw_frames > 0 {
                let max_hw_q16 = (max_hw_frames << 16).min(u32::MAX as u64) as u32;
                clamped_q16 = clamped_q16.min(max_hw_q16);
            }
        }
        self.feedback_q16_16 = Some(clamped_q16);
        Some((clamped_q16 as f64) / 65_536.0)
    }

    /// Revert from external async DAC feedback pacing back to nominal host clock pacing.
    pub fn clear_feedback(&mut self) {
        self.feedback_q16_16 = None;
        self.fb_acc_q16 = 0;
    }

    /// Currently active `±2%`-clamped feedback `samples_per_packet`, if locked.
    pub fn active_feedback_samples_per_packet(&self) -> Option<f64> {
        self.feedback_q16_16.map(|q| (q as f64) / 65_536.0)
    }

    /// Instantaneous effective sample rate in Hz driven by this `IsoPacer`.
    pub fn effective_sample_rate_hz(&self) -> f64 {
        self.active_feedback_samples_per_packet()
            .map(|spf| spf * (self.packets_per_sec as f64))
            .unwrap_or(self.sample_rate as f64)
    }

    pub fn next_packet_frames(&mut self) -> usize {
        if let Some(q16) = self.feedback_q16_16 {
            let base = q16 >> 16;
            let rem = q16 & 0xFFFF;
            self.fb_acc_q16 += rem;
            let extra = if self.fb_acc_q16 >= 0x1_0000 {
                self.fb_acc_q16 -= 0x1_0000;
                1
            } else {
                0
            };
            return (base + extra) as usize;
        }

        self.acc += self.rem_step;
        let extra = if self.acc >= self.packets_per_sec {
            self.acc -= self.packets_per_sec;
            1
        } else {
            0
        };
        (self.base_frames + extra) as usize
    }

    pub fn next_packet_bytes(&mut self) -> usize {
        self.next_packet_frames().saturating_mul(self.frame_bytes)
    }

    /// Upper-bound audio frames per URB accounting for `+2%` async feedback clock headroom.
    pub fn max_urb_frames(&self, packets_per_urb: usize) -> usize {
        let nominal_max = (self.base_frames + u32::from(self.rem_step > 0)) as usize;
        let hi_pct = 100u64.saturating_add(UAC_FEEDBACK_CLAMP_PCT);
        let max_rate_hi = ((self.sample_rate as u64) * hi_pct + 99) / 100;
        let fb_max = ((max_rate_hi / (self.packets_per_sec.max(1) as u64)) as usize) + 1;
        let mut max_frames_per_pkt = nominal_max.max(fb_max);
        if self.max_packet_bytes > 0 && self.frame_bytes > 0 {
            let hw_cap = self.max_packet_bytes / self.frame_bytes;
            if hw_cap > 0 {
                max_frames_per_pkt = max_frames_per_pkt.min(hw_cap);
            }
        }
        max_frames_per_pkt.saturating_mul(packets_per_urb.max(1))
    }

    pub fn max_urb_bytes(&self, packets_per_urb: usize) -> usize {
        self.max_urb_frames(packets_per_urb)
            .saturating_mul(self.frame_bytes)
    }
}

/// Elevate the calling USB ISO thread to urgent audio nice priority (`-19`) on Linux / Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn elevate_usb_iso_thread_priority() {
    // SAFETY: `who = 0` targets the calling Linux/Android thread (`PRIO_PROCESS`, TID 0)
    // and requests urgent real-time audio scheduling priority (`-19`).
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -19) };
    if rc != 0 {
        debug!(
            "setpriority(PRIO_PROCESS, 0, -19) returned rc={} (err={})",
            rc,
            std::io::Error::last_os_error()
        );
    }
}

// ============================================================================
// Android Linux `usbfs` Kernel-Bypass Syscalls (`#[cfg(target_os = "android")]`)
// ============================================================================

#[cfg(target_os = "android")]
mod android_usbfs {
    use super::*;
    use std::io;

    unsafe fn ioctl_ptr<T>(fd: i32, request: u32, arg: *mut T) -> io::Result<i32> {
        let rc = libc::ioctl(fd, request as libc::c_int, arg);
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(rc)
        }
    }

    /// Query true kernel-negotiated USB bus speed (`USBDEVFS_GET_SPEED`), returning:
    /// - `Some(true)` for High-Speed (`480 Mbps`), SuperSpeed (`5 Gbps`), or SuperSpeed+ (`10+ Gbps`)
    /// - `Some(false)` for Full-Speed (`12 Mbps`, `1,000` frames/sec) or Low-Speed (`1.5 Mbps`)
    /// - `None` when unknown / unsupported.
    pub fn query_is_high_speed(fd: i32) -> Option<bool> {
        let speed = unsafe { ioctl_ptr::<c_void>(fd, USBDEVFS_GET_SPEED, std::ptr::null_mut()) }.ok()?;
        match speed {
            LINUX_USB_SPEED_HIGH | LINUX_USB_SPEED_SUPER | LINUX_USB_SPEED_SUPER_PLUS => Some(true),
            LINUX_USB_SPEED_LOW | LINUX_USB_SPEED_FULL => Some(false),
            _ => None,
        }
    }

    /// Query active USB `bConfigurationValue` (`GET_CONFIGURATION`, `bRequest = 0x08`) so dual-config
    /// UAC2 + UAC1 fallback DACs parse strictly the active USB configuration tree.
    pub fn query_active_configuration(fd: i32) -> Option<u8> {
        let mut cfg_val = [0u8; 1];
        let mut req = UsbdevfsCtrlTransfer {
            b_request_type: USB_DIR_IN,
            b_request: 0x08, // GET_CONFIGURATION
            w_value: 0,
            w_index: 0,
            w_length: 1,
            timeout: 500,
            data: cfg_val.as_mut_ptr() as *mut c_void,
        };
        let got = unsafe { ioctl_ptr(fd, USBDEVFS_CONTROL, &mut req) }.ok()?;
        if got >= 1 && cfg_val[0] > 0 {
            Some(cfg_val[0])
        } else {
            None
        }
    }

    pub fn read_raw_descriptors(fd: i32) -> AppResult<Vec<u8>> {
        // Composite UAC2 + multi-AltSetting + HID + DFU devices can exceed 8 KiB; read up to 32 KiB.
        let mut buf = vec![0u8; 32_768];
        // Linux `drivers/usb/core/devio.c` returns Device + all Config descriptors via pread(offset=0).
        let n = unsafe { libc::pread(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n >= 18 {
            buf.truncate(n as usize);
            return Ok(buf);
        }

        // Fallback: standard GET_DESCRIPTOR (Device + Configuration 0) via USBDEVFS_CONTROL.
        let mut combined = Vec::with_capacity(1024);
        let mut dev_desc = [0u8; 18];
        let mut dev_req = UsbdevfsCtrlTransfer {
            b_request_type: USB_DIR_IN,
            b_request: 0x06, // GET_DESCRIPTOR
            w_value: (USB_DT_DEVICE as u16) << 8,
            w_index: 0,
            w_length: 18,
            timeout: 1000,
            data: dev_desc.as_mut_ptr() as *mut c_void,
        };
        if let Ok(got) = unsafe { ioctl_ptr(fd, USBDEVFS_CONTROL, &mut dev_req) } {
            if got >= 18 {
                combined.extend_from_slice(&dev_desc);
            }
        }

        let mut cfg_hdr = [0u8; 9];
        let mut cfg_hdr_req = UsbdevfsCtrlTransfer {
            b_request_type: USB_DIR_IN,
            b_request: 0x06,
            w_value: (USB_DT_CONFIG as u16) << 8,
            w_index: 0,
            w_length: 9,
            timeout: 1000,
            data: cfg_hdr.as_mut_ptr() as *mut c_void,
        };
        let got_hdr = unsafe { ioctl_ptr(fd, USBDEVFS_CONTROL, &mut cfg_hdr_req) }
            .map_err(|e| AppError::Io(format!("USB GET_DESCRIPTOR(CONFIG) 失败: {e}")))?;
        if got_hdr < 9 {
            return Err(AppError::Io("USB 配置描述符读取不完整".to_string()));
        }
        let total_len = u16::from_le_bytes([cfg_hdr[2], cfg_hdr[3]]).min(32_768) as usize;
        let mut cfg_full = vec![0u8; total_len.max(9)];
        let mut cfg_full_req = UsbdevfsCtrlTransfer {
            b_request_type: USB_DIR_IN,
            b_request: 0x06,
            w_value: (USB_DT_CONFIG as u16) << 8,
            w_index: 0,
            w_length: cfg_full.len() as u16,
            timeout: 1000,
            data: cfg_full.as_mut_ptr() as *mut c_void,
        };
        let got_full = unsafe { ioctl_ptr(fd, USBDEVFS_CONTROL, &mut cfg_full_req) }
            .map_err(|e| AppError::Io(format!("USB 完整配置描述符读取失败: {e}")))?;
        cfg_full.truncate(got_full.max(0) as usize);
        combined.extend_from_slice(&cfg_full);
        Ok(combined)
    }

    pub fn detach_kernel_driver(fd: i32, iface: u8) {
        let mut req = UsbdevfsIoctl {
            ifno: iface as i32,
            ioctl_code: USBDEVFS_DISCONNECT as i32,
            data: std::ptr::null_mut(),
        };
        let _ = unsafe { ioctl_ptr(fd, USBDEVFS_IOCTL, &mut req) };
    }

    pub fn claim_interface(fd: i32, iface: u8) -> AppResult<()> {
        detach_kernel_driver(fd, iface);
        let mut num = iface as u32;
        unsafe { ioctl_ptr(fd, USBDEVFS_CLAIMINTERFACE, &mut num) }
            .map_err(|e| AppError::AudioEngineUnavailable(format!("USB 声明接口 #{iface} 失败: {e}")))?;
        Ok(())
    }

    pub fn release_interface(fd: i32, iface: u8) {
        let mut num = iface as u32;
        let _ = unsafe { ioctl_ptr(fd, USBDEVFS_RELEASEINTERFACE, &mut num) };
    }

    pub fn set_interface(fd: i32, iface: u8, alt: u8) -> AppResult<()> {
        let mut req = UsbdevfsSetInterface {
            interface: iface as u32,
            altsetting: alt as u32,
        };
        unsafe { ioctl_ptr(fd, USBDEVFS_SETINTERFACE, &mut req) }.map_err(|e| {
            AppError::AudioEngineUnavailable(format!(
                "USB 切换接口 #{iface} AltSetting #{alt} 失败: {e}"
            ))
        })?;
        Ok(())
    }

    pub fn clear_halt(fd: i32, endpoint: u8) {
        let mut ep = endpoint as u32;
        let _ = unsafe { ioctl_ptr(fd, USBDEVFS_CLEAR_HALT, &mut ep) };
    }

    pub fn control_transfer(fd: i32, pkt: &mut UacControlPacket, timeout_ms: u32) -> AppResult<usize> {
        let mut req = UsbdevfsCtrlTransfer {
            b_request_type: pkt.bm_request_type,
            b_request: pkt.b_request,
            w_value: pkt.w_value,
            w_index: pkt.w_index,
            w_length: pkt.data.len() as u16,
            timeout: timeout_ms,
            data: pkt.data.as_mut_ptr() as *mut c_void,
        };
        let n = unsafe { ioctl_ptr(fd, USBDEVFS_CONTROL, &mut req) }.map_err(|e| {
            AppError::AudioEngineUnavailable(format!(
                "USB 控制传输失败 (req=0x{:02X} val=0x{:04X} idx=0x{:04X}): {e}",
                pkt.b_request, pkt.w_value, pkt.w_index
            ))
        })?;
        Ok(n.max(0) as usize)
    }

    const FEEDBACK_URB_CTX: usize = 0xFB00;
    const FEEDBACK_POLL_INTERVAL_URBS: u32 = 4;
    const MAX_CONSECUTIVE_OUT_URB_ERRORS: u32 = 4;

    #[inline]
    fn extract_io_disconnect_errno(err: &io::Error) -> Option<i32> {
        let raw = err.raw_os_error()?;
        if is_fatal_usb_disconnect_errno(raw) {
            Some((raw as i64).unsigned_abs() as i32)
        } else {
            None
        }
    }

    /// Inspect a reaped audio OUT isochronous URB for fatal physical USB disconnect status codes
    /// (`-ENODEV`, `-ESHUTDOWN`, `-EPROTO`, `-EBADF`, `-ENXIO`, `-ECONNRESET`, `-EXDEV`),
    /// returning `(fatal_disconnect_errno, had_any_urb_error)`.
    #[inline]
    fn inspect_reaped_out_urb(
        urb: &UsbdevfsIsoUrb<ISO_PACKETS_PER_URB>,
        prev_error_streak: u32,
    ) -> (Option<i32>, bool) {
        if urb.header.status != 0 {
            let hdr_err = (urb.header.status as i64).unsigned_abs() as i32;
            if is_fatal_usb_disconnect_errno(hdr_err) {
                return (Some(hdr_err), true);
            }
            return (None, true);
        }

        let mut active_pkts = 0usize;
        let mut failed_pkts = 0usize;
        let mut fatal_pkt_errno: Option<i32> = None;
        for pkt in &urb.iso_frame_desc {
            if pkt.length == 0 {
                continue;
            }
            active_pkts += 1;
            if pkt.status != 0 {
                failed_pkts += 1;
                let pkt_err = ((pkt.status as i32) as i64).unsigned_abs() as i32;
                if is_fatal_usb_disconnect_errno(pkt_err) && fatal_pkt_errno.is_none() {
                    fatal_pkt_errno = Some(pkt_err);
                }
            }
        }

        if active_pkts > 0 && failed_pkts == active_pkts {
            if let Some(code) = fatal_pkt_errno {
                let immediate_bus_drop = matches!(
                    code,
                    LINUX_USBFS_ENODEV
                        | LINUX_USBFS_ESHUTDOWN
                        | LINUX_USBFS_EBADF
                        | LINUX_USBFS_ENXIO
                );
                if immediate_bus_drop || prev_error_streak >= 1 {
                    return (Some(code), true);
                }
            }
            return (None, true);
        }

        (None, false)
    }

    fn try_submit_feedback_urb(
        fd: i32,
        ep_in: u8,
        fb_urb: &mut UsbdevfsIsoUrb<1>,
        fb_buf: &mut [u8; 8],
        pkt_len: usize,
    ) -> io::Result<()> {
        fb_buf.fill(0);
        fb_urb.iso_frame_desc[0].length = pkt_len as u32;
        fb_urb.iso_frame_desc[0].actual_length = 0;
        fb_urb.iso_frame_desc[0].status = 0;
        fb_urb.header.urb_type = USBDEVFS_URB_TYPE_ISO;
        fb_urb.header.endpoint = ep_in;
        fb_urb.header.status = 0;
        fb_urb.header.flags = USBDEVFS_URB_ISO_ASAP;
        fb_urb.header.buffer = fb_buf.as_mut_ptr() as *mut c_void;
        fb_urb.header.buffer_length = pkt_len as i32;
        fb_urb.header.actual_length = 0;
        fb_urb.header.start_frame = 0;
        fb_urb.header.number_of_packets = 1;
        fb_urb.header.error_count = 0;
        fb_urb.header.signr = 0;
        fb_urb.header.usercontext = FEEDBACK_URB_CTX as *mut c_void;

        unsafe {
            ioctl_ptr(
                fd,
                USBDEVFS_SUBMITURB,
                &mut fb_urb.header as *mut UsbdevfsUrb,
            )?;
        }
        Ok(())
    }

    /// Run async quad-buffered ISO URB streaming loop (`USBDEVFS_SUBMITURB` / `USBDEVFS_REAPURB`)
    /// with zero-allocation lossless subslot repacking, UAC1/UAC2 async `0x81` feedback pacing,
    /// zero-DC format-aware anti-pop silence drain (`0x69` Native DSD / `0x05,0xFA`+`0x6969` DoP /
    /// `0x00` PCM) before controlled stop, and immediate 0%-CPU exit on sudden USB-C OTG unplug.
    ///
    /// Returns `Some(disconnect_errno)` when terminated by physical USB disconnect (`ENODEV`,
    /// `ESHUTDOWN`, `EPROTO`, `EBADF`, `ENXIO`), or `None` on controlled stop.
    #[allow(clippy::too_many_arguments)]
    pub fn run_iso_stream_loop<F>(
        fd: i32,
        endpoint: u8,
        feedback_in_endpoint: Option<u8>,
        feedback_max_packet_size: u16,
        is_high_speed: bool,
        mut pacer: IsoPacer,
        mut repacker: SubslotScratchRepacker,
        stop_flag: Arc<AtomicBool>,
        abort_flag: Arc<AtomicBool>,
        frames_written: Arc<AtomicU64>,
        underruns: Arc<AtomicU64>,
        mut pull_pcm: F,
    ) -> Option<i32>
    where
        F: FnMut(&mut [u8]) -> usize,
    {
        let wire_frame_bytes = pacer.frame_bytes.max(1);
        let urb_buf_cap = pacer.max_urb_bytes(ISO_PACKETS_PER_URB).max(1024);
        let init_byte = repacker.mode().initial_fill_byte();
        let mut buffers: Vec<Vec<u8>> = (0..ISO_URB_COUNT)
            .map(|_| vec![init_byte; urb_buf_cap])
            .collect();
        let mut urbs: Vec<Box<UsbdevfsIsoUrb<ISO_PACKETS_PER_URB>>> = (0..ISO_URB_COUNT)
            .map(|slot| {
                Box::new(UsbdevfsIsoUrb {
                    header: UsbdevfsUrb {
                        urb_type: USBDEVFS_URB_TYPE_ISO,
                        endpoint,
                        status: 0,
                        flags: USBDEVFS_URB_ISO_ASAP,
                        buffer: buffers[slot].as_mut_ptr() as *mut c_void,
                        buffer_length: 0,
                        actual_length: 0,
                        start_frame: 0,
                        number_of_packets: ISO_PACKETS_PER_URB as i32,
                        error_count: 0,
                        signr: 0,
                        usercontext: slot as *mut c_void,
                    },
                    iso_frame_desc: [UsbdevfsIsoPacketDesc::default(); ISO_PACKETS_PER_URB],
                })
            })
            .collect();

        let mut fb_buf: Box<[u8; 8]> = Box::new([0u8; 8]);
        let mut fb_pkt_len: usize = match feedback_max_packet_size {
            3 => 3,
            4 => 4,
            _ => {
                if is_high_speed {
                    4
                } else {
                    3
                }
            }
        };
        let mut fb_urb = Box::new(UsbdevfsIsoUrb::<1> {
            header: UsbdevfsUrb {
                urb_type: USBDEVFS_URB_TYPE_ISO,
                endpoint: feedback_in_endpoint.unwrap_or(0),
                status: 0,
                flags: USBDEVFS_URB_ISO_ASAP,
                buffer: fb_buf.as_mut_ptr() as *mut c_void,
                buffer_length: fb_pkt_len as i32,
                actual_length: 0,
                start_frame: 0,
                number_of_packets: 1,
                error_count: 0,
                signr: 0,
                usercontext: FEEDBACK_URB_CTX as *mut c_void,
            },
            iso_frame_desc: [UsbdevfsIsoPacketDesc::default(); 1],
        });
        let mut fb_enabled = feedback_in_endpoint.is_some();
        let mut fb_in_flight = false;
        let mut fb_error_streak = 0u32;
        let mut out_urbs_since_fb = 0u32;
        let mut out_urb_error_streak = 0u32;
        let mut fatal_disconnect_errno: Option<i32> = None;

        let fill_and_submit = |slot: usize,
                               urb: &mut UsbdevfsIsoUrb<ISO_PACKETS_PER_URB>,
                               buf: &mut [u8],
                               pacer: &mut IsoPacer,
                               repacker: &mut SubslotScratchRepacker,
                               pull_pcm: &mut F|
         -> Result<usize, io::Error> {
            let max_buf_frames = buf.len() / wire_frame_bytes;
            let mut total_frames = 0usize;
            for pkt in &mut urb.iso_frame_desc {
                let rem_frames = max_buf_frames.saturating_sub(total_frames);
                let pkt_frames = pacer.next_packet_frames().min(rem_frames);
                let pkt_bytes = pkt_frames * wire_frame_bytes;
                pkt.length = pkt_bytes as u32;
                pkt.actual_length = 0;
                pkt.status = 0;
                total_frames += pkt_frames;
            }
            let (total_wire_bytes, had_underrun) =
                repacker.pull_and_fill_wire(buf, total_frames, pull_pcm);
            if had_underrun {
                underruns.fetch_add(1, Ordering::Relaxed);
            }
            urb.header.status = 0;
            urb.header.actual_length = 0;
            urb.header.error_count = 0;
            urb.header.buffer = buf.as_mut_ptr() as *mut c_void;
            urb.header.buffer_length = total_wire_bytes as i32;
            urb.header.number_of_packets = ISO_PACKETS_PER_URB as i32;
            urb.header.usercontext = slot as *mut c_void;

            unsafe {
                ioctl_ptr(
                    fd,
                    USBDEVFS_SUBMITURB,
                    &mut urb.header as *mut UsbdevfsUrb,
                )?;
            }
            Ok(total_frames)
        };

        let fill_silence_and_submit = |slot: usize,
                                       urb: &mut UsbdevfsIsoUrb<ISO_PACKETS_PER_URB>,
                                       buf: &mut [u8],
                                       pacer: &mut IsoPacer,
                                       repacker: &mut SubslotScratchRepacker,
                                       align_even_dop_end: bool|
         -> Result<usize, io::Error> {
            let max_buf_frames = buf.len() / wire_frame_bytes;
            let mut total_frames = 0usize;
            for pkt in &mut urb.iso_frame_desc {
                let rem_frames = max_buf_frames.saturating_sub(total_frames);
                let pkt_frames = pacer.next_packet_frames().min(rem_frames);
                let pkt_bytes = pkt_frames * wire_frame_bytes;
                pkt.length = pkt_bytes as u32;
                pkt.actual_length = 0;
                pkt.status = 0;
                total_frames += pkt_frames;
            }
            if align_even_dop_end && repacker.mode() == UsbStreamMode::Dop {
                // Ensure total DoP frames land on a completed `0x05, 0xFA` pair before altsetting=0.
                let next_is_odd = repacker.next_dop_marker() == DOP_MARKER_ODD;
                let ends_odd = if next_is_odd {
                    total_frames % 2 == 0
                } else {
                    total_frames % 2 == 1
                };
                if ends_odd {
                    let last_pkt = &mut urb.iso_frame_desc[ISO_PACKETS_PER_URB - 1];
                    let max_pkt_bytes = if pacer.max_packet_bytes > 0 {
                        pacer.max_packet_bytes
                    } else {
                        (last_pkt.length as usize) + wire_frame_bytes
                    };
                    if total_frames < max_buf_frames
                        && (last_pkt.length as usize) + wire_frame_bytes <= max_pkt_bytes
                    {
                        last_pkt.length += wire_frame_bytes as u32;
                        total_frames += 1;
                    } else if (last_pkt.length as usize) >= 2 * wire_frame_bytes {
                        last_pkt.length -= wire_frame_bytes as u32;
                        total_frames -= 1;
                    }
                }
            }
            let (total_wire_bytes, actual_frames) =
                repacker.fill_anti_pop_silence_wire(buf, total_frames, false);
            urb.header.status = 0;
            urb.header.actual_length = 0;
            urb.header.error_count = 0;
            urb.header.buffer = buf.as_mut_ptr() as *mut c_void;
            urb.header.buffer_length = total_wire_bytes as i32;
            urb.header.number_of_packets = ISO_PACKETS_PER_URB as i32;
            urb.header.usercontext = slot as *mut c_void;

            unsafe {
                ioctl_ptr(
                    fd,
                    USBDEVFS_SUBMITURB,
                    &mut urb.header as *mut UsbdevfsUrb,
                )?;
            }
            Ok(actual_frames)
        };

        let mut in_flight = [false; ISO_URB_COUNT];
        for slot in 0..ISO_URB_COUNT {
            if stop_flag.load(Ordering::Relaxed) || abort_flag.load(Ordering::Relaxed) {
                break;
            }
            match fill_and_submit(
                slot,
                &mut urbs[slot],
                &mut buffers[slot],
                &mut pacer,
                &mut repacker,
                &mut pull_pcm,
            ) {
                Ok(frames) => {
                    in_flight[slot] = true;
                    frames_written.fetch_add(frames as u64, Ordering::Relaxed);
                }
                Err(e) => {
                    if let Some(code) = extract_io_disconnect_errno(&e) {
                        fatal_disconnect_errno = Some(code);
                    }
                    warn!("USBDEVFS_SUBMITURB initial slot {slot} failed: {e}");
                    break;
                }
            }
        }

        // Submit initial ISO IN async feedback URB (4-byte 16.16 or 3-byte 10.14); gracefully fall
        // back to nominal host IsoPacer if rejected by the USB DAC.
        if fb_enabled
            && fatal_disconnect_errno.is_none()
            && !stop_flag.load(Ordering::Relaxed)
            && !abort_flag.load(Ordering::Relaxed)
            && in_flight.iter().any(|&x| x)
        {
            if let Some(ep_in) = feedback_in_endpoint {
                match try_submit_feedback_urb(fd, ep_in, &mut fb_urb, &mut fb_buf, fb_pkt_len) {
                    Ok(()) => {
                        fb_in_flight = true;
                    }
                    Err(first_err) => {
                        if let Some(code) = extract_io_disconnect_errno(&first_err) {
                            fatal_disconnect_errno = Some(code);
                        } else {
                            let alt_len = if fb_pkt_len == 4 { 3 } else { 4 };
                            match try_submit_feedback_urb(
                                fd,
                                ep_in,
                                &mut fb_urb,
                                &mut fb_buf,
                                alt_len,
                            ) {
                                Ok(()) => {
                                    fb_pkt_len = alt_len;
                                    fb_in_flight = true;
                                }
                                Err(second_err) => {
                                    if let Some(code) = extract_io_disconnect_errno(&second_err) {
                                        fatal_disconnect_errno = Some(code);
                                    }
                                    debug!(
                                        "UAC feedback EP 0x{ep_in:02X} URB rejected ({first_err}); falling back to nominal IsoPacer"
                                    );
                                    fb_enabled = false;
                                    pacer.clear_feedback();
                                }
                            }
                        }
                    }
                }
            }
        }

        while fatal_disconnect_errno.is_none()
            && !stop_flag.load(Ordering::Relaxed)
            && !abort_flag.load(Ordering::Relaxed)
            && in_flight.iter().any(|&x| x)
        {
            let mut reaped_ptr: *mut c_void = std::ptr::null_mut();
            match unsafe { ioctl_ptr(fd, USBDEVFS_REAPURB, &mut reaped_ptr) } {
                Ok(_) if !reaped_ptr.is_null() => {
                    let reaped_hdr = unsafe { &*(reaped_ptr as *const UsbdevfsUrb) };
                    let ctx = reaped_hdr.usercontext as usize;
                    if ctx < ISO_URB_COUNT {
                        in_flight[ctx] = false;
                        let (fatal_opt, had_err) =
                            inspect_reaped_out_urb(&urbs[ctx], out_urb_error_streak);
                        if let Some(code) = fatal_opt {
                            fatal_disconnect_errno = Some(code);
                            warn!("USB ISO OUT URB disconnected (errno={code}); exiting reaper immediately");
                            break;
                        }
                        if had_err {
                            out_urb_error_streak = out_urb_error_streak.saturating_add(1);
                            if out_urb_error_streak >= MAX_CONSECUTIVE_OUT_URB_ERRORS {
                                warn!(
                                    "USB ISO OUT URB failed {out_urb_error_streak} consecutive times (status={}); halting reaper",
                                    urbs[ctx].header.status
                                );
                                break;
                            }
                        } else {
                            out_urb_error_streak = 0;
                        }

                        if !stop_flag.load(Ordering::Relaxed) && !abort_flag.load(Ordering::Relaxed)
                        {
                            match fill_and_submit(
                                ctx,
                                &mut urbs[ctx],
                                &mut buffers[ctx],
                                &mut pacer,
                                &mut repacker,
                                &mut pull_pcm,
                            ) {
                                Ok(frames) => {
                                    in_flight[ctx] = true;
                                    frames_written.fetch_add(frames as u64, Ordering::Relaxed);
                                }
                                Err(e) => {
                                    if let Some(code) = extract_io_disconnect_errno(&e) {
                                        fatal_disconnect_errno = Some(code);
                                    }
                                    warn!("USBDEVFS_SUBMITURB resubmit failed: {e}");
                                    break;
                                }
                            }

                            out_urbs_since_fb = out_urbs_since_fb.saturating_add(1);
                            if fb_enabled
                                && !fb_in_flight
                                && out_urbs_since_fb >= FEEDBACK_POLL_INTERVAL_URBS
                            {
                                out_urbs_since_fb = 0;
                                if let Some(ep_in) = feedback_in_endpoint {
                                    match try_submit_feedback_urb(
                                        fd,
                                        ep_in,
                                        &mut fb_urb,
                                        &mut fb_buf,
                                        fb_pkt_len,
                                    ) {
                                        Ok(()) => {
                                            fb_in_flight = true;
                                        }
                                        Err(e) => {
                                            if let Some(code) = extract_io_disconnect_errno(&e) {
                                                fatal_disconnect_errno = Some(code);
                                                break;
                                            }
                                            debug!(
                                                "UAC feedback EP 0x{ep_in:02X} resubmit rejected ({e}); reverting to nominal IsoPacer"
                                            );
                                            fb_enabled = false;
                                            pacer.clear_feedback();
                                        }
                                    }
                                }
                            }
                        }
                    } else if ctx == FEEDBACK_URB_CTX {
                        fb_in_flight = false;
                        if fb_urb.header.status != 0 {
                            let fb_hdr_err =
                                (fb_urb.header.status as i64).unsigned_abs() as i32;
                            if is_fatal_usb_disconnect_errno(fb_hdr_err) {
                                fatal_disconnect_errno = Some(fb_hdr_err);
                                warn!(
                                    "UAC feedback URB disconnected (errno={fb_hdr_err}); exiting reaper immediately"
                                );
                                break;
                            }
                        }
                        let urb_ok =
                            fb_urb.header.status == 0 && fb_urb.iso_frame_desc[0].status == 0;
                        let raw_actual = if fb_urb.iso_frame_desc[0].actual_length > 0 {
                            fb_urb.iso_frame_desc[0].actual_length as usize
                        } else {
                            fb_urb.header.actual_length.max(0) as usize
                        };
                        let actual_len = raw_actual.min(fb_pkt_len);
                        if urb_ok && actual_len >= 3 {
                            if pacer
                                .apply_usb_feedback_urb_payload(&fb_buf[..actual_len])
                                .is_some()
                            {
                                fb_error_streak = 0;
                            } else {
                                fb_error_streak = fb_error_streak.saturating_add(1);
                                if fb_error_streak >= 8 {
                                    debug!(
                                        "UAC feedback URB delivered 8 consecutive malformed packets; reverting to nominal IsoPacer"
                                    );
                                    fb_enabled = false;
                                    pacer.clear_feedback();
                                }
                            }
                        } else if !urb_ok {
                            fb_error_streak = fb_error_streak.saturating_add(1);
                            if fb_error_streak >= 8 {
                                debug!(
                                    "UAC feedback URB reported 8 consecutive errors; reverting to nominal IsoPacer"
                                );
                                fb_enabled = false;
                                pacer.clear_feedback();
                            }
                        }
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    if let Some(code) = extract_io_disconnect_errno(&e) {
                        fatal_disconnect_errno = Some(code);
                    }
                    warn!("USBDEVFS_REAPURB terminated ISO loop: {e}");
                    break;
                }
            }
        }

        // High-sensitivity IEM (115+ dB/mW) zero-DC anti-pop drain on controlled stop/pause/rate-switch:
        // Flush `ANTI_POP_DRAIN_MS` of format-aware zero-DC silence (`0x69` Native DSD, parity-continuous
        // `0x05/0xFA` + `0x6969` DoP, `0x00` PCM) BEFORE `altsetting = 0` or clock reprogramming.
        // Skipped immediately when `fatal_disconnect_errno.is_some()` or `abort_flag` (physical unplug).
        if fatal_disconnect_errno.is_none()
            && !abort_flag.load(Ordering::Acquire)
            && in_flight.iter().any(|&x| x)
        {
            let mut silence_urbs_remaining =
                anti_pop_drain_urb_count(pacer.packets_per_sec, ISO_PACKETS_PER_URB);
            while in_flight.iter().any(|&x| x) {
                if abort_flag.load(Ordering::Acquire) {
                    break;
                }
                let mut reaped_ptr: *mut c_void = std::ptr::null_mut();
                match unsafe { ioctl_ptr(fd, USBDEVFS_REAPURB, &mut reaped_ptr) } {
                    Ok(_) if !reaped_ptr.is_null() => {
                        let reaped_hdr = unsafe { &*(reaped_ptr as *const UsbdevfsUrb) };
                        let ctx = reaped_hdr.usercontext as usize;
                        if ctx < ISO_URB_COUNT {
                            in_flight[ctx] = false;
                            let (fatal_opt, had_err) = inspect_reaped_out_urb(&urbs[ctx], 1);
                            if let Some(code) = fatal_opt {
                                fatal_disconnect_errno = Some(code);
                                break;
                            }
                            if had_err {
                                break;
                            }
                            if silence_urbs_remaining > 0 && !abort_flag.load(Ordering::Acquire) {
                                let align_even_dop = silence_urbs_remaining == 1;
                                match fill_silence_and_submit(
                                    ctx,
                                    &mut urbs[ctx],
                                    &mut buffers[ctx],
                                    &mut pacer,
                                    &mut repacker,
                                    align_even_dop,
                                ) {
                                    Ok(_) => {
                                        in_flight[ctx] = true;
                                        silence_urbs_remaining -= 1;
                                    }
                                    Err(e) => {
                                        if let Some(code) = extract_io_disconnect_errno(&e) {
                                            fatal_disconnect_errno = Some(code);
                                        }
                                        break;
                                    }
                                }
                            }
                        } else if ctx == FEEDBACK_URB_CTX {
                            fb_in_flight = false;
                        }
                    }
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        if let Some(code) = extract_io_disconnect_errno(&e) {
                            fatal_disconnect_errno = Some(code);
                        }
                        break;
                    }
                }
            }
        }

        // Cleanly discard & drain any remaining in-flight audio OUT + feedback IN URBs before freeing buffers.
        for slot in 0..ISO_URB_COUNT {
            if in_flight[slot] {
                let _ = unsafe {
                    ioctl_ptr(
                        fd,
                        USBDEVFS_DISCARDURB,
                        &mut urbs[slot].header as *mut UsbdevfsUrb,
                    )
                };
            }
        }
        if fb_in_flight {
            let _ = unsafe {
                ioctl_ptr(
                    fd,
                    USBDEVFS_DISCARDURB,
                    &mut fb_urb.header as *mut UsbdevfsUrb,
                )
            };
        }

        // When hardware disconnected, use non-blocking `USBDEVFS_REAPURBNDELAY` so a dead OTG port
        // can NEVER block the exiting reaper thread; still retry `EINTR` and poll bounded `EAGAIN`
        // (up to 60ms) so kernel HCD asynchronous unlink finishes before `urbs`/`buffers` drop!
        let nonblocking = fatal_disconnect_errno.is_some() || abort_flag.load(Ordering::Acquire);
        let reap_ioctl = if nonblocking {
            USBDEVFS_REAPURBNDELAY
        } else {
            USBDEVFS_REAPURB
        };
        super::reap_discarded_urbs_until_drained(
            &mut in_flight,
            &mut fb_in_flight,
            nonblocking,
            || {
                let mut reaped_ptr: *mut c_void = std::ptr::null_mut();
                match unsafe { ioctl_ptr(fd, reap_ioctl, &mut reaped_ptr) } {
                    Ok(_) if !reaped_ptr.is_null() => {
                        let reaped_hdr = unsafe { &*(reaped_ptr as *const UsbdevfsUrb) };
                        Ok(Some(reaped_hdr.usercontext as usize))
                    }
                    Ok(_) => Ok(None),
                    Err(e) => Err(e),
                }
            },
        );

        fatal_disconnect_errno
    }
}

/// Sentinel URB `usercontext` value tagging the asynchronous ISO IN feedback URB.
#[cfg(any(target_os = "android", target_os = "linux", test))]
pub(crate) const FEEDBACK_URB_CTX_ID: usize = usize::MAX;

/// Drain discarded in-flight audio OUT + feedback IN URBs before freeing userspace DMA buffers:
/// - Always retries `EINTR` (`ErrorKind::Interrupted`) instead of leaking active kernel URBs.
/// - On non-blocking `USBDEVFS_REAPURBNDELAY`, polls bounded `WouldBlock` (`EAGAIN`) up to 60ms
///   while HCD finishes asynchronous unlink, exiting immediately on terminal disconnect (`ENODEV`,
///   `EBADF`, `ENXIO`, `ESHUTDOWN`) or once every in-flight slot has been reaped.
#[cfg(any(target_os = "android", target_os = "linux", test))]
pub(crate) fn reap_discarded_urbs_until_drained<F>(
    in_flight: &mut [bool; ISO_URB_COUNT],
    fb_in_flight: &mut bool,
    nonblocking: bool,
    mut try_reap_ctx: F,
) -> usize
where
    F: FnMut() -> std::io::Result<Option<usize>>,
{
    const MAX_EAGAIN_POLLS: usize = 60;
    const MAX_EINTR_RETRIES: usize = 64;
    let mut reaped_count = 0usize;
    let mut eagain_polls = 0usize;
    let mut eintr_retries = 0usize;

    while in_flight.iter().any(|&x| x) || *fb_in_flight {
        match try_reap_ctx() {
            Ok(Some(ctx)) => {
                eagain_polls = 0;
                eintr_retries = 0;
                if ctx < ISO_URB_COUNT {
                    if in_flight[ctx] {
                        in_flight[ctx] = false;
                        reaped_count += 1;
                    }
                } else if ctx == FEEDBACK_URB_CTX_ID && *fb_in_flight {
                    *fb_in_flight = false;
                    reaped_count += 1;
                }
            }
            Ok(None) => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                eintr_retries += 1;
                if eintr_retries >= MAX_EINTR_RETRIES {
                    break;
                }
                continue;
            }
            Err(e) if nonblocking && e.kind() == std::io::ErrorKind::WouldBlock => {
                eagain_polls += 1;
                if eagain_polls >= MAX_EAGAIN_POLLS {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            Err(_) => break,
        }
    }
    reaped_count
}

// ============================================================================
// High-Level Thread-Safe UAC2 Exclusive Driver State Machine
// ============================================================================

/// Callback invoked immediately on native USB reaper disconnect `(vid, pid, linux_errno)`
/// so `AppCore` / `AudioEngineCoordinator` can pause playback in `< 1 ms`.
pub type UsbHardwareDisconnectHook = Arc<dyn Fn(u16, u16, i32) + Send + Sync + 'static>;

/// Duplicate an open USB device descriptor so JVM/`UsbDeviceConnection.close()` cannot invalidate
/// the descriptor while the native `Uac2Driver` and its isochronous worker thread are running.
#[cfg(unix)]
fn dup_owned_fd(raw_fd: i32) -> AppResult<i32> {
    if raw_fd < 0 {
        return Ok(-1);
    }
    // SAFETY: Caller supplies an open POSIX file descriptor (e.g. Android `UsbDeviceConnection.fd`).
    let duped = unsafe { libc::dup(raw_fd) };
    if duped < 0 {
        let err = std::io::Error::last_os_error();
        return Err(AppError::Io(format!(
            "复制 USB 文件描述符 libc::dup({raw_fd}) 失败: {err}"
        )));
    }
    Ok(duped)
}

#[cfg(unix)]
fn close_owned_fd(fd: &mut i32) {
    let raw = *fd;
    if raw >= 0 {
        *fd = -1;
        // SAFETY: Invoked strictly under `driver_state` mutex after the ISO thread has exited
        // (or by the exiting ISO reaper thread itself on sudden disconnect) so `fd` is closed once.
        unsafe {
            let _ = libc::close(raw);
        }
    }
}

#[cfg(not(unix))]
fn close_owned_fd(fd: &mut i32) {
    *fd = -1;
}

/// RAII guard preventing a `libc::dup`'d descriptor from leaking on early error returns during attach.
#[cfg(unix)]
struct OwnedFdGuard {
    fd: i32,
}

#[cfg(unix)]
impl OwnedFdGuard {
    fn new(fd: i32) -> Self {
        Self { fd }
    }

    fn get(&self) -> i32 {
        self.fd
    }

    fn into_raw(mut self) -> i32 {
        let fd = self.fd;
        self.fd = -1;
        fd
    }
}

#[cfg(unix)]
impl Drop for OwnedFdGuard {
    fn drop(&mut self) {
        close_owned_fd(&mut self.fd);
    }
}

#[cfg(target_os = "android")]
fn probe_android_hardware_volume(fd: i32, topology: &UacDeviceTopology) -> UsbHardwareVolumeState {
    let Some(fu) = resolve_playback_volume_feature_unit(topology) else {
        return UsbHardwareVolumeState::default();
    };
    let channels = fu.volume_channels();
    let Some(&probe_ch) = channels.first() else {
        return UsbHardwareVolumeState::default();
    };
    let ctrl_iface = topology.control_interface;
    let range_opt = match topology.uac_version {
        UacVersion::Uac2 => {
            let mut pkt = build_uac2_get_volume_range_ctrl(ctrl_iface, fu.unit_id, probe_ch, 64);
            match android_usbfs::control_transfer(fd, &mut pkt, 500) {
                Ok(got) if got >= 8 => parse_uac2_volume_range(&pkt.data[..got]),
                _ => None,
            }
        }
        UacVersion::Uac1 => {
            let mut min_pkt = build_uac1_get_volume_min_ctrl(ctrl_iface, fu.unit_id, probe_ch);
            let mut max_pkt = build_uac1_get_volume_max_ctrl(ctrl_iface, fu.unit_id, probe_ch);
            let mut res_pkt = build_uac1_get_volume_res_ctrl(ctrl_iface, fu.unit_id, probe_ch);
            let got_min = android_usbfs::control_transfer(fd, &mut min_pkt, 400).unwrap_or(0);
            let got_max = android_usbfs::control_transfer(fd, &mut max_pkt, 400).unwrap_or(0);
            let got_res = android_usbfs::control_transfer(fd, &mut res_pkt, 400).unwrap_or(0);
            if got_min >= 2 && got_max >= 2 {
                parse_uac1_volume_range(
                    &min_pkt.data[..got_min],
                    &max_pkt.data[..got_max],
                    &res_pkt.data[..got_res],
                )
            } else {
                None
            }
        }
    };

    let Some(range) = range_opt else {
        return UsbHardwareVolumeState::default();
    };

    let mut cur_pkt = match topology.uac_version {
        UacVersion::Uac2 => build_uac2_get_volume_cur_ctrl(ctrl_iface, fu.unit_id, probe_ch),
        UacVersion::Uac1 => build_uac1_get_volume_cur_ctrl(ctrl_iface, fu.unit_id, probe_ch),
    };
    let current_raw = match android_usbfs::control_transfer(fd, &mut cur_pkt, 400) {
        Ok(got) if got >= 2 => i16::from_le_bytes([cur_pkt.data[0], cur_pkt.data[1]]),
        _ => range.max_raw.min(0),
    };

    let state = UsbHardwareVolumeState::from_range(
        fu.unit_id,
        channels,
        fu.supports_mute(),
        range,
        current_raw,
    );
    info!(
        "Probed USB DAC FEATURE_UNIT #{} hw volume: {:.1} dB (range {:.1}..{:.1} dB, step {:.2} dB, ch={:?})",
        state.unit_id, state.current_db, state.min_db, state.max_db, state.step_db, state.channels
    );
    state
}

struct AttachedUsbDac {
    fd: i32,
    owns_fd: bool,
    vid: u16,
    pid: u16,
    product_name: String,
    topology: UacDeviceTopology,
    claimed_interfaces: Vec<u8>,
    active_alt: Option<UacAltSetting>,
    active_sample_rate: u32,
    active_source_bit_depth: u16,
    active_source_channels: u16,
    active_mode: UsbStreamMode,
    active_clock_source_id: Option<u8>,
    hw_volume: UsbHardwareVolumeState,
    kernel_bypass_active: bool,
    streaming_active: bool,
    #[cfg(test)]
    stream_start_count: u64,
    stop_flag: Arc<AtomicBool>,
    abort_flag: Arc<AtomicBool>,
    hw_disconnected: Arc<AtomicBool>,
    disconnect_errno: Arc<AtomicI32>,
    stream_thread: Option<JoinHandle<()>>,
    frames_written: Arc<AtomicU64>,
    underruns: Arc<AtomicU64>,
}

impl AttachedUsbDac {
    #[inline]
    fn is_streaming(&self) -> bool {
        if self.hw_disconnected.load(Ordering::Acquire) {
            return false;
        }
        #[cfg(target_os = "android")]
        {
            if self.fd >= 0 {
                self.streaming_active
                    && self
                        .stream_thread
                        .as_ref()
                        .is_some_and(|handle| !handle.is_finished())
            } else {
                self.streaming_active
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            self.streaming_active
        }
    }

    fn snapshot(&self) -> UsbDacSessionInfo {
        let active_alt = self.active_alt.as_ref();
        let disconnected = self.hw_disconnected.load(Ordering::Acquire);
        let errno = self.disconnect_errno.load(Ordering::Acquire);
        let fd_valid = self.fd >= 0 && !disconnected;
        UsbDacSessionInfo {
            connected: !disconnected,
            fd_valid,
            vid: self.vid,
            pid: self.pid,
            product_name: self.product_name.clone(),
            uac_version: match self.topology.uac_version {
                UacVersion::Uac2 => "UAC 2.0".to_string(),
                UacVersion::Uac1 => "UAC 1.0".to_string(),
            },
            active_sample_rate: self.active_sample_rate,
            active_bit_depth: active_alt
                .map(|a| a.bit_resolution as u16)
                .unwrap_or(self.topology.max_bit_depth),
            active_channels: active_alt.map(|a| a.channels as u16).unwrap_or(2),
            active_interface: active_alt.map(|a| a.interface_num).unwrap_or(0),
            active_alt_setting: active_alt.map(|a| a.alt_setting).unwrap_or(0),
            iso_out_endpoint: active_alt.map(|a| a.iso_out_endpoint).unwrap_or(0),
            feedback_in_endpoint: active_alt.and_then(|a| a.feedback_in_endpoint),
            sync_mode: active_alt
                .map(|a| format!("{:?}", a.sync_type))
                .unwrap_or_else(|| "Asynchronous".to_string()),
            clock_source_id: self.active_clock_source_id,
            supports_dop: self.topology.supports_dop,
            supports_native_dsd: self.topology.supports_native_dsd,
            supported_sample_rates: self.topology.supported_sample_rates.clone(),
            supported_bit_depths: self.topology.supported_bit_depths(),
            kernel_bypass_active: self.kernel_bypass_active && !disconnected,
            streaming: self.is_streaming(),
            frames_written: self.frames_written.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            hardware_disconnected: disconnected,
            last_disconnect_errno: errno,
            hw_volume_supported: self.hw_volume.supported && !disconnected,
            hw_volume_db: if self.hw_volume.supported && !disconnected {
                self.hw_volume.current_db
            } else {
                0.0
            },
            hw_volume: if !disconnected {
                self.hw_volume.clone()
            } else {
                UsbHardwareVolumeState::default()
            },
        }
    }

    /// Take the running stream thread handle after signaling `stop_flag` (and `abort_flag` if
    /// `immediate_abort` or already disconnected) so callers can join outside `Uac2Driver.state`.
    fn begin_stop_stream_locked(&mut self, immediate_abort: bool) -> Option<JoinHandle<()>> {
        self.streaming_active = false;
        if immediate_abort || self.hw_disconnected.load(Ordering::Acquire) {
            self.abort_flag.store(true, Ordering::SeqCst);
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        self.stream_thread.take()
    }

    fn finish_reset_altsetting_zero_locked(&mut self, skip_usb_io: bool) {
        if skip_usb_io || self.hw_disconnected.load(Ordering::Acquire) {
            return;
        }
        #[cfg(target_os = "android")]
        if self.fd >= 0 {
            if let Some(ref alt) = self.active_alt {
                // Return AudioStreaming interface to AltSetting 0 (zero bandwidth idle)
                let _ = android_usbfs::set_interface(self.fd, alt.interface_num, 0);
            }
        }
    }

    fn release_fd_and_interfaces_locked(&mut self, skip_usb_io: bool) {
        #[cfg(target_os = "android")]
        if self.fd >= 0 && !skip_usb_io {
            for &iface in &self.claimed_interfaces {
                android_usbfs::release_interface(self.fd, iface);
            }
        }
        #[cfg(not(target_os = "android"))]
        let _ = skip_usb_io;

        self.claimed_interfaces.clear();
        self.kernel_bypass_active = false;
        if self.owns_fd {
            close_owned_fd(&mut self.fd);
            self.owns_fd = false;
        } else {
            self.fd = -1;
        }
    }

    fn release_hardware_locked(&mut self, immediate_abort: bool) {
        let disconnected = immediate_abort || self.hw_disconnected.load(Ordering::Acquire);
        if let Some(handle) = self.begin_stop_stream_locked(disconnected) {
            let _ = handle.join();
        }
        let now_disconnected = disconnected || self.hw_disconnected.load(Ordering::Acquire);
        self.finish_reset_altsetting_zero_locked(now_disconnected);
        self.release_fd_and_interfaces_locked(now_disconnected);
    }
}

impl Drop for AttachedUsbDac {
    fn drop(&mut self) {
        self.release_hardware_locked(true);
    }
}

fn handle_reaper_hardware_disconnect(
    attached_flag: &AtomicBool,
    disconnected_pending_flag: &AtomicBool,
    driver_state: &Mutex<Option<AttachedUsbDac>>,
    event_sink_lock: &RwLock<Option<Arc<dyn EventSink>>>,
    hook_lock: &RwLock<Option<UsbHardwareDisconnectHook>>,
    expected_fd: i32,
    vid: u16,
    pid: u16,
    product_name: &str,
    errno: i32,
) {
    let mut matched_session = false;
    if let Ok(mut guard) = driver_state.try_lock() {
        if let Some(dac) = guard.as_mut() {
            if expected_fd < 0 || dac.fd == expected_fd {
                matched_session = true;
                dac.hw_disconnected.store(true, Ordering::Release);
                dac.disconnect_errno.store(errno, Ordering::Release);
                dac.streaming_active = false;
                // Release claimed interfaces & close dup'd fd immediately under mutex so dead
                // `usbfs` descriptors never leak and `dac.fd` becomes `-1` atomically.
                dac.release_fd_and_interfaces_locked(false);
                disconnected_pending_flag.store(true, Ordering::Release);
                attached_flag.store(false, Ordering::Release);
            }
        }
    } else {
        // Another thread (`detach()` / `configure_stream()`) currently holds `driver_state` and is
        // joining us; mark `attached = false` and still fire the emergency pause hook/event!
        matched_session = true;
        disconnected_pending_flag.store(true, Ordering::Release);
        attached_flag.store(false, Ordering::Release);
    }

    if !matched_session {
        return;
    }

    if let Ok(hook_guard) = hook_lock.read() {
        if let Some(ref hook) = *hook_guard {
            hook(vid, pid, errno);
        }
    }

    if let Ok(sink_guard) = event_sink_lock.read() {
        if let Some(ref sink) = *sink_guard {
            let payload = json!({
                "vid": vid,
                "pid": pid,
                "productName": product_name,
                "errno": errno,
            })
            .to_string();
            sink.emit_json(USB_DAC_DISCONNECTED_EVENT, &payload);
        }
    }
}

/// Thread-safe manager owning the attached external USB-C UAC1/UAC2 DAC session.
pub struct Uac2Driver {
    attached: Arc<AtomicBool>,
    disconnected_pending: Arc<AtomicBool>,
    state: Arc<Mutex<Option<AttachedUsbDac>>>,
    event_sink: Arc<RwLock<Option<Arc<dyn EventSink>>>>,
    disconnect_hook: Arc<RwLock<Option<UsbHardwareDisconnectHook>>>,
}

impl Default for Uac2Driver {
    fn default() -> Self {
        Self::new()
    }
}

impl Uac2Driver {
    pub fn new() -> Self {
        Self {
            attached: Arc::new(AtomicBool::new(false)),
            disconnected_pending: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(None)),
            event_sink: Arc::new(RwLock::new(None)),
            disconnect_hook: Arc::new(RwLock::new(None)),
        }
    }

    /// Install an optional [`EventSink`] so sudden physical USB-C OTG unplug detected by the
    /// `-19` `usbfs` reaper emits [`USB_DAC_DISCONNECTED_EVENT`] (`"usb:dac-disconnected"`)
    /// to Kotlin in `< 1 ms`.
    pub fn set_event_sink(&self, sink: Option<Arc<dyn EventSink>>) {
        if let Ok(mut guard) = self.event_sink.write() {
            *guard = sink;
        }
    }

    /// Install an optional synchronous native disconnect callback `(vid, pid, errno)` invoked
    /// immediately when the `usbfs` reaper detects `ENODEV` / `ESHUTDOWN` / `EPROTO` / `EBADF` / `ENXIO`.
    pub fn set_disconnect_hook(&self, hook: Option<UsbHardwareDisconnectHook>) {
        if let Ok(mut guard) = self.disconnect_hook.write() {
            *guard = hook;
        }
    }

    /// Returns `true` if the most recent attached USB session terminated due to physical USB disconnect.
    pub fn is_hardware_disconnected(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .is_some_and(|dac| dac.hw_disconnected.load(Ordering::Acquire))
    }

    /// Linux `errno` (`ENODEV=19`, `ESHUTDOWN=108`, `EPROTO=71`, etc.) recorded by the reaper on unplug.
    pub fn last_disconnect_errno(&self) -> i32 {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .map(|dac| dac.disconnect_errno.load(Ordering::Acquire))
            .unwrap_or(0)
    }

    /// Attach an Android `UsbDeviceConnection.fileDescriptor` by duplicating it via `libc::dup`
    /// and reading its descriptors directly over Linux `usbfs` (`#[cfg(target_os = "android")]`).
    pub fn attach(
        &self,
        fd: i32,
        vid: u16,
        pid: u16,
        product_name: String,
    ) -> AppResult<UsbDacSessionInfo> {
        if fd < 0 {
            return Err(AppError::InvalidInput(format!(
                "无效的 USB 文件描述符 fd={fd}"
            )));
        }

        #[cfg(target_os = "android")]
        {
            let owned_guard = OwnedFdGuard::new(dup_owned_fd(fd)?);
            let raw_desc = android_usbfs::read_raw_descriptors(owned_guard.get())?;
            self.attach_with_descriptors_owned(
                owned_guard,
                true,
                vid,
                pid,
                product_name,
                &raw_desc,
            )
        }

        #[cfg(not(target_os = "android"))]
        {
            let _ = (fd, vid, pid, product_name);
            Err(AppError::AudioEngineUnavailable(
                "Linux usbfs 内核旁路 USB DAC 驱动仅在 Android ARM64 真机可用".to_string(),
            ))
        }
    }

    /// Attach a USB DAC using explicitly provided raw USB descriptors (used by Android `attach()`
    /// and portable unit tests on Windows/macOS/Linux).
    /// On Unix/Android, any non-negative `fd` is duplicated via `libc::dup(fd)` so closing the
    /// caller's descriptor never pulls the rug out from under the running USB thread.
    pub fn attach_with_descriptors(
        &self,
        fd: i32,
        vid: u16,
        pid: u16,
        product_name: String,
        raw_descriptors: &[u8],
    ) -> AppResult<UsbDacSessionInfo> {
        #[cfg(unix)]
        {
            let (owned_fd, owns_fd) = if fd >= 0 {
                (dup_owned_fd(fd)?, true)
            } else {
                (-1, false)
            };
            let owned_guard = OwnedFdGuard::new(owned_fd);
            self.attach_with_descriptors_owned(
                owned_guard,
                owns_fd,
                vid,
                pid,
                product_name,
                raw_descriptors,
            )
        }
        #[cfg(not(unix))]
        {
            self.attach_with_descriptors_inner(
                fd,
                false,
                vid,
                pid,
                product_name,
                raw_descriptors,
            )
        }
    }

    #[cfg(unix)]
    fn attach_with_descriptors_owned(
        &self,
        owned_guard: OwnedFdGuard,
        owns_fd: bool,
        vid: u16,
        pid: u16,
        product_name: String,
        raw_descriptors: &[u8],
    ) -> AppResult<UsbDacSessionInfo> {
        let info_res = self.attach_with_descriptors_inner(
            owned_guard.get(),
            owns_fd,
            vid,
            pid,
            product_name,
            raw_descriptors,
        );
        if info_res.is_ok() {
            // Ownership transferred into `AttachedUsbDac`.
            let _ = owned_guard.into_raw();
        }
        info_res
    }

    fn attach_with_descriptors_inner(
        &self,
        fd: i32,
        owns_fd: bool,
        vid: u16,
        pid: u16,
        product_name: String,
        raw_descriptors: &[u8],
    ) -> AppResult<UsbDacSessionInfo> {
        #[cfg(target_os = "android")]
        let active_cfg = if fd >= 0 {
            android_usbfs::query_active_configuration(fd)
        } else {
            None
        };
        #[cfg(not(target_os = "android"))]
        let active_cfg: Option<u8> = None;

        #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
        let mut topology = parse_uac_descriptors_for_config(raw_descriptors, active_cfg)?;

        #[cfg(target_os = "android")]
        if fd >= 0 {
            if let Some(kernel_hs) = android_usbfs::query_is_high_speed(fd) {
                topology.is_high_speed = kernel_hs;
            }
        }

        let playback_routes = resolve_uac2_playback_clock_routes(&topology, None);
        let mut clock_source_id = playback_routes
            .iter()
            .find(|r| r.is_programmable_freq)
            .or_else(|| playback_routes.first())
            .map(|r| r.clock_source_id)
            .or_else(|| {
                topology
                    .clock_sources
                    .iter()
                    .find(|c| c.is_programmable_freq)
                    .or_else(|| topology.clock_sources.first())
                    .map(|c| c.clock_id)
            });

        #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
        let mut claimed_interfaces = Vec::new();
        #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
        let mut kernel_bypass_active = false;

        #[cfg(target_os = "android")]
        if fd >= 0 {
            // Claim AudioControl interface ONLY when an AudioControl interface actually exists
            // (never claim interface 0 blindly if interface 0 is HID on a quirky composite device!).
            if topology.has_control_interface {
                android_usbfs::claim_interface(fd, topology.control_interface)?;
                claimed_interfaces.push(topology.control_interface);
            }

            // Claim ONLY playback AudioStreaming interfaces (leaving HID inline-remote buttons untouched).
            for &iface in &topology.streaming_interfaces {
                if !claimed_interfaces.contains(&iface) {
                    if let Err(err) = android_usbfs::claim_interface(fd, iface) {
                        for &claimed in &claimed_interfaces {
                            android_usbfs::release_interface(fd, claimed);
                        }
                        return Err(err);
                    }
                    claimed_interfaces.push(iface);
                }
            }
            kernel_bypass_active = true;

            // Unmute playback-path hardware FEATURE_UNITs (REDLINE #0: hardware mute register only,
            // zero volume attenuation, zero sample modification).
            for mut unmute_pkt in build_playback_feature_unit_unmute_packets(&topology) {
                let _ = android_usbfs::control_transfer(fd, &mut unmute_pkt, 300);
            }

            // Query hardware-supported UAC2 sample rates across ALL playback Clock Sources (`GET_RANGE`),
            // supporting dual-crystal (44.1k + 48k oscillator) DACs behind a `CLOCK_SELECTOR`.
            if topology.uac_version == UacVersion::Uac2 && topology.has_control_interface {
                let mut candidate_clock_ids: Vec<u8> = playback_routes
                    .iter()
                    .map(|r| r.clock_source_id)
                    .collect();
                if candidate_clock_ids.is_empty() {
                    candidate_clock_ids
                        .extend(topology.clock_sources.iter().map(|c| c.clock_id));
                }
                let mut union_rates = BTreeSet::new();
                for cid in candidate_clock_ids {
                    let mut range_pkt = build_uac2_get_sample_rate_range_ctrl(
                        topology.control_interface,
                        cid,
                        256,
                    );
                    match android_usbfs::control_transfer(fd, &mut range_pkt, 1000) {
                        Ok(got) if got >= 14 => {
                            let probed = parse_uac2_sample_rate_ranges(&range_pkt.data[..got]);
                            if !probed.is_empty() {
                                for &r in &probed {
                                    union_rates.insert(r);
                                }
                                if let Some(cs) = topology
                                    .clock_sources
                                    .iter_mut()
                                    .find(|c| c.clock_id == cid)
                                {
                                    cs.supported_sample_rates = probed;
                                }
                            }
                        }
                        Ok(got) => {
                            debug!("UAC2 GET_RANGE(clock={cid}) returned short response ({got} bytes)");
                        }
                        Err(err) => {
                            warn!(
                                "UAC2 GET_RANGE(clock={cid}) query failed (falling back to descriptor rates): {err}"
                            );
                        }
                    }
                }
                if !union_rates.is_empty() {
                    topology.supported_sample_rates = union_rates.into_iter().collect();
                    topology.max_sample_rate = topology
                        .supported_sample_rates
                        .iter()
                        .copied()
                        .max()
                        .unwrap_or(0);
                    topology.supports_dop = topology
                        .alt_settings
                        .iter()
                        .any(UacAltSetting::supports_dop)
                        && topology.supported_sample_rates.iter().any(|&r| r >= 176_400);
                    topology.supports_native_dsd = topology
                        .alt_settings
                        .iter()
                        .any(UacAltSetting::supports_native_dsd_4byte);
                }
            }
        }

        let default_rate = if topology.supported_sample_rates.contains(&44_100) {
            44_100
        } else {
            topology
                .supported_sample_rates
                .first()
                .copied()
                .unwrap_or(48_000)
        };
        let initial_target_bits = topology.max_bit_depth.max(24);
        let initial_alt = select_best_alt_setting_for_mode(
            &topology,
            default_rate,
            initial_target_bits,
            2,
            UsbStreamMode::Pcm,
        )
        .cloned();

        if topology.uac_version == UacVersion::Uac2 {
            let term_hint = initial_alt
                .as_ref()
                .and_then(|a| (a.terminal_link > 0).then_some(a.terminal_link));
            if let Some(route) = select_uac2_clock_route_for_rate(&topology, term_hint, default_rate)
            {
                clock_source_id = Some(route.clock_source_id);
            }
        }

        let initial_bits = initial_alt
            .as_ref()
            .map(|a| (a.subslot_bytes as u16).saturating_mul(8))
            .unwrap_or(24);
        let initial_ch = initial_alt.as_ref().map(|a| a.channels as u16).unwrap_or(2);
        let clean_name = if product_name.trim().is_empty() {
            format!("USB Audio DAC ({vid:04X}:{pid:04X})")
        } else {
            product_name
        };

        #[cfg(target_os = "android")]
        let hw_volume = if fd >= 0 {
            probe_android_hardware_volume(fd, &topology)
        } else {
            UsbHardwareVolumeState::default()
        };
        #[cfg(not(target_os = "android"))]
        let hw_volume = UsbHardwareVolumeState::default();

        let attached = AttachedUsbDac {
            fd,
            owns_fd,
            vid,
            pid,
            product_name: clean_name,
            topology,
            claimed_interfaces,
            active_alt: initial_alt,
            active_sample_rate: default_rate,
            active_source_bit_depth: initial_bits,
            active_source_channels: initial_ch,
            active_mode: UsbStreamMode::Pcm,
            active_clock_source_id: clock_source_id,
            hw_volume,
            kernel_bypass_active,
            streaming_active: false,
            #[cfg(test)]
            stream_start_count: 0,
            stop_flag: Arc::new(AtomicBool::new(false)),
            abort_flag: Arc::new(AtomicBool::new(false)),
            hw_disconnected: Arc::new(AtomicBool::new(false)),
            disconnect_errno: Arc::new(AtomicI32::new(0)),
            stream_thread: None,
            frames_written: Arc::new(AtomicU64::new(0)),
            underruns: Arc::new(AtomicU64::new(0)),
        };

        let info = attached.snapshot();
        // Cleanly tear down any previous session outside `self.state` mutex join if needed.
        let old_opt = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        if let Some(mut old) = old_opt {
            old.release_hardware_locked(false);
        }

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(attached);
            self.disconnected_pending.store(false, Ordering::Release);
            self.attached.store(true, Ordering::Release);
        }

        info!(
            "Attached USB DAC '{}' ({:04X}:{:04X}, {}, max {}Hz, DoP={}, NativeDSD={})",
            info.product_name,
            info.vid,
            info.pid,
            info.uac_version,
            info.supported_sample_rates.iter().copied().max().unwrap_or(0),
            info.supports_dop,
            info.supports_native_dsd
        );
        Ok(info)
    }

    fn detach_internal(&self, immediate_unplug_abort: bool) -> AppResult<UsbDacSessionInfo> {
        self.attached.store(false, Ordering::Release);
        self.disconnected_pending.store(false, Ordering::Release);
        let old_opt = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        if let Some(mut old) = old_opt {
            old.release_hardware_locked(immediate_unplug_abort);
        }
        Ok(UsbDacSessionInfo::default())
    }

    /// Detach the active USB DAC, flushing zero-DC anti-pop silence if streaming on live hardware,
    /// joining the worker thread, releasing claimed `usbfs` interfaces, and closing the dup'd `fd`.
    pub fn detach(&self) -> AppResult<UsbDacSessionInfo> {
        self.detach_internal(false)
    }

    /// Immediate physical-unplug detach skipping `set_interface(..., 0)` and anti-pop USB writes
    /// on already-removed OTG hardware so teardown completes in `< 1 ms`.
    pub fn detach_on_unplug(&self) -> AppResult<UsbDacSessionInfo> {
        self.detach_internal(true)
    }

    #[inline]
    pub fn is_attached(&self) -> bool {
        self.attached.load(Ordering::Acquire)
    }

    /// Returns `true` when an attached DAC is operating in kernel-bypass exclusive `usbfs` mode.
    pub fn is_exclusive_active(&self) -> bool {
        if !self.is_attached() {
            return false;
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .is_some_and(|d| d.kernel_bypass_active && !d.hw_disconnected.load(Ordering::Acquire))
    }

    /// Currently active [`UsbStreamMode`] (`Pcm` / `Dop` / `NativeDsd`).
    pub fn active_stream_mode(&self) -> UsbStreamMode {
        if !self.is_attached() {
            return UsbStreamMode::default();
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(|d| d.active_mode).unwrap_or_default()
    }

    pub fn status(&self) -> UsbDacSessionInfo {
        if !self.is_attached() && !self.disconnected_pending.load(Ordering::Acquire) {
            return UsbDacSessionInfo::default();
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .map(AttachedUsbDac::snapshot)
            .unwrap_or_default()
    }

    /// Supported wire bit depths (`16`, `24`, `32`) reflecting parsed `UacAltSetting` subslot widths.
    pub fn supported_bit_depths(&self) -> Vec<u16> {
        if !self.is_attached() {
            return Vec::new();
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .map(|dac| dac.topology.supported_bit_depths())
            .unwrap_or_default()
    }

    /// Currently configured source `(sample_rate, source_bit_depth, source_channels)` tuple, if attached.
    pub fn active_source_format(&self) -> Option<(u32, u16, u16)> {
        if !self.is_attached() {
            return None;
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(|dac| {
            (
                dac.active_sample_rate,
                dac.active_source_bit_depth,
                dac.active_source_channels,
            )
        })
    }

    fn stop_active_stream_and_reset_idle(&self, immediate_abort: bool) {
        let join_handle = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .as_mut()
                .and_then(|dac| dac.begin_stop_stream_locked(immediate_abort))
        };
        if let Some(handle) = join_handle {
            let _ = handle.join();
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(dac) = guard.as_mut() {
            dac.finish_reset_altsetting_zero_locked(immediate_abort);
        }
    }

    /// Select the optimal AltSetting and lock the hardware DAC clock (`44.1 kHz .. 768 kHz`).
    pub fn configure_stream(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        native_dsd: bool,
    ) -> AppResult<UsbDacSessionInfo> {
        let mode = if native_dsd {
            UsbStreamMode::NativeDsd
        } else {
            UsbStreamMode::Pcm
        };
        self.configure_stream_with_mode(sample_rate, bit_depth, channels, mode)
    }

    /// Select the optimal AltSetting, flush zero-DC anti-pop silence if previously streaming,
    /// reset `AltSetting 0`, lock the hardware clock, and activate the new [`UsbStreamMode`].
    pub fn configure_stream_with_mode(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        mode: UsbStreamMode,
    ) -> AppResult<UsbDacSessionInfo> {
        // 1. Drain zero-DC anti-pop silence in the outgoing format and return to AltSetting 0
        //    outside `self.state` lock before switching clock / alt-setting.
        self.stop_active_stream_and_reset_idle(false);

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dac = guard
            .as_mut()
            .ok_or_else(|| AppError::NotFound("当前未挂载外接 USB DAC".to_string()))?;

        if dac.hw_disconnected.load(Ordering::Acquire) {
            return Err(AppError::AudioEngineUnavailable(
                "外接 USB DAC 已物理断开".to_string(),
            ));
        }

        let alt = select_best_alt_setting_for_mode(
            &dac.topology,
            sample_rate,
            bit_depth,
            channels,
            mode,
        )
        .cloned()
        .ok_or_else(|| {
            AppError::AudioEngineUnavailable(format!(
                "外接 USB DAC 不支持所请求规格 ({sample_rate} Hz / {bit_depth}-bit / {channels}ch / mode={mode:?})"
            ))
        })?;

        let term_hint = (alt.terminal_link > 0).then_some(alt.terminal_link);
        let resolved_uac2_route = if dac.topology.uac_version == UacVersion::Uac2 {
            select_uac2_clock_route_for_rate(&dac.topology, term_hint, sample_rate)
        } else {
            None
        };
        if let Some(ref route) = resolved_uac2_route {
            dac.active_clock_source_id = Some(route.clock_source_id);
        }

        #[cfg(target_os = "android")]
        if dac.fd >= 0 {
            match dac.topology.uac_version {
                UacVersion::Uac2 => {
                    // Program UAC2 CLOCK_SELECTOR hops + CS_SAM_FREQ_CONTROL while AudioStreaming
                    // is gated in AltSetting 0 (prevents PLL unlock pops & `-EBUSY` STALLs on XMOS).
                    let mut deferred_clk_pkt: Option<UacControlPacket> = None;
                    if dac.topology.has_control_interface {
                        if let Some(ref route) = resolved_uac2_route {
                            if !route.selector_hops.is_empty() {
                                for &(sel_id, pin) in &route.selector_hops {
                                    let mut sel_pkt = build_uac2_set_clock_selector_ctrl(
                                        dac.topology.control_interface,
                                        sel_id,
                                        pin,
                                    );
                                    let _ =
                                        android_usbfs::control_transfer(dac.fd, &mut sel_pkt, 500);
                                }
                            } else {
                                for mut sel_pkt in build_uac2_clock_selector_packets(
                                    &dac.topology,
                                    route.clock_source_id,
                                ) {
                                    let _ =
                                        android_usbfs::control_transfer(dac.fd, &mut sel_pkt, 500);
                                }
                            }
                            if route.is_programmable_freq {
                                let mut clk_pkt = build_uac2_set_sample_rate_ctrl(
                                    dac.topology.control_interface,
                                    route.clock_source_id,
                                    sample_rate,
                                );
                                if android_usbfs::control_transfer(dac.fd, &mut clk_pkt, 1000)
                                    .is_err()
                                {
                                    // Quirky firmware requiring active AltSetting before clock lock:
                                    // retry once right after `set_interface`.
                                    deferred_clk_pkt = Some(clk_pkt);
                                }
                            }
                        } else if let Some(cid) = dac.active_clock_source_id {
                            for mut sel_pkt in
                                build_uac2_clock_selector_packets(&dac.topology, cid)
                            {
                                let _ =
                                    android_usbfs::control_transfer(dac.fd, &mut sel_pkt, 500);
                            }
                            let is_prog = dac
                                .topology
                                .clock_sources
                                .iter()
                                .find(|c| c.clock_id == cid)
                                .map(|c| c.is_programmable_freq)
                                .unwrap_or(true);
                            if is_prog {
                                let mut clk_pkt = build_uac2_set_sample_rate_ctrl(
                                    dac.topology.control_interface,
                                    cid,
                                    sample_rate,
                                );
                                if android_usbfs::control_transfer(dac.fd, &mut clk_pkt, 1000)
                                    .is_err()
                                {
                                    deferred_clk_pkt = Some(clk_pkt);
                                }
                            }
                        }
                    }

                    android_usbfs::set_interface(dac.fd, alt.interface_num, alt.alt_setting)?;
                    android_usbfs::clear_halt(dac.fd, alt.iso_out_endpoint);
                    if let Some(fb_ep) = alt.feedback_in_endpoint {
                        android_usbfs::clear_halt(dac.fd, fb_ep);
                    }
                    if let Some(mut retry_pkt) = deferred_clk_pkt {
                        android_usbfs::control_transfer(dac.fd, &mut retry_pkt, 1000)?;
                    }
                }
                UacVersion::Uac1 => {
                    // UAC1 endpoint `SAMPLING_FREQ_CONTROL` targets `alt.iso_out_endpoint`, which
                    // becomes active after `set_interface`. Classic fixed-rate R2R DACs with
                    // `EP_GENERAL.bmAttributes` bit 0 == 0 skip endpoint `SET_CUR` cleanly.
                    android_usbfs::set_interface(dac.fd, alt.interface_num, alt.alt_setting)?;
                    android_usbfs::clear_halt(dac.fd, alt.iso_out_endpoint);
                    if let Some(fb_ep) = alt.feedback_in_endpoint {
                        android_usbfs::clear_halt(dac.fd, fb_ep);
                    }
                    if alt.supports_ep_sample_rate_ctrl {
                        let mut ep_pkt =
                            build_uac1_set_sample_rate_ctrl(alt.iso_out_endpoint, sample_rate);
                        if let Err(err) =
                            android_usbfs::control_transfer(dac.fd, &mut ep_pkt, 1000)
                        {
                            let single_fixed_rate = alt.continuous_rate_range.is_none()
                                && alt.discrete_sample_rates.len() == 1
                                && alt.discrete_sample_rates[0] == sample_rate;
                            if single_fixed_rate {
                                warn!(
                                    "UAC1 fixed-rate endpoint 0x{:02X} rejected SET_CUR({sample_rate}Hz) ({err}); continuing with AltSetting #{}",
                                    alt.iso_out_endpoint, alt.alt_setting
                                );
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }
            }
        }

        dac.active_alt = Some(alt);
        dac.active_sample_rate = sample_rate;
        dac.active_source_bit_depth = bit_depth;
        dac.active_source_channels = channels.max(1);
        dac.active_mode = mode;
        Ok(dac.snapshot())
    }

    /// Configure the USB DAC and start asynchronous `USBDEVFS_SUBMITURB`/`REAPURB` ISO streaming
    /// on a dedicated `-19` urgent real-time thread pulling raw PCM/DoP/DSD bytes from `pull_pcm`.
    pub fn start_streaming<F>(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        native_dsd: bool,
        pull_pcm: F,
    ) -> AppResult<UsbDacSessionInfo>
    where
        F: FnMut(&mut [u8]) -> usize + Send + 'static,
    {
        let mode = if native_dsd {
            UsbStreamMode::NativeDsd
        } else {
            UsbStreamMode::Pcm
        };
        self.start_streaming_with_mode(sample_rate, bit_depth, channels, mode, pull_pcm)
    }

    /// Configure the USB DAC with explicit [`UsbStreamMode`] (`Pcm` / `Dop` / `NativeDsd`) and
    /// start asynchronous ISO streaming with format-aware underrun & anti-pop silence fill.
    pub fn start_streaming_with_mode<F>(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        mode: UsbStreamMode,
        pull_pcm: F,
    ) -> AppResult<UsbDacSessionInfo>
    where
        F: FnMut(&mut [u8]) -> usize + Send + 'static,
    {
        self.configure_stream_with_mode(sample_rate, bit_depth, channels, mode)?;

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dac = guard
            .as_mut()
            .ok_or_else(|| AppError::NotFound("当前未挂载外接 USB DAC".to_string()))?;
        let alt = dac
            .active_alt
            .clone()
            .ok_or_else(|| AppError::AudioEngineUnavailable("USB 音频流接口未就绪".to_string()))?;

        if mode.is_native_dsd() && alt.subslot_bytes != 4 {
            return Err(AppError::AudioEngineUnavailable(format!(
                "Native DSD UAC32 需要 4 字节子槽位 (32-bit)，当前 USB 描述符子槽位为 {} 字节",
                alt.subslot_bytes
            )));
        }

        let pacer = IsoPacer::new(
            sample_rate,
            alt.channels as u16,
            alt.subslot_bytes,
            dac.topology.is_high_speed,
            alt.interval,
            alt.effective_max_packet_bytes(),
        )?;

        let src_channels = channels.max(1);
        let src_subslot_bytes = if mode.is_native_dsd() {
            4u8
        } else {
            bit_depth_to_subslot_bytes(bit_depth)
        };
        let wire_channels = (alt.channels as u16).max(1);
        let wire_subslot_bytes = alt.subslot_bytes.max(1);
        let repacker = SubslotScratchRepacker::new_with_mode(
            pacer.max_urb_frames(ISO_PACKETS_PER_URB),
            src_channels,
            src_subslot_bytes,
            wire_channels,
            wire_subslot_bytes,
            mode,
        );

        dac.active_source_bit_depth = bit_depth;
        dac.active_source_channels = src_channels;
        dac.active_mode = mode;
        dac.stop_flag = Arc::new(AtomicBool::new(false));
        dac.abort_flag = Arc::new(AtomicBool::new(false));
        dac.frames_written.store(0, Ordering::Relaxed);
        dac.underruns.store(0, Ordering::Relaxed);

        #[cfg(target_os = "android")]
        if dac.fd >= 0 {
            let fd = dac.fd;
            let vid = dac.vid;
            let pid = dac.pid;
            let prod_name = dac.product_name.clone();
            let ep = alt.iso_out_endpoint;
            let feedback_ep = alt.feedback_in_endpoint;
            let feedback_max_pkt = alt.feedback_max_packet_size;
            let is_high_speed = dac.topology.is_high_speed;
            let stop = Arc::clone(&dac.stop_flag);
            let abort = Arc::clone(&dac.abort_flag);
            let hw_disc = Arc::clone(&dac.hw_disconnected);
            let disc_errno = Arc::clone(&dac.disconnect_errno);
            let frames = Arc::clone(&dac.frames_written);
            let underruns = Arc::clone(&dac.underruns);
            let attached_arc = Arc::clone(&self.attached);
            let disc_pending_arc = Arc::clone(&self.disconnected_pending);
            let state_arc = Arc::clone(&self.state);
            let sink_arc = Arc::clone(&self.event_sink);
            let hook_arc = Arc::clone(&self.disconnect_hook);

            let handle = thread::Builder::new()
                .name("hires-uac2-iso".to_string())
                .spawn(move || {
                    elevate_usb_iso_thread_priority();
                    if let Some(errno) = android_usbfs::run_iso_stream_loop(
                        fd,
                        ep,
                        feedback_ep,
                        feedback_max_pkt,
                        is_high_speed,
                        pacer,
                        repacker,
                        stop,
                        abort,
                        frames,
                        underruns,
                        pull_pcm,
                    ) {
                        disc_errno.store(errno, Ordering::Release);
                        hw_disc.store(true, Ordering::Release);
                        handle_reaper_hardware_disconnect(
                            &attached_arc,
                            &disc_pending_arc,
                            &state_arc,
                            &sink_arc,
                            &hook_arc,
                            fd,
                            vid,
                            pid,
                            &prod_name,
                            errno,
                        );
                    }
                })
                .map_err(|e| AppError::Internal(format!("无法启动 USB ISO 音频线程: {e}")))?;
            dac.stream_thread = Some(handle);
        } else {
            let _ = (pacer, repacker, pull_pcm);
        }

        #[cfg(not(target_os = "android"))]
        {
            let _ = (pacer, repacker, pull_pcm);
        }

        dac.streaming_active = true;
        #[cfg(test)]
        {
            dac.stream_start_count = dac.stream_start_count.saturating_add(1);
        }

        Ok(dac.snapshot())
    }

    /// Synchronize the external USB DAC's active isochronous stream state with playback state.
    ///
    /// - Returns `Ok(())` immediately with zero lock contention when no USB DAC is attached.
    /// - Stops streaming cleanly (flushing zero-DC anti-pop silence) when `!active || sample_rate == 0`.
    /// - Returns `Ok(())` without restarting when already streaming with the exact same
    ///   `(sample_rate, bit_depth, channels, mode)` tuple.
    /// - Otherwise invokes [`Self::start_streaming_with_mode`] so switching between `Pcm` / `Dop` /
    ///   `NativeDsd` at the same carrier rate (e.g. `176.4k PCM` <-> `176.4k DoP`) always triggers
    ///   a clean zero-DC anti-pop drain + USB alt-setting & stream reconfigure.
    pub fn sync_active_stream<F>(
        &self,
        active: bool,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        mode: UsbStreamMode,
        pull_fn: F,
    ) -> AppResult<()>
    where
        F: Fn(&mut [u8]) -> usize + Send + Sync + 'static,
    {
        if !self.is_attached() {
            return Ok(());
        }
        if !active || sample_rate == 0 {
            self.stop_streaming();
            return Ok(());
        }

        let norm_channels = channels.max(1);
        let already_matching = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                None => return Ok(()),
                Some(dac) => {
                    dac.is_streaming()
                        && dac.active_sample_rate == sample_rate
                        && dac.active_source_bit_depth == bit_depth
                        && dac.active_source_channels == norm_channels
                        && dac.active_mode == mode
                }
            }
        };

        if already_matching {
            return Ok(());
        }

        self.start_streaming_with_mode(sample_rate, bit_depth, norm_channels, mode, pull_fn)?;
        Ok(())
    }

    pub fn stop_streaming(&self) {
        if !self.is_attached() {
            return;
        }
        self.stop_active_stream_and_reset_idle(false);
    }

    fn emit_hw_volume_changed(&self, state: &UsbHardwareVolumeState) {
        if let Ok(sink_guard) = self.event_sink.read() {
            if let Some(ref sink) = *sink_guard {
                if let Ok(payload) = serde_json::to_string(state) {
                    sink.emit_json(USB_HW_VOLUME_CHANGED_EVENT, &payload);
                }
            }
        }
    }

    /// Return the current external USB DAC hardware register volume snapshot.
    pub fn hardware_volume_state(&self) -> UsbHardwareVolumeState {
        if !self.is_attached() {
            return UsbHardwareVolumeState::default();
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .as_ref()
            .filter(|d| !d.hw_disconnected.load(Ordering::Acquire))
            .map(|d| d.hw_volume.clone())
            .unwrap_or_default()
    }

    /// Mark whether the first-plug high-sensitivity IEM hearing guard clamped hardware volume.
    pub fn mark_safety_clamped_on_attach(&self, clamped: bool) -> UsbHardwareVolumeState {
        let state_snapshot = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(dac) = guard.as_mut() {
                dac.hw_volume.safety_clamped_on_attach = clamped;
                dac.hw_volume.clone()
            } else {
                UsbHardwareVolumeState::default()
            }
        };
        if state_snapshot.supported {
            self.emit_hw_volume_changed(&state_snapshot);
        }
        state_snapshot
    }

    /// Write a hardware register volume value in `1/256 dB` to the DAC's `FEATURE_UNIT` over EP0.
    ///
    /// REDLINE #0: Dispatches strictly USB `FEATURE_UNIT` `SET_CUR` control requests to the
    /// external DAC's analog/hardware attenuator register; NEVER modifies PCM/DoP/DSD sample bytes
    /// and never interrupts running isochronous URBs.
    pub fn set_hardware_volume_raw(&self, target_raw: i16) -> AppResult<UsbHardwareVolumeState> {
        let updated = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let dac = guard
                .as_mut()
                .ok_or_else(|| AppError::NotFound("当前未挂载外接 USB DAC".to_string()))?;
            if dac.hw_disconnected.load(Ordering::Acquire) {
                return Err(AppError::AudioEngineUnavailable(
                    "外接 USB DAC 已物理断开".to_string(),
                ));
            }
            if !dac.hw_volume.supported || dac.hw_volume.channels.is_empty() {
                return Err(AppError::AudioEngineUnavailable(
                    "当前外接 USB 设备不支持硬件音量寄存器（固定 0.0 dB 输出）".to_string(),
                ));
            }

            let snapped = snap_uac_volume_raw(target_raw, dac.hw_volume.range());
            #[allow(unused_mut)]
            let mut unmuted_ok = true;
            let mute_channels = if dac.hw_volume.muted && dac.hw_volume.mute_supported {
                resolve_playback_mute_channels(&dac.topology, &dac.hw_volume.channels)
            } else {
                Vec::new()
            };
            #[cfg(target_os = "android")]
            if dac.fd >= 0 {
                let ctrl_iface = dac.topology.control_interface;
                let unit_id = dac.hw_volume.unit_id;
                for &ch in &dac.hw_volume.channels {
                    let mut pkt =
                        build_uac_feature_unit_volume_ctrl(ctrl_iface, unit_id, ch, snapped);
                    android_usbfs::control_transfer(dac.fd, &mut pkt, 400)?;
                }
                if dac.hw_volume.muted && dac.hw_volume.mute_supported {
                    for &ch in &mute_channels {
                        let mut unmute_pkt =
                            build_uac_feature_unit_mute_ctrl(ctrl_iface, unit_id, ch, false);
                        if android_usbfs::control_transfer(dac.fd, &mut unmute_pkt, 300).is_err() {
                            unmuted_ok = false;
                        }
                    }
                }
            }
            let _ = &mute_channels;

            dac.hw_volume.current_raw = snapped;
            dac.hw_volume.current_db = uac_raw_to_db(snapped);
            if dac.hw_volume.muted && dac.hw_volume.mute_supported && unmuted_ok {
                dac.hw_volume.muted = false;
            }
            dac.hw_volume.clone()
        };

        self.emit_hw_volume_changed(&updated);
        Ok(updated)
    }

    /// Write a hardware register volume value in dB (snapped to the DAC's hardware range/step).
    pub fn set_hardware_volume_db(&self, target_db: f32) -> AppResult<UsbHardwareVolumeState> {
        self.set_hardware_volume_raw(db_to_uac_raw(target_db))
    }

    /// Adjust the external USB DAC hardware register volume by `delta_steps` (e.g. `+1` / `-1`
    /// from physical DAP volume buttons), defaulting to `max(1.5 dB, hardware_step_db)` per press.
    pub fn step_hardware_volume(
        &self,
        delta_steps: i32,
        step_db_override: Option<f32>,
    ) -> AppResult<UsbHardwareVolumeState> {
        let cur = self.hardware_volume_state();
        if !cur.supported {
            return Err(AppError::AudioEngineUnavailable(
                "当前外接 USB 设备不支持硬件音量寄存器（固定 0.0 dB 输出）".to_string(),
            ));
        }
        if delta_steps == 0 {
            return Ok(cur);
        }
        let hw_step_db = (cur.res_raw.max(1) as f32) / 256.0;
        let effective_step_db = step_db_override
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| hw_step_db.max(1.5));
        let delta_raw = ((effective_step_db * 256.0).round() as i32)
            .max(cur.res_raw.max(1) as i32)
            .saturating_mul(delta_steps);
        let candidate = (cur.current_raw as i32)
            .saturating_add(delta_raw)
            .clamp(cur.min_raw as i32, cur.max_raw as i32) as i16;
        let mut next_raw = snap_uac_volume_raw(candidate, cur.range());
        // Ensure a non-zero press moves by at least 1 hardware quantum unless already at range limit.
        if next_raw == cur.current_raw {
            let q = cur.res_raw.max(1) as i32;
            let nudged = if delta_steps > 0 {
                (cur.current_raw as i32).saturating_add(q)
            } else {
                (cur.current_raw as i32).saturating_sub(q)
            };
            next_raw = snap_uac_volume_raw(
                nudged.clamp(cur.min_raw as i32, cur.max_raw as i32) as i16,
                cur.range(),
            );
        }
        self.set_hardware_volume_raw(next_raw)
    }

    /// Toggle hardware `FU_MUTE_CONTROL` on the external USB DAC's `FEATURE_UNIT`.
    pub fn set_hardware_mute(&self, muted: bool) -> AppResult<UsbHardwareVolumeState> {
        let updated = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let dac = guard
                .as_mut()
                .ok_or_else(|| AppError::NotFound("当前未挂载外接 USB DAC".to_string()))?;
            if dac.hw_disconnected.load(Ordering::Acquire) {
                return Err(AppError::AudioEngineUnavailable(
                    "外接 USB DAC 已物理断开".to_string(),
                ));
            }
            if !dac.hw_volume.mute_supported {
                return Err(AppError::AudioEngineUnavailable(
                    "当前外接 USB 设备不支持硬件静音寄存器".to_string(),
                ));
            }
            let mute_channels =
                resolve_playback_mute_channels(&dac.topology, &dac.hw_volume.channels);
            #[cfg(target_os = "android")]
            if dac.fd >= 0 {
                let ctrl_iface = dac.topology.control_interface;
                let unit_id = dac.hw_volume.unit_id;
                for &ch in &mute_channels {
                    let mut pkt =
                        build_uac_feature_unit_mute_ctrl(ctrl_iface, unit_id, ch, muted);
                    android_usbfs::control_transfer(dac.fd, &mut pkt, 400)?;
                }
            }
            let _ = mute_channels;
            dac.hw_volume.muted = muted;
            dac.hw_volume.clone()
        };
        self.emit_hw_volume_changed(&updated);
        Ok(updated)
    }

    /// Inject a deterministic hardware `FEATURE_UNIT` volume range in offline unit tests
    /// (where no real Android USB `fd` exists to answer `GET_RANGE` / `GET_CUR`).
    #[cfg(test)]
    pub fn configure_mock_hw_volume_for_test(
        &self,
        range: UacHardwareVolumeRange,
        initial_raw: i16,
        mute_supported: bool,
    ) -> AppResult<UsbHardwareVolumeState> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dac = guard
            .as_mut()
            .ok_or_else(|| AppError::NotFound("当前未挂载外接 USB DAC".to_string()))?;
        let fu = resolve_playback_volume_feature_unit(&dac.topology).ok_or_else(|| {
            AppError::AudioEngineUnavailable("描述符中无播放通路 FEATURE_UNIT".to_string())
        })?;
        let channels = fu.volume_channels();
        let state = UsbHardwareVolumeState::from_range(
            fu.unit_id,
            channels,
            mute_supported && fu.supports_mute(),
            range,
            initial_raw,
        );
        dac.hw_volume = state.clone();
        Ok(state)
    }

    /// Record a native USB hardware disconnect (`ENODEV` / `ESHUTDOWN` / `EPROTO` / `EBADF` / `ENXIO`),
    /// releasing any dup'd `usbfs` descriptor safely and firing the registered disconnect hook & event.
    pub fn notify_hardware_disconnect(&self, errno: i32) {
        let meta = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .as_ref()
                .map(|d| (d.fd, d.vid, d.pid, d.product_name.clone()))
        };
        if let Some((fd, vid, pid, name)) = meta {
            handle_reaper_hardware_disconnect(
                &self.attached,
                &self.disconnected_pending,
                &self.state,
                &self.event_sink,
                &self.disconnect_hook,
                fd,
                vid,
                pid,
                &name,
                errno,
            );
        }
    }
}

impl ExternalUsbTransport for Uac2Driver {
    fn is_attached(&self) -> bool {
        Uac2Driver::is_attached(self)
    }

    fn is_exclusive_active(&self) -> bool {
        Uac2Driver::is_exclusive_active(self)
    }

    fn session_info(&self) -> UsbDacSessionInfo {
        Uac2Driver::status(self)
    }

    fn reconfigure_stream(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        native_dsd: bool,
    ) -> AppResult<UsbDacSessionInfo> {
        Uac2Driver::configure_stream(self, sample_rate, bit_depth, channels, native_dsd)
    }

    fn reconfigure_stream_with_mode(
        &self,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        mode: UsbStreamMode,
    ) -> AppResult<UsbDacSessionInfo> {
        Uac2Driver::configure_stream_with_mode(self, sample_rate, bit_depth, channels, mode)
    }

    fn stop_and_drain(&self) {
        Uac2Driver::stop_streaming(self);
    }
}

impl Drop for Uac2Driver {
    fn drop(&mut self) {
        let _ = self.detach_internal(true);
    }
}

// ============================================================================
// Comprehensive Unit Tests (Runnable on Windows / Linux / macOS / Android)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a realistic UAC2 High-Speed audiophile DAC descriptor (24/32-bit PCM + Native DSD).
    fn build_sample_uac2_descriptors() -> Vec<u8> {
        let mut d = Vec::new();
        // Device descriptor (18 bytes, USB 2.00 High Speed)
        d.extend_from_slice(&[
            18, USB_DT_DEVICE, 0x00, 0x02, 0xEF, 0x02, 0x01, 64, 0x72, 0x29, 0x01, 0x00, 0x00,
            0x01, 1, 2, 3, 1,
        ]);
        // Configuration descriptor (9 bytes)
        d.extend_from_slice(&[9, USB_DT_CONFIG, 0, 0, 2, 1, 0, 0x80, 250]);
        // Interface 0: AudioControl UAC2
        d.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            0,
            0,
            0,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOCONTROL,
            UAC_PROTOCOL_V2,
            0,
        ]);
        // CS_INTERFACE: Clock Source (id = 41, internal programmable, rw freq control = 0x03)
        d.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SOURCE, 41, 0x03, 0x03, 0, 0]);
        // CS_INTERFACE: Clock Selector (id = 40, 1 pin -> clock 41)
        d.extend_from_slice(&[7, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SELECTOR, 40, 1, 41, 0x03]);
        // Interface 1 Alt 0: AudioStreaming idle
        d.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            1,
            0,
            0,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2,
            0,
        ]);
        // Interface 1 Alt 1: 32-bit PCM (DoP-capable), 2ch, Async ISO OUT EP 0x01 + Feedback IN 0x81
        d.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            1,
            1,
            2,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2,
            0,
        ]);
        d.extend_from_slice(&[
            16,
            USB_DT_CS_INTERFACE,
            UAC_AS_GENERAL,
            1,
            0,
            1, // Format Type I
            0x01,
            0x00,
            0x00,
            0x00, // PCM
            2,    // 2 channels
            0x03,
            0x00,
            0x00,
            0x00,
            0,
        ]);
        d.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, 1, 4, 32]);
        // ISO OUT EP 0x01, Async (0x05 = ISO|Async), maxPacketSize = 776 bytes
        d.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);
        // ISO IN Feedback EP 0x81 (0x11 = ISO|NoSync|Feedback)
        d.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x81, 0x11, 4, 0, 4]);

        // Interface 1 Alt 2: Native DSD RAW_DATA (32-bit subslot, 2ch)
        d.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            1,
            2,
            2,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2,
            0,
        ]);
        d.extend_from_slice(&[
            16,
            USB_DT_CS_INTERFACE,
            UAC_AS_GENERAL,
            1,
            0,
            1,
            0x00,
            0x00,
            0x00,
            0x80, // RAW_DATA Native DSD
            2,
            0x03,
            0x00,
            0x00,
            0x00,
            0,
        ]);
        d.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, 1, 4, 32]);
        d.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);
        d.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x81, 0x11, 4, 0, 4]);
        d
    }

    #[test]
    fn test_parse_uac2_descriptors_and_select_alt_settings() {
        let raw = build_sample_uac2_descriptors();
        let topo = parse_uac_descriptors(&raw).unwrap();

        assert_eq!(topo.uac_version, UacVersion::Uac2);
        assert!(topo.is_high_speed);
        assert_eq!(topo.control_interface, 0);
        assert_eq!(topo.streaming_interfaces, vec![1]);
        assert_eq!(topo.clock_sources.len(), 1);
        assert_eq!(topo.clock_sources[0].clock_id, 41);
        assert!(topo.clock_sources[0].is_programmable_freq);
        assert_eq!(topo.alt_settings.len(), 2);
        assert!(topo.supports_dop);
        assert!(topo.supports_native_dsd);
        assert_eq!(topo.max_bit_depth, 32);

        let pcm_alt = select_best_alt_setting(&topo, 384_000, 24, 2, false).unwrap();
        assert_eq!(pcm_alt.alt_setting, 1);
        assert_eq!(pcm_alt.format, UacStreamFormat::Pcm);
        assert_eq!(pcm_alt.sync_type, UacSyncType::Asynchronous);
        assert_eq!(pcm_alt.iso_out_endpoint, 0x01);
        assert_eq!(pcm_alt.feedback_in_endpoint, Some(0x81));

        let dsd_alt = select_best_alt_setting(&topo, 352_800, 32, 2, true).unwrap();
        assert_eq!(dsd_alt.alt_setting, 2);
        assert_eq!(dsd_alt.format, UacStreamFormat::NativeDsdRaw);
    }

    #[test]
    fn test_uac2_get_range_and_set_cur_packets_up_to_768khz() {
        // Two subranges: discrete 44.1k..384k + discrete 705.6k + 768k
        let mut range_buf = Vec::new();
        range_buf.extend_from_slice(&3u16.to_le_bytes());
        for &(min_r, max_r, res) in &[
            (44_100u32, 384_000u32, 0u32),
            (705_600u32, 705_600u32, 0u32),
            (768_000u32, 768_000u32, 0u32),
        ] {
            range_buf.extend_from_slice(&min_r.to_le_bytes());
            range_buf.extend_from_slice(&max_r.to_le_bytes());
            range_buf.extend_from_slice(&res.to_le_bytes());
        }

        let rates = parse_uac2_sample_rate_ranges(&range_buf);
        assert_eq!(rates, AUDIOPHILE_SAMPLE_RATES.to_vec());

        let pkt = build_uac2_set_sample_rate_ctrl(0, 41, 768_000);
        assert_eq!(pkt.bm_request_type, 0x21);
        assert_eq!(pkt.b_request, 0x01);
        assert_eq!(pkt.w_value, 0x0100);
        assert_eq!(pkt.w_index, 41 << 8);
        assert_eq!(pkt.data, 768_000u32.to_le_bytes().to_vec());

        let uac1_pkt = build_uac1_set_sample_rate_ctrl(0x01, 96_000);
        assert_eq!(uac1_pkt.bm_request_type, 0x22);
        assert_eq!(uac1_pkt.w_index, 0x0001);
        assert_eq!(uac1_pkt.data, vec![0x00, 0x77, 0x01]);
    }

    #[test]
    fn test_iso_pacer_exact_44100_and_768000_rates_without_drift() {
        // 44,100 Hz over High-Speed 8,000 microframes/sec -> sum over 8000 packets == EXACTLY 44,100 frames
        let mut pacer_44k = IsoPacer::new(44_100, 2, 4, true, 1, 512).unwrap();
        let total_frames_44k: usize = (0..8_000).map(|_| pacer_44k.next_packet_frames()).sum();
        assert_eq!(total_frames_44k, 44_100);

        // 768,000 Hz over High-Speed 8,000 microframes/sec -> 96 frames/microframe * 8 bytes = 768 bytes
        let mut pacer_768k = IsoPacer::new(768_000, 2, 4, true, 1, 776).unwrap();
        assert_eq!(pacer_768k.next_packet_bytes(), 768);
        let total_frames_768k: usize = (0..8_000).map(|_| pacer_768k.next_packet_frames()).sum();
        assert_eq!(total_frames_768k, 768_000);
    }

    #[test]
    fn test_uac2_driver_attach_configure_detach_lifecycle() {
        let driver = Uac2Driver::new();
        assert!(!driver.is_attached());

        let raw = build_sample_uac2_descriptors();
        let info = driver
            .attach_with_descriptors(-1, 0x2972, 0x0001, "Reference USB DAC".to_string(), &raw)
            .unwrap();
        assert!(info.connected);
        assert_eq!(info.uac_version, "UAC 2.0");
        assert!(info.supports_dop);
        assert!(info.supports_native_dsd);

        let cfg = driver.configure_stream(384_000, 32, 2, false).unwrap();
        assert_eq!(cfg.active_sample_rate, 384_000);
        assert_eq!(cfg.active_alt_setting, 1);

        let dsd_cfg = driver.configure_stream(352_800, 32, 2, true).unwrap();
        assert_eq!(dsd_cfg.active_alt_setting, 2);

        let detached = driver.detach().unwrap();
        assert!(!detached.connected);
        assert!(!driver.is_attached());
    }

    #[test]
    fn test_usbfs_abi_struct_sizes_on_64bit() {
        if size_of::<*mut c_void>() == 8 {
            assert_eq!(size_of::<UsbdevfsCtrlTransfer>(), 24);
            assert_eq!(size_of::<UsbdevfsSetInterface>(), 8);
            assert_eq!(size_of::<UsbdevfsIoctl>(), 16);
            assert_eq!(size_of::<UsbdevfsIsoPacketDesc>(), 12);
            assert_eq!(size_of::<UsbdevfsUrb>(), 56);
        }
    }

    #[test]
    fn test_lossless_subslot_repacking_16_to_32_and_2_to_3_bit_exact() {
        assert_eq!(bit_depth_to_subslot_bytes(16), 2);
        assert_eq!(bit_depth_to_subslot_bytes(24), 3);
        assert_eq!(bit_depth_to_subslot_bytes(32), 4);

        // 1. 16-bit -> 32-bit (`2 -> 4`): [b0, b1] -> [0x00, 0x00, b0, b1] (exact `<< 16`)
        let samples_i16: [i16; 4] = [0x7FFF, -0x8000, 0x1234, -1];
        let mut src_16 = Vec::with_capacity(8);
        for s in samples_i16 {
            src_16.extend_from_slice(&s.to_le_bytes());
        }
        let mut dst_32 = [0xEEu8; 16];
        let written_32 = repack_pcm_subslots(&src_16, &mut dst_32, 2, 4);
        assert_eq!(written_32, 16);
        assert_eq!(
            dst_32,
            [
                0x00, 0x00, 0xFF, 0x7F, // +0x7FFF << 16
                0x00, 0x00, 0x00, 0x80, // -0x8000 << 16
                0x00, 0x00, 0x34, 0x12, //  0x1234 << 16
                0x00, 0x00, 0xFF, 0xFF, //      -1 << 16
            ]
        );
        for (idx, &orig) in samples_i16.iter().enumerate() {
            let off = idx * 4;
            let unpacked = i32::from_le_bytes([
                dst_32[off],
                dst_32[off + 1],
                dst_32[off + 2],
                dst_32[off + 3],
            ]);
            assert_eq!(unpacked, (orig as i32) << 16);
        }

        // 2. 16-bit -> 24-bit (`2 -> 3`): [b0, b1] -> [0x00, b0, b1] (exact `<< 8`)
        let mut dst_24 = [0xEEu8; 12];
        let written_24 = repack_pcm_subslots(&src_16, &mut dst_24, 2, 3);
        assert_eq!(written_24, 12);
        assert_eq!(
            dst_24,
            [
                0x00, 0xFF, 0x7F, // +0x7FFF << 8
                0x00, 0x00, 0x80, // -0x8000 << 8
                0x00, 0x34, 0x12, //  0x1234 << 8
                0x00, 0xFF, 0xFF, //      -1 << 8
            ]
        );

        // 3. Narrowing `4 -> 3` and `3 -> 2` recovers top MSB bytes bit-for-bit
        let mut narrowed_24 = [0u8; 12];
        assert_eq!(repack_pcm_subslots(&dst_32, &mut narrowed_24, 4, 3), 12);
        assert_eq!(narrowed_24, dst_24);

        let mut narrowed_16 = [0u8; 8];
        assert_eq!(repack_pcm_subslots(&dst_24, &mut narrowed_16, 3, 2), 8);
        assert_eq!(narrowed_16.as_slice(), src_16.as_slice());

        let mut narrowed_32_to_16 = [0u8; 8];
        assert_eq!(
            repack_pcm_subslots(&dst_32, &mut narrowed_32_to_16, 4, 2),
            8
        );
        assert_eq!(narrowed_32_to_16.as_slice(), src_16.as_slice());
    }

    #[test]
    fn test_lossless_subslot_repacking_24bit_dop_0x05_0xfa_to_32bit_uac2() {
        // 2 stereo frames of 24-bit packed DoP v1.1 (`[dsd_lsb, dsd_msb, marker]`):
        // Frame 0 (even -> 0x05): L = [0x69, 0x96, 0x05], R = [0xAA, 0x55, 0x05]
        // Frame 1 (odd  -> 0xFA): L = [0x12, 0x34, 0xFA], R = [0xFE, 0xDC, 0xFA]
        let dop24_src: [u8; 12] = [
            0x69, 0x96, 0x05, 0xAA, 0x55, 0x05, // Frame 0 (0x05)
            0x12, 0x34, 0xFA, 0xFE, 0xDC, 0xFA, // Frame 1 (0xFA)
        ];
        let expected_dop32: [u8; 16] = [
            0x00, 0x69, 0x96, 0x05, // Frame 0 L: DoP marker 0x05 preserved in MSB byte[3]
            0x00, 0xAA, 0x55, 0x05, // Frame 0 R: DoP marker 0x05 preserved in MSB byte[3]
            0x00, 0x12, 0x34, 0xFA, // Frame 1 L: DoP marker 0xFA preserved in MSB byte[3]
            0x00, 0xFE, 0xDC, 0xFA, // Frame 1 R: DoP marker 0xFA preserved in MSB byte[3]
        ];

        let mut direct_wire = [0xFFu8; 16];
        let n = repack_pcm_subslots(&dop24_src, &mut direct_wire, 3, 4);
        assert_eq!(n, 16);
        assert_eq!(direct_wire, expected_dop32);

        // Verify zero-allocation SubslotScratchRepacker across full pull & partial underrun pull
        let mut repacker = SubslotScratchRepacker::new(64, 2, 3, 2, 4);
        assert!(!repacker.is_passthrough());
        let initial_cap = repacker.scratch_capacity();
        assert!(initial_cap >= 64 * 2 * 3);

        let mut urb_wire = [0xCCu8; 16];
        let mut cursor = 0usize;
        let (written, underrun) = repacker.pull_and_fill_wire(&mut urb_wire, 2, &mut |out| {
            let take = out.len().min(dop24_src.len() - cursor);
            out[..take].copy_from_slice(&dop24_src[cursor..cursor + take]);
            cursor += take;
            take
        });
        assert_eq!(written, 16);
        assert!(!underrun);
        assert_eq!(urb_wire, expected_dop32);
        assert_eq!(
            repacker.scratch_capacity(),
            initial_cap,
            "scratch buffer must never reallocate during steady-state ISO repacking"
        );

        // Partial pull (1 frame supplied when 2 requested) -> marks underrun and zero-fills tail
        let mut underrun_wire = [0xAAu8; 16];
        let (w2, u2) = repacker.pull_and_fill_wire(&mut underrun_wire, 2, &mut |out| {
            out[..6].copy_from_slice(&dop24_src[..6]);
            6
        });
        assert_eq!(w2, 16);
        assert!(u2);
        assert_eq!(&underrun_wire[..8], &expected_dop32[..8]);
        assert_eq!(&underrun_wire[8..16], &[0u8; 8]);
    }

    #[test]
    fn test_uac2_16_16_and_uac1_10_14_async_feedback_parsing_clamping_and_pacing() {
        // 1. UAC2 High-Speed 4-byte `16.16` feedback for 44,100 Hz @ 8,000 microframes/sec
        // Nominal = 44,100 / 8,000 = 5.5125 samples/microframe -> Q16.16 = (5 << 16) | 0x8333 = 361,267
        let nominal_44k_hs_pkt = 0x0005_8333u32.to_le_bytes();
        let decoded = decode_uac_feedback_fixed_point(&nominal_44k_hs_pkt).unwrap();
        assert!((decoded - 5.5125).abs() < 1e-4);

        let rate_nom =
            parse_and_clamp_uac_feedback_rate(&nominal_44k_hs_pkt, 44_100, 8_000).unwrap();
        assert!((rate_nom - 5.5125).abs() < 1e-4);

        // Slight +0.5% real DAC master crystal offset (5.5125 * 1.005 = 5.5400625 -> Q16.16 = 363,074)
        let drift_plus_half_pct_q16 = 363_074u32;
        let drift_pkt = drift_plus_half_pct_q16.to_le_bytes();
        let clamped_q16 =
            parse_and_clamp_uac_feedback_q16_16(&drift_pkt, 44_100, 8_000).unwrap();
        assert_eq!(
            clamped_q16, drift_plus_half_pct_q16,
            "within ±2% crystal offset must pass through unclamped"
        );

        // Bogus +35% spike (7.5 samples/microframe -> 0x0007_8000) -> clamped to +2% (5.5125 * 1.02 = 5.62275)
        let bogus_hi_pkt = 0x0007_8000u32.to_le_bytes();
        let clamped_hi =
            parse_and_clamp_uac_feedback_rate(&bogus_hi_pkt, 44_100, 8_000).unwrap();
        assert!(
            (clamped_hi - 5.5125 * 1.02).abs() < 1e-4,
            "bogus high feedback {clamped_hi} must clamp to +2% (5.62275)"
        );

        // Bogus -40% dip (3.25 samples/microframe -> 0x0003_4000) -> clamped to -2% (5.5125 * 0.98 = 5.40225)
        let bogus_lo_pkt = 0x0003_4000u32.to_le_bytes();
        let clamped_lo =
            parse_and_clamp_uac_feedback_rate(&bogus_lo_pkt, 44_100, 8_000).unwrap();
        assert!(
            (clamped_lo - 5.5125 * 0.98).abs() < 1e-4,
            "bogus low feedback {clamped_lo} must clamp to -2% (5.40225)"
        );

        // Zero / truncated packets must be rejected (`None`)
        assert!(decode_uac_feedback_fixed_point(&[0, 0, 0, 0]).is_none());
        assert!(decode_uac_feedback_fixed_point(&[0, 0, 0]).is_none());
        assert!(decode_uac_feedback_fixed_point(&[0x33, 0x83]).is_none());
        assert!(parse_and_clamp_uac_feedback_rate(&[0, 0, 0, 0], 44_100, 8_000).is_none());

        // 2. UAC1 Full-Speed 3-byte `10.14` feedback for 44,100 Hz @ 1,000 frames/sec (44.1 samples/frame)
        // 44.1 * 16384 = 722,534 = 0x0B_0666 -> 3-byte LE [0x66, 0x06, 0x0B]
        let uac1_44k_pkt = [0x66u8, 0x06, 0x0B];
        let uac1_decoded = decode_uac_feedback_fixed_point(&uac1_44k_pkt).unwrap();
        assert!((uac1_decoded - 44.1).abs() < 1e-3);
        let uac1_rate = parse_and_clamp_uac_feedback_rate(&uac1_44k_pkt, 44_100, 1_000).unwrap();
        assert!((uac1_rate - 44.1).abs() < 1e-3);

        // Bogus UAC1 3-byte `10.14` spike (60.0 samples/frame = 60 << 14 = 0x0F_0000 -> [0x00, 0x00, 0x0F])
        // Clamped to 48.0 * 1.02 = 48.96 samples/frame for 48 kHz Full-Speed
        let uac1_bogus_hi = [0x00u8, 0x00, 0x0F];
        let uac1_clamped_hi =
            parse_and_clamp_uac_feedback_rate(&uac1_bogus_hi, 48_000, 1_000).unwrap();
        assert!((uac1_clamped_hi - 48.96).abs() < 1e-3);

        // 3. Feed async feedback into IsoPacer and verify paced frame count & graceful fallback
        let mut pacer = IsoPacer::new(44_100, 2, 4, true, 1, 512).unwrap();
        let applied = pacer.apply_feedback_packet(&drift_pkt).unwrap();
        assert!((applied - 5.5400625).abs() < 1e-4);
        let paced_frames_1sec: usize = (0..8_000).map(|_| pacer.next_packet_frames()).sum();
        // 363,074 / 65536 * 8000 = 44,320.55 frames/sec
        assert!(
            (44_320..=44_321).contains(&paced_frames_1sec),
            "expected ~44,320.5 paced frames over 1s, got {paced_frames_1sec}"
        );

        pacer.clear_feedback();
        assert!(pacer.active_feedback_samples_per_packet().is_none());
        let fallback_frames_1sec: usize = (0..8_000).map(|_| pacer.next_packet_frames()).sum();
        assert_eq!(fallback_frames_1sec, 44_100);
    }

    #[test]
    fn test_supported_bit_depths_reflects_parsed_alt_setting_subslots() {
        let driver = Uac2Driver::new();
        assert!(driver.supported_bit_depths().is_empty());
        assert!(driver.status().supported_bit_depths().is_empty());

        // 1. Sample UAC2 DAC only exposes 4-byte (`32-bit`) subslots
        let raw_uac2 = build_sample_uac2_descriptors();
        let info_uac2 = driver
            .attach_with_descriptors(-1, 0x2972, 0x0001, "XMOS 32-bit DAC".to_string(), &raw_uac2)
            .unwrap();
        assert_eq!(info_uac2.supported_bit_depths(), vec![32]);
        assert_eq!(driver.supported_bit_depths(), vec![32]);

        // 2. Multi-AltSetting UAC1 DAC exposing 16-bit (`subslot_bytes = 2`) and 24-bit (`subslot_bytes = 3`)
        let mut raw_uac1 = Vec::new();
        raw_uac1.extend_from_slice(&[
            18, USB_DT_DEVICE, 0x10, 0x01, 0, 0, 0, 64, 0x34, 0x12, 0x78, 0x56, 0x00, 0x01, 0, 0,
            0, 1,
        ]);
        raw_uac1.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            0,
            0,
            0,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOCONTROL,
            0,
            0,
        ]);
        // Alt 1: 16-bit (`subslot_bytes = 2`), 44.1kHz + 48kHz
        raw_uac1.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            1,
            1,
            1,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOSTREAMING,
            0,
            0,
        ]);
        raw_uac1.extend_from_slice(&[7, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 1, 0x01, 0x00]);
        raw_uac1.extend_from_slice(&[
            14,
            USB_DT_CS_INTERFACE,
            UAC_FORMAT_TYPE,
            1,
            2,  // 2ch
            2,  // subslot_bytes = 2 (16-bit)
            16, // bit_resolution = 16
            2,
            0x44,
            0xAC,
            0x00,
            0x80,
            0xBB,
            0x00,
        ]);
        raw_uac1.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x00, 0x01, 1]);
        // Alt 2: 24-bit (`subslot_bytes = 3`), 96kHz
        raw_uac1.extend_from_slice(&[
            9,
            USB_DT_INTERFACE,
            1,
            2,
            1,
            USB_CLASS_AUDIO,
            USB_SUBCLASS_AUDIOSTREAMING,
            0,
            0,
        ]);
        raw_uac1.extend_from_slice(&[7, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 1, 0x01, 0x00]);
        raw_uac1.extend_from_slice(&[
            11,
            USB_DT_CS_INTERFACE,
            UAC_FORMAT_TYPE,
            1,
            2,  // 2ch
            3,  // subslot_bytes = 3 (24-bit)
            24, // bit_resolution = 24
            1,
            0x00,
            0x77,
            0x01,
        ]);
        raw_uac1.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x40, 0x02, 1]);

        let info_uac1 = driver
            .attach_with_descriptors(-1, 0x1234, 0x5678, "UAC1 16/24 DAC".to_string(), &raw_uac1)
            .unwrap();
        assert_eq!(info_uac1.supported_bit_depths(), vec![16, 24]);
        assert_eq!(driver.supported_bit_depths(), vec![16, 24]);

        driver.detach().unwrap();
        assert!(driver.supported_bit_depths().is_empty());
    }

    #[test]
    fn test_dsd_native_uac32_and_unhardcoded_native_dsd_capability() {
        // 1. PCM-only UAC2 DAC must report `supports_native_dsd == false`.
        let mut pcm_only = Vec::new();
        pcm_only.extend_from_slice(&[
            18, USB_DT_DEVICE, 0x00, 0x02, 0xEF, 0x02, 0x01, 64, 0x01, 0x10, 0x02, 0x00, 0x00,
            0x01, 1, 2, 3, 1,
        ]);
        pcm_only.extend_from_slice(&[
            9, USB_DT_INTERFACE, 0, 0, 0, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOCONTROL,
            UAC_PROTOCOL_V2, 0,
        ]);
        pcm_only.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SOURCE, 10, 0x03, 0x03, 0, 0]);
        pcm_only.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 1, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        pcm_only.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I, 0x01, 0, 0, 0, 2,
            0x03, 0, 0, 0, 0,
        ]);
        pcm_only.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 4, 32]);
        pcm_only.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);

        let pcm_topo = parse_uac_descriptors(&pcm_only).unwrap();
        assert!(!pcm_topo.supports_native_dsd);
        assert!(!pcm_topo.supports_native_dsd_uac32());
        assert!(select_best_alt_setting(&pcm_topo, 352_800, 32, 2, true).is_none());

        // 2. UAC2 AltSetting advertising `bFormatType == 0x81` (`DSD_U32`) -> `DsdNativeUac32`.
        let mut dsd_u32 = pcm_only.clone();
        dsd_u32.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 2, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        dsd_u32.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I_DSD_U32, 0x00, 0, 0,
            0x80, 2, 0x03, 0, 0, 0, 0,
        ]);
        dsd_u32.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 4, 32]);
        dsd_u32.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);

        let u32_topo = parse_uac_descriptors(&dsd_u32).unwrap();
        assert!(u32_topo.supports_native_dsd);
        assert!(u32_topo.supports_native_dsd_uac32());
        let selected = select_best_alt_setting(&u32_topo, 352_800, 32, 2, true).unwrap();
        assert_eq!(selected.alt_setting, 2);
        assert_eq!(selected.format, UacStreamFormat::DsdNativeUac32);

        // 3. Dual-flag `RAW_DATA | PCM` 32-bit subslot -> `DsdNativeUac32`.
        let mut dual = pcm_only;
        dual.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 2, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        dual.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I, 0x01, 0, 0, 0x80, 2,
            0x03, 0, 0, 0, 0,
        ]);
        dual.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 4, 32]);
        dual.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);

        let dual_topo = parse_uac_descriptors(&dual).unwrap();
        assert!(dual_topo.supports_native_dsd);
        assert!(dual_topo.supports_native_dsd_uac32());
        assert_eq!(
            select_best_alt_setting(&dual_topo, 705_600, 32, 2, true)
                .unwrap()
                .format,
            UacStreamFormat::DsdNativeUac32
        );
    }

    #[test]
    fn test_format_aware_underrun_silence_never_zero_fills_dsd_or_dop() {
        // 1. Native DSD underrun fills strictly `0x69` (NEVER `0x00`).
        let mut dsd_repacker = SubslotScratchRepacker::new_with_mode(
            16,
            2,
            4,
            2,
            4,
            UsbStreamMode::NativeDsd,
        );
        let mut dsd_out = [0x00u8; 32];
        let (w, underrun) = dsd_repacker.pull_and_fill_wire(&mut dsd_out, 4, &mut |buf| {
            buf[..8].fill(0xAA);
            8
        });
        assert_eq!(w, 32);
        assert!(underrun);
        assert!(dsd_out[..8].iter().all(|&b| b == 0xAA));
        assert!(dsd_out[8..].iter().all(|&b| b == DSD_SILENCE_BYTE));

        // 2. DoP 24-bit (`3B`) -> 32-bit (`4B`) underrun preserves marker parity continuity.
        let mut dop_repacker =
            SubslotScratchRepacker::new_with_mode(16, 2, 3, 2, 4, UsbStreamMode::Dop);
        let mut dop_out = [0xEEu8; 32]; // 4 frames * 2ch * 4B
        let (w_dop, u_dop) = dop_repacker.pull_and_fill_wire(&mut dop_out, 4, &mut |buf| {
            // Supply 1 valid DoP 24-bit frame carrying marker 0x05 (`DOP_MARKER_EVEN`).
            buf[..6].copy_from_slice(&[0x12, 0x34, 0x05, 0x56, 0x78, 0x05]);
            6
        });
        assert_eq!(w_dop, 32);
        assert!(u_dop);
        // Frame 0: repacked live data (marker 0x05).
        assert_eq!(&dop_out[0..8], &[0x00, 0x12, 0x34, 0x05, 0x00, 0x56, 0x78, 0x05]);
        // Frame 1: silence MUST carry 0xFA (`DOP_MARKER_ODD`) + 0x69.
        assert_eq!(&dop_out[8..16], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);
        // Frame 2: silence MUST alternate back to 0x05 + 0x69.
        assert_eq!(&dop_out[16..24], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);
        // Frame 3: silence MUST alternate back to 0xFA + 0x69.
        assert_eq!(&dop_out[24..32], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);

        // Next consecutive pure underrun (`got == 0`) MUST continue with 0x05 (not reset!).
        let mut dop_out2 = [0x00u8; 16];
        let (_, u_dop2) = dop_repacker.pull_and_fill_wire(&mut dop_out2, 2, &mut |_| 0);
        assert!(u_dop2);
        assert_eq!(&dop_out2[0..8], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);
        assert_eq!(&dop_out2[8..16], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);

        // 3. PCM underrun still fills `0x00`.
        let mut pcm_repacker = SubslotScratchRepacker::new(16, 2, 4, 2, 4);
        let mut pcm_out = [0xFFu8; 16];
        let (_, u_pcm) = pcm_repacker.pull_and_fill_wire(&mut pcm_out, 2, &mut |_| 0);
        assert!(u_pcm);
        assert!(pcm_out.iter().all(|&b| b == 0x00));
    }

    #[test]
    fn test_external_usb_transport_trait_object_contract() {
        let driver = Arc::new(Uac2Driver::new());
        let transport: Arc<dyn ExternalUsbTransport> = driver.clone();
        assert!(!transport.is_attached());
        assert!(!transport.is_exclusive_active());

        let raw = build_sample_uac2_descriptors();
        driver
            .attach_with_descriptors(-1, 0x2972, 0x0001, "Ref DAC".to_string(), &raw)
            .unwrap();
        assert!(transport.is_attached());

        let cfg = transport
            .reconfigure_stream_with_mode(176_400, 24, 2, UsbStreamMode::Dop)
            .unwrap();
        assert_eq!(cfg.active_sample_rate, 176_400);
        assert_eq!(driver.active_stream_mode(), UsbStreamMode::Dop);

        let dsd = transport.reconfigure_stream(352_800, 32, 2, true).unwrap();
        assert_eq!(dsd.active_alt_setting, 2);
        assert_eq!(driver.active_stream_mode(), UsbStreamMode::NativeDsd);

        transport.stop_and_drain();
        driver.detach().unwrap();
        assert!(!transport.is_attached());
    }

    #[cfg(unix)]
    #[test]
    fn test_unix_dup_fd_ownership_survives_caller_close() {
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = fds[0];
        let write_fd = fds[1];

        let driver = Uac2Driver::new();
        let raw = build_sample_uac2_descriptors();
        let info = driver
            .attach_with_descriptors(read_fd, 0x2972, 0x0001, "Dup FD DAC".to_string(), &raw)
            .unwrap();
        assert!(info.fd_valid);

        // Close caller's original fd; driver's dup'd fd MUST remain open and valid.
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        assert!(driver.status().fd_valid);
        let dup_fd = {
            let guard = driver.state.lock().unwrap();
            guard.as_ref().unwrap().fd
        };
        assert!(dup_fd >= 0 && dup_fd != read_fd);
        assert_ne!(unsafe { libc::fcntl(dup_fd, libc::F_GETFD) }, -1);

        driver.detach().unwrap();
        // After detach, the dup'd fd MUST be closed cleanly.
        assert_eq!(unsafe { libc::fcntl(dup_fd, libc::F_GETFD) }, -1);
    }

    #[test]
    fn test_sync_active_stream_fast_path_dedup_mode_switch_and_stop() {
        let driver = Uac2Driver::new();

        // Detached fast-path returns Ok(()) immediately without touching stream state.
        driver
            .sync_active_stream(true, 176_400, 24, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert!(!driver.is_attached());

        let raw = build_sample_uac2_descriptors();
        driver
            .attach_with_descriptors(-1, 0x2972, 0x0001, "Sync Test DAC".to_string(), &raw)
            .unwrap();
        assert!(driver.is_attached());
        assert!(!driver.status().streaming);

        // 1. Initial sync starts PCM stream at 176.4 kHz / 24-bit / 2ch.
        driver
            .sync_active_stream(true, 176_400, 24, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert!(driver.status().streaming);
        assert_eq!(driver.status().active_alt_setting, 1);
        assert_eq!(driver.active_stream_mode(), UsbStreamMode::Pcm);
        assert_eq!(
            driver.state.lock().unwrap().as_ref().unwrap().stream_start_count,
            1
        );

        // 2. Identical (rate, bit_depth, channels, mode) MUST NOT restart stream.
        driver
            .sync_active_stream(true, 176_400, 24, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert_eq!(
            driver.state.lock().unwrap().as_ref().unwrap().stream_start_count,
            1
        );

        // 3. Switching PCM -> DoP at identical carrier rate (176.4 kHz / 24-bit / 2ch)
        //    MUST trigger a clean reconfigure & stream restart.
        driver
            .sync_active_stream(true, 176_400, 24, 2, UsbStreamMode::Dop, |_| 0)
            .unwrap();
        assert!(driver.status().streaming);
        assert_eq!(driver.status().active_alt_setting, 1);
        assert_eq!(driver.active_stream_mode(), UsbStreamMode::Dop);
        assert_eq!(
            driver.state.lock().unwrap().as_ref().unwrap().stream_start_count,
            2
        );

        // 4. Repeat identical DoP sync -> no restart.
        driver
            .sync_active_stream(true, 176_400, 24, 2, UsbStreamMode::Dop, |_| 0)
            .unwrap();
        assert_eq!(
            driver.state.lock().unwrap().as_ref().unwrap().stream_start_count,
            2
        );

        // 5. Switch DoP -> NativeDsd -> selects AltSetting 2 and restarts.
        driver
            .sync_active_stream(true, 176_400, 32, 2, UsbStreamMode::NativeDsd, |_| 0)
            .unwrap();
        assert!(driver.status().streaming);
        assert_eq!(driver.status().active_alt_setting, 2);
        assert_eq!(driver.active_stream_mode(), UsbStreamMode::NativeDsd);
        assert_eq!(
            driver.state.lock().unwrap().as_ref().unwrap().stream_start_count,
            3
        );

        // 6. Switch NativeDsd -> PCM at identical carrier rate (176.4 kHz / 32-bit / 2ch) -> AltSetting 1.
        driver
            .sync_active_stream(true, 176_400, 32, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert!(driver.status().streaming);
        assert_eq!(driver.status().active_alt_setting, 1);
        assert_eq!(driver.active_stream_mode(), UsbStreamMode::Pcm);
        assert_eq!(
            driver.state.lock().unwrap().as_ref().unwrap().stream_start_count,
            4
        );

        // 7. active == false stops streaming cleanly.
        driver
            .sync_active_stream(false, 176_400, 32, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert!(!driver.status().streaming);

        // 8. Restart then sample_rate == 0 stops streaming cleanly.
        driver
            .sync_active_stream(true, 96_000, 24, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert!(driver.status().streaming);
        driver
            .sync_active_stream(true, 0, 24, 2, UsbStreamMode::Pcm, |_| 0)
            .unwrap();
        assert!(!driver.status().streaming);

        driver.detach().unwrap();
        assert!(!driver.is_attached());
    }

    #[test]
    fn test_uac2_clock_selector_matching_multi_selector_and_fallback() {
        let mut topo = parse_uac_descriptors(&build_sample_uac2_descriptors()).unwrap();

        // 1. Selector governing clock_id=41 is NOT `.first()` -> must pick selector 42 pin 2.
        topo.clock_selectors = vec![
            UacClockSelector {
                selector_id: 40,
                source_ids: vec![10, 11],
            },
            UacClockSelector {
                selector_id: 42,
                source_ids: vec![20, 41],
            },
        ];
        let pkts_second = build_uac2_clock_selector_packets(&topo, 41);
        assert_eq!(pkts_second.len(), 1);
        assert_eq!(pkts_second[0].w_index, (42u16 << 8) | (topo.control_interface as u16));
        assert_eq!(pkts_second[0].data, vec![2]);

        // 2. Multiple selectors reference clock_id=41 -> configures ALL matching selectors.
        topo.clock_selectors = vec![
            UacClockSelector {
                selector_id: 40,
                source_ids: vec![10, 41],
            },
            UacClockSelector {
                selector_id: 42,
                source_ids: vec![41, 20],
            },
        ];
        let pkts_multi = build_uac2_clock_selector_packets(&topo, 41);
        assert_eq!(pkts_multi.len(), 2);
        assert_eq!(pkts_multi[0].w_index, (40u16 << 8) | (topo.control_interface as u16));
        assert_eq!(pkts_multi[0].data, vec![2]);
        assert_eq!(pkts_multi[1].w_index, (42u16 << 8) | (topo.control_interface as u16));
        assert_eq!(pkts_multi[1].data, vec![1]);

        // 3. No selector lists clock_id=99 directly -> falls back to `.first()` primary pin 1.
        let pkts_fallback = build_uac2_clock_selector_packets(&topo, 99);
        assert_eq!(pkts_fallback.len(), 1);
        assert_eq!(pkts_fallback[0].w_index, (40u16 << 8) | (topo.control_interface as u16));
        assert_eq!(pkts_fallback[0].data, vec![1]);

        // 4. Empty clock_selectors -> no packets.
        topo.clock_selectors.clear();
        assert!(build_uac2_clock_selector_packets(&topo, 41).is_empty());
    }

    #[test]
    fn test_native_dsd_uac32_rejects_3byte_subslot_and_requires_4byte_subslot() {
        let mut base_pcm = Vec::new();
        base_pcm.extend_from_slice(&[
            18, USB_DT_DEVICE, 0x00, 0x02, 0xEF, 0x02, 0x01, 64, 0x01, 0x10, 0x03, 0x00, 0x00,
            0x01, 1, 2, 3, 1,
        ]);
        base_pcm.extend_from_slice(&[
            9, USB_DT_INTERFACE, 0, 0, 0, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOCONTROL,
            UAC_PROTOCOL_V2, 0,
        ]);
        base_pcm.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SOURCE, 10, 0x03, 0x03, 0, 0]);
        base_pcm.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 1, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        base_pcm.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I, 0x01, 0, 0, 0, 2,
            0x03, 0, 0, 0, 0,
        ]);
        base_pcm.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 4, 32]);
        base_pcm.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);

        // 1. DAC exposing ONLY a 3-byte subslot Native DSD AltSetting (bSubslotSize = 3)
        //    must be rejected for DsdNativeUac32 to avoid frame stride mismatch.
        let mut only_3byte_dsd = base_pcm.clone();
        only_3byte_dsd.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 2, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        only_3byte_dsd.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I_DSD_U32, 0x00, 0, 0,
            0x80, 2, 0x03, 0, 0, 0, 0,
        ]);
        only_3byte_dsd.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 3, 24]);
        only_3byte_dsd.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);

        let topo_3b = parse_uac_descriptors(&only_3byte_dsd).unwrap();
        assert!(!topo_3b.supports_native_dsd);
        assert!(!topo_3b.supports_native_dsd_uac32());
        assert!(topo_3b.native_dsd_format().is_none());
        assert!(select_best_alt_setting(&topo_3b, 88_200, 32, 2, true).is_none());

        let driver = Uac2Driver::new();
        let info_3b = driver
            .attach_with_descriptors(-1, 0x1001, 0x0003, "3-Byte DSD DAC".to_string(), &only_3byte_dsd)
            .unwrap();
        assert!(!info_3b.supports_native_dsd);
        assert!(driver
            .configure_stream_with_mode(88_200, 32, 2, UsbStreamMode::NativeDsd)
            .is_err());

        // 2. DAC exposing BOTH a 3-byte Native DSD AltSetting (Alt 2) and a 4-byte Native DSD
        //    AltSetting (Alt 3) must strictly skip Alt 2 and select Alt 3.
        let mut mixed_3b_4b = only_3byte_dsd;
        mixed_3b_4b.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 3, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        mixed_3b_4b.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I_DSD_U32, 0x00, 0, 0,
            0x80, 2, 0x03, 0, 0, 0, 0,
        ]);
        mixed_3b_4b.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 4, 32]);
        mixed_3b_4b.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);

        let topo_mixed = parse_uac_descriptors(&mixed_3b_4b).unwrap();
        assert!(topo_mixed.supports_native_dsd);
        assert!(topo_mixed.supports_native_dsd_uac32());
        let picked = select_best_alt_setting(&topo_mixed, 88_200, 32, 2, true).unwrap();
        assert_eq!(picked.alt_setting, 3);
        assert_eq!(picked.subslot_bytes, 4);
        assert_eq!(picked.format, UacStreamFormat::DsdNativeUac32);

        // 3. SubslotScratchRepacker defense-in-depth: never PCM-truncate Native DSD into 3-byte slots.
        let mut bad_repacker = SubslotScratchRepacker::new_with_mode(
            8,
            2,
            4,
            2,
            3,
            UsbStreamMode::NativeDsd,
        );
        let mut wire = [0x00u8; 24];
        let (written, underrun) = bad_repacker.pull_and_fill_wire(&mut wire, 4, &mut |src| {
            src.fill(0xAA);
            src.len()
        });
        assert_eq!(written, 24);
        assert!(underrun);
        assert!(wire.iter().all(|&b| b == DSD_SILENCE_BYTE));
    }

    #[test]
    fn test_composite_hid_mic_and_multi_config_uac2_uac1_isolation() {
        // Composite USB-C DAC dongle:
        // - Config 1 (UAC2): Iface 0 AudioControl, Iface 1 AudioStreaming OUT (DAC),
        //   Iface 2 AudioStreaming IN (Inline Mic, ISO IN 0x82 only), Iface 3 HID (0x03) inline remote.
        // - Config 2 (UAC1 fallback): Iface 0 AudioControl, Iface 1 AudioStreaming OUT 16-bit 48kHz.
        let mut raw = build_sample_uac2_descriptors();
        // Patch Config 1 bConfigurationValue = 1 (already 1 at byte index 18+5=23)
        // Append Interface 2 Alt 1: Capture-only AudioStreaming IN (Mic, ISO IN EP 0x82)
        raw.extend_from_slice(&[
            9, USB_DT_INTERFACE, 2, 0, 0, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        raw.extend_from_slice(&[
            9, USB_DT_INTERFACE, 2, 1, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        raw.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 2, 0, UAC2_FORMAT_TYPE_I, 0x01, 0, 0, 0, 1,
            0x01, 0, 0, 0, 0,
        ]);
        raw.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 2, 16]);
        raw.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x82, 0x05, 0x64, 0x00, 1]);

        // Append Interface 3 Alt 0: USB HID Class (0x03) inline-remote media buttons + Interrupt IN 0x83
        raw.extend_from_slice(&[9, USB_DT_INTERFACE, 3, 0, 1, 0x03, 0x00, 0x00, 0]);
        raw.extend_from_slice(&[9, 0x21, 0x11, 0x01, 0x00, 0x01, 0x22, 0x2A, 0x00]); // HID descriptor
        raw.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x83, 0x03, 0x08, 0x00, 4]);

        // Append Config 2 (bConfigurationValue = 2): UAC1 fallback 16-bit 48 kHz
        raw.extend_from_slice(&[9, USB_DT_CONFIG, 0, 0, 2, 2, 0, 0x80, 100]);
        raw.extend_from_slice(&[
            9, USB_DT_INTERFACE, 0, 0, 0, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOCONTROL, 0, 0,
        ]);
        raw.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 1, 1, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING, 0, 0,
        ]);
        raw.extend_from_slice(&[7, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 1, 0x01, 0x00]);
        raw.extend_from_slice(&[
            11, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, 1, 2, 2, 16, 1, 0x80, 0xBB, 0x00,
        ]);
        raw.extend_from_slice(&[9, USB_DT_ENDPOINT, 0x01, 0x05, 0xC0, 0x00, 1, 0, 0]);

        let topo_cfg1 = parse_uac_descriptors_for_config(&raw, Some(1)).unwrap();
        assert_eq!(topo_cfg1.uac_version, UacVersion::Uac2);
        assert_eq!(topo_cfg1.configuration_value, 1);
        // MUST claim ONLY Interface 1 (Playback AudioStreaming), NEVER Interface 2 (Mic) or Interface 3 (HID)!
        assert_eq!(topo_cfg1.streaming_interfaces, vec![1]);
        assert_eq!(topo_cfg1.alt_settings.len(), 2);

        let topo_cfg2 = parse_uac_descriptors_for_config(&raw, Some(2)).unwrap();
        assert_eq!(topo_cfg2.uac_version, UacVersion::Uac1);
        assert_eq!(topo_cfg2.configuration_value, 2);
        assert!(!topo_cfg2.is_high_speed, "Full-Speed UAC1 config must pace at 1,000 frames/sec");
        assert_eq!(topo_cfg2.supported_sample_rates, vec![48_000]);
    }

    #[test]
    fn test_multi_hop_uac2_dual_crystal_clock_multiplier_and_uac1_r2r_synch() {
        // Multi-hop UAC2 clock topology:
        // - Clock Source 10: Microphone clock (connected to Mic InputTerminal 2 -> ignored for playback!)
        // - Clock Source 41 (44.1k family) -> Clock Multiplier 51 -> Clock Selector 40 (pin 1)
        // - Clock Source 42 (48k family)   -> Clock Selector 40 (pin 2)
        // - Clock Selector 40 -> USB Streaming InputTerminal 1 (`wTerminalType = 0x0101`)
        // - Feature Unit 15 (`source_id = 1`) -> Speaker OutputTerminal 3 (`wTerminalType = 0x0301`)
        let mut d = Vec::new();
        d.extend_from_slice(&[
            18, USB_DT_DEVICE, 0x00, 0x02, 0xEF, 0x02, 0x01, 64, 0xB5, 0x20, 0x88, 0x00, 0x00,
            0x01, 1, 2, 3, 1,
        ]);
        d.extend_from_slice(&[
            9, USB_DT_INTERFACE, 0, 0, 0, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOCONTROL,
            UAC_PROTOCOL_V2, 0,
        ]);
        // Mic Clock Source 10 + Analog Mic InputTerminal 2 (wTerminalType = 0x0201)
        d.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SOURCE, 10, 0x03, 0x03, 2, 0]);
        d.extend_from_slice(&[
            17, USB_DT_CS_INTERFACE, UAC_CS_INPUT_TERMINAL, 2, 0x01, 0x02, 0, 10, 1, 0, 0, 0, 0, 0,
            0, 0, 0,
        ]);
        // Playback Dual Crystals 41 & 42 + Multiplier 51 + Selector 40 + USB InputTerminal 1 (0x0101)
        d.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SOURCE, 41, 0x03, 0x03, 0, 0]);
        d.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SOURCE, 42, 0x03, 0x03, 0, 0]);
        d.extend_from_slice(&[7, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_MULTIPLIER, 51, 41, 0x01, 0]);
        d.extend_from_slice(&[8, USB_DT_CS_INTERFACE, UAC2_CS_CLOCK_SELECTOR, 40, 2, 51, 42, 0x03]);
        d.extend_from_slice(&[
            17, USB_DT_CS_INTERFACE, UAC_CS_INPUT_TERMINAL, 1, 0x01, 0x01, 0, 40, 2, 0x03, 0, 0, 0,
            0, 0, 0, 0,
        ]);
        // UAC2 Feature Unit 15 (Master rw Mute + Volume) -> OutputTerminal 3 (Headphones 0x0302)
        d.extend_from_slice(&[
            18, USB_DT_CS_INTERFACE, UAC_CS_FEATURE_UNIT, 15, 1, 0x0F, 0, 0, 0, 0x0F, 0, 0, 0,
            0x0F, 0, 0, 0, 0,
        ]);
        d.extend_from_slice(&[
            12, USB_DT_CS_INTERFACE, UAC_CS_OUTPUT_TERMINAL, 3, 0x02, 0x03, 0, 15, 40, 0, 0, 0,
        ]);
        // AudioStreaming Interface 1 Alt 1 linked to bTerminalLink = 1
        d.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 1, 2, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING,
            UAC_PROTOCOL_V2, 0,
        ]);
        d.extend_from_slice(&[
            16, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 0, UAC2_FORMAT_TYPE_I, 0x01, 0, 0, 0, 2,
            0x03, 0, 0, 0, 0,
        ]);
        d.extend_from_slice(&[6, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, UAC2_FORMAT_TYPE_I, 4, 32]);
        d.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x01, 0x05, 0x08, 0x03, 1]);
        // Savitech-style UAC2 feedback EP 0x81 with `usage = 0x00` (`bmAttributes = 0x01`), `wMaxPacketSize = 4`
        d.extend_from_slice(&[7, USB_DT_ENDPOINT, 0x81, 0x01, 4, 0, 4]);

        let mut topo = parse_uac_descriptors(&d).unwrap();
        assert_eq!(topo.alt_settings[0].feedback_in_endpoint, Some(0x81));
        assert_eq!(topo.alt_settings[0].feedback_max_packet_size, 4);

        let routes = resolve_uac2_playback_clock_routes(&topo, Some(1));
        let route_clock_ids: Vec<u8> = routes.iter().map(|r| r.clock_source_id).collect();
        // Excludes Mic Clock 10; discovers both 41 (through Multiplier 51) and 42!
        assert_eq!(route_clock_ids, vec![41, 42]);

        // Multi-hop selector packet for Clock 41 traverses Clock 41 -> Multiplier 51 -> Selector 40 pin 1.
        let sel_pkts_41 = build_uac2_clock_selector_packets(&topo, 41);
        assert_eq!(sel_pkts_41.len(), 1);
        assert_eq!(sel_pkts_41[0].w_index, 40u16 << 8);
        assert_eq!(sel_pkts_41[0].data, vec![1]);

        // Simulate GET_RANGE probing dual crystals: 41 -> 44.1k..705.6k, 42 -> 48k..768k.
        topo.clock_sources
            .iter_mut()
            .find(|c| c.clock_id == 41)
            .unwrap()
            .supported_sample_rates = vec![44_100, 88_200, 176_400, 352_800, 705_600];
        topo.clock_sources
            .iter_mut()
            .find(|c| c.clock_id == 42)
            .unwrap()
            .supported_sample_rates = vec![48_000, 96_000, 192_000, 384_000, 768_000];

        let r_176k = select_uac2_clock_route_for_rate(&topo, Some(1), 176_400).unwrap();
        assert_eq!(r_176k.clock_source_id, 41);
        assert_eq!(r_176k.selector_hops, vec![(40, 1)]);
        assert_eq!(r_176k.multiplier_ids, vec![51]);

        let r_192k = select_uac2_clock_route_for_rate(&topo, Some(1), 192_000).unwrap();
        assert_eq!(r_192k.clock_source_id, 42);
        assert_eq!(r_192k.selector_hops, vec![(40, 2)]);

        let unmute_pkts = build_playback_feature_unit_unmute_packets(&topo);
        assert_eq!(unmute_pkts.len(), 3); // Master + Ch1 + Ch2 unmute (`[0]`)
        assert!(unmute_pkts.iter().all(|p| p.data == vec![0]));

        // Classic UAC 1.0 R2R DAC (`bcdUSB = 0x0200` Full-Speed, 9-byte EP with `bSynchAddress = 0x82`
        // and `CS_ENDPOINT.bmAttributes = 0x00` fixed-rate-per-AltSetting)
        let mut r2r = Vec::new();
        r2r.extend_from_slice(&[
            18, USB_DT_DEVICE, 0x00, 0x02, 0, 0, 0, 64, 0xBB, 0x08, 0x04, 0x27, 0x00, 0x01, 1, 2,
            0, 1,
        ]);
        r2r.extend_from_slice(&[
            9, USB_DT_INTERFACE, 0, 0, 0, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOCONTROL, 0, 0,
        ]);
        r2r.extend_from_slice(&[
            9, USB_DT_INTERFACE, 1, 1, 2, USB_CLASS_AUDIO, USB_SUBCLASS_AUDIOSTREAMING, 0, 0,
        ]);
        r2r.extend_from_slice(&[7, USB_DT_CS_INTERFACE, UAC_AS_GENERAL, 1, 1, 0x01, 0x00]);
        r2r.extend_from_slice(&[
            14, USB_DT_CS_INTERFACE, UAC_FORMAT_TYPE, 1, 2, 3, 24, 0, 0x44, 0xAC, 0x00, 0x00, 0x77,
            0x01,
        ]);
        // 9-byte UAC1 ISO OUT endpoint with `bSynchAddress = 0x82`, followed by `CS_ENDPOINT` bit0 = 0
        r2r.extend_from_slice(&[9, USB_DT_ENDPOINT, 0x02, 0x05, 0x48, 0x02, 1, 5, 0x82]);
        r2r.extend_from_slice(&[7, USB_DT_CS_ENDPOINT, UAC_EP_GENERAL, 0x00, 0x00, 0x00, 0x00]);
        r2r.extend_from_slice(&[9, USB_DT_ENDPOINT, 0x82, 0x01, 0x03, 0x00, 1, 5, 0x00]);

        let r2r_topo = parse_uac_descriptors(&r2r).unwrap();
        assert_eq!(r2r_topo.uac_version, UacVersion::Uac1);
        assert!(
            !r2r_topo.is_high_speed,
            "bcdUSB=0x0200 Full-Speed UAC1 R2R DAC must never be misclassified as 8000 pkt/s High-Speed"
        );
        assert_eq!(r2r_topo.supported_sample_rates, vec![44_100, 48_000, 88_200, 96_000]);
        assert_eq!(r2r_topo.alt_settings[0].feedback_in_endpoint, Some(0x82));
        assert!(!r2r_topo.alt_settings[0].supports_ep_sample_rate_ctrl);
    }

    #[test]
    fn test_24bit_3byte_vs_4byte_msb_alignment_and_format_negotiation_priority() {
        // 1. Verify 24-bit sample `0x7F_34_12` (`+8,336,402`) is NEVER right-aligned in 4-byte slot!
        let src_24 = [0x12u8, 0x34, 0x7F, 0x00, 0x00, 0x80]; // +0x7F3412, -0x800000 (24-bit FS)
        let mut wire_3b = [0u8; 6];
        assert_eq!(repack_pcm_subslots(&src_24, &mut wire_3b, 3, 3), 6);
        assert_eq!(wire_3b, src_24);

        let mut wire_4b = [0xFFu8; 8];
        assert_eq!(repack_pcm_subslots(&src_24, &mut wire_4b, 3, 4), 8);
        assert_eq!(
            wire_4b,
            [0x00, 0x12, 0x34, 0x7F, 0x00, 0x00, 0x00, 0x80],
            "24-bit into 32-bit bSubslotSize=4 MUST be MSB left-aligned [0x00, b0, b1, b2] (<< 8)"
        );
        assert_eq!(
            i32::from_le_bytes([wire_4b[0], wire_4b[1], wire_4b[2], wire_4b[3]]),
            0x007F_3412_i32 << 8
        );
        assert_eq!(
            i32::from_le_bytes([wire_4b[4], wire_4b[5], wire_4b[6], wire_4b[7]]),
            i32::MIN
        );

        // 2. Verify strict format negotiation priority:
        //    Native DSD Raw (`0x81` > `RAW_DATA`) > DoP v1.1 > highest bit-exact linear PCM.
        let mut full_topo = parse_uac_descriptors(&build_sample_uac2_descriptors()).unwrap();
        let (m1, r1, a1) = full_topo
            .negotiate_stream_format(2_822_400, 1, 2, true)
            .unwrap();
        assert_eq!(m1, UsbStreamMode::NativeDsd);
        assert_eq!(r1, 88_200);
        assert_eq!(a1.alt_setting, 2);

        // Remove Native DSD AltSetting -> falls back to DoP v1.1 (`176_400 Hz`)
        full_topo.alt_settings.retain(|a| !a.format.is_native_dsd());
        full_topo.supports_native_dsd = false;
        let (m2, r2, _) = full_topo
            .negotiate_stream_format(2_822_400, 1, 2, true)
            .unwrap();
        assert_eq!(m2, UsbStreamMode::Dop);
        assert_eq!(r2, 176_400);

        // Cap sample rates to <= 96 kHz (no DoP carrier) -> falls back to highest same-family PCM (`88_200 Hz`, 32-bit)
        full_topo.supported_sample_rates = vec![44_100, 48_000, 88_200, 96_000];
        full_topo.supports_dop = false;
        let (m3, r3, a3) = full_topo
            .negotiate_stream_format(2_822_400, 1, 2, true)
            .unwrap();
        assert_eq!(m3, UsbStreamMode::Pcm);
        assert_eq!(r3, 88_200);
        assert_eq!(a3.bit_resolution, 32);

        // Also verify `UsbStreamMode::Dop` strictly rejects 16-bit-only PCM DACs
        full_topo.alt_settings[0].subslot_bytes = 2;
        full_topo.alt_settings[0].bit_resolution = 16;
        assert!(
            select_best_alt_setting_for_mode(&full_topo, 176_400, 24, 2, UsbStreamMode::Dop)
                .is_none()
        );
    }

    #[test]
    fn test_iso_pacer_zero_cumulative_drift_over_60_minutes_all_44k1_family_rates_and_malformed_feedback() {
        // 60 minutes = 3,600 seconds = 28,800,000 High-Speed microframes (125 us each).
        const MINUTES_60_SECS: u64 = 3_600;
        const HS_MICROFRAMES_60_MIN: u64 = 8_000 * MINUTES_60_SECS;

        for &rate in &[44_100u32, 88_200, 176_400, 352_800, 705_600] {
            let mut pacer = IsoPacer::new(rate, 2, 4, true, 1, 1024).unwrap();
            let mut total_frames: u64 = 0;
            for _ in 0..HS_MICROFRAMES_60_MIN {
                total_frames += pacer.next_packet_frames() as u64;
            }
            assert_eq!(
                total_frames,
                (rate as u64) * MINUTES_60_SECS,
                "IsoPacer accumulated non-zero drift at {rate} Hz over 60 minutes!"
            );
        }

        // Verify live USB feedback URB validation rejects malformed/corrupt outliers (> ±10%, 0, 0xFFFFFFFF)
        // without destabilizing nominal pacing, while accepting valid crystals and shift-quirk packets.
        let mut pacer = IsoPacer::new(44_100, 2, 4, true, 1, 512).unwrap();
        assert!(pacer
            .apply_usb_feedback_urb_payload(&[0xFF, 0xFF, 0xFF, 0xFF])
            .is_none());
        assert!(pacer
            .apply_usb_feedback_urb_payload(&[0xFF, 0xFF, 0xFF])
            .is_none());
        assert!(pacer
            .apply_usb_feedback_urb_payload(&0x0020_0000u32.to_le_bytes())
            .is_none());
        assert!(pacer.active_feedback_samples_per_packet().is_none());

        // Tenor/UAC1-on-HS quirk: 10.14 value (`5.5125 * 16384 = 90316.8 -> 90317 = 0x0001_60CD`) sent in 4 bytes
        let quirk_10_14_in_4b = 90_317u32.to_le_bytes();
        let locked = pacer
            .apply_usb_feedback_urb_payload(&quirk_10_14_in_4b)
            .unwrap();
        assert!((locked - 5.5125).abs() < 1e-3);
    }

    #[test]
    fn test_anti_pop_zero_dc_silence_drain_and_reaper_disconnect_hook_safety() {
        // 1. Native DSD anti-pop drain emits strictly 0x69.
        let mut dsd_rep =
            SubslotScratchRepacker::new_with_mode(64, 2, 4, 2, 4, UsbStreamMode::NativeDsd);
        let mut dsd_buf = [0x00u8; 64];
        let (dsd_bytes, dsd_frames) = dsd_rep.fill_anti_pop_silence_wire(&mut dsd_buf, 8, false);
        assert_eq!(dsd_frames, 8);
        assert_eq!(dsd_bytes, 64);
        assert!(dsd_buf.iter().all(|&b| b == DSD_SILENCE_BYTE));

        // 2. DoP anti-pop drain preserves parity continuity from last live frame and aligns to completed 0x05/0xFA pair.
        let mut dop_rep =
            SubslotScratchRepacker::new_with_mode(64, 2, 4, 2, 4, UsbStreamMode::Dop);
        let mut live_wire = [0u8; 8];
        // Pull 1 even DoP frame carrying marker 0x05 -> next marker must be 0xFA (`DOP_MARKER_ODD`).
        let _ = dop_rep.pull_and_fill_wire(&mut live_wire, 1, &mut |out| {
            out.copy_from_slice(&[0x00, 0x11, 0x22, 0x05, 0x00, 0x33, 0x44, 0x05]);
            8
        });
        assert_eq!(dop_rep.next_dop_marker(), DOP_MARKER_ODD);

        let mut drain_wire = [0xFFu8; 32];
        // Request 2 frames with `align_even_dop_end = true`: since we start on 0xFA, 2 frames would
        // end on 0x05 (unpaired), so `align_even_dop_end` expands to 3 frames (`0xFA, 0x05, 0xFA`)
        // leaving `next_dop_marker() == DOP_MARKER_EVEN`!
        let (dop_bytes, dop_frames) = dop_rep.fill_anti_pop_silence_wire(&mut drain_wire, 2, true);
        assert_eq!(dop_frames, 3);
        assert_eq!(dop_bytes, 24);
        assert_eq!(&drain_wire[0..8], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);
        assert_eq!(&drain_wire[8..16], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);
        assert_eq!(&drain_wire[16..24], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);
        assert_eq!(dop_rep.next_dop_marker(), DOP_MARKER_EVEN);

        // 3. PCM anti-pop drain emits strictly 0x00.
        let mut pcm_rep =
            SubslotScratchRepacker::new_with_mode(64, 2, 3, 2, 3, UsbStreamMode::Pcm);
        let mut pcm_buf = [0x69u8; 30];
        let (pcm_bytes, pcm_frames) = pcm_rep.fill_anti_pop_silence_wire(&mut pcm_buf, 5, false);
        assert_eq!(pcm_frames, 5);
        assert_eq!(pcm_bytes, 30);
        assert!(pcm_buf.iter().all(|&b| b == 0x00));

        assert_eq!(anti_pop_drain_urb_count(8_000, 8), 16);
        assert_eq!(anti_pop_drain_urb_count(1_000, 8), 4);

        // 4. Fatal USB disconnect errnos & native reaper disconnect hook/event + clean re-plug recovery!
        for code in [
            LINUX_USBFS_ENODEV,
            LINUX_USBFS_ESHUTDOWN,
            LINUX_USBFS_EPROTO,
            LINUX_USBFS_EBADF,
            LINUX_USBFS_ENXIO,
            -LINUX_USBFS_ESHUTDOWN,
        ] {
            assert!(is_fatal_usb_disconnect_errno(code));
        }
        assert!(!is_fatal_usb_disconnect_errno(0));

        struct CaptureSink(Mutex<Vec<(String, String)>>);
        impl EventSink for CaptureSink {
            fn emit_json(&self, topic: &str, payload_json: &str) {
                self.0
                    .lock()
                    .unwrap()
                    .push((topic.to_string(), payload_json.to_string()));
            }
        }

        let sink = Arc::new(CaptureSink(Mutex::new(Vec::new())));
        let hook_hits = Arc::new(Mutex::new(Vec::<(u16, u16, i32)>::new()));
        let hook_hits_cl = Arc::clone(&hook_hits);

        let driver = Uac2Driver::new();
        driver.set_event_sink(Some(sink.clone()));
        driver.set_disconnect_hook(Some(Arc::new(move |vid, pid, err| {
            hook_hits_cl.lock().unwrap().push((vid, pid, err));
        })));

        let raw = build_sample_uac2_descriptors();
        driver
            .attach_with_descriptors(-1, 0x2972, 0x0055, "Hotplug IEM DAC".to_string(), &raw)
            .unwrap();
        driver
            .sync_active_stream(true, 176_400, 32, 2, UsbStreamMode::Dop, |_| 0)
            .unwrap();
        assert!(driver.is_attached());
        assert!(driver.status().streaming);

        // Simulate sudden OTG cable yank (`ESHUTDOWN = 108`) inside reaper
        driver.notify_hardware_disconnect(LINUX_USBFS_ESHUTDOWN);
        assert!(!driver.is_attached());
        assert!(driver.is_hardware_disconnected());
        assert_eq!(driver.last_disconnect_errno(), LINUX_USBFS_ESHUTDOWN);
        let post_disc = driver.status();
        assert!(!post_disc.connected);
        assert!(!post_disc.fd_valid);
        assert!(post_disc.hardware_disconnected);

        assert_eq!(
            *hook_hits.lock().unwrap(),
            vec![(0x2972, 0x0055, LINUX_USBFS_ESHUTDOWN)]
        );
        let events = sink.0.lock().unwrap().clone();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, USB_DAC_DISCONNECTED_EVENT);
        assert!(events[0].1.contains("\"errno\":108"));

        // Re-plugging the USB DAC recovers UAC2 exclusive output cleanly without restart!
        driver.detach_on_unplug().unwrap();
        let reattached = driver
            .attach_with_descriptors(-1, 0x2972, 0x0055, "Hotplug IEM DAC".to_string(), &raw)
            .unwrap();
        assert!(reattached.connected);
        assert!(!reattached.hardware_disconnected);
        assert!(!driver.is_hardware_disconnected());
        driver
            .sync_active_stream(true, 352_800, 32, 2, UsbStreamMode::NativeDsd, |_| 0)
            .unwrap();
        assert!(driver.status().streaming);
        assert_eq!(driver.status().active_alt_setting, 2);
    }
}
