//! Windows WASAPI Exclusive hardware clock capability prober for HiResDesk v3.0.
//!
//! Queries the target WASAPI render endpoint directly via manual COM vtables
//! (`IMMDeviceEnumerator`, `IMMDeviceCollection`, `IMMDevice`, `IAudioClient`) without
//! requiring the `Win32_Media_Audio` Cargo feature. Strictly read-only capability
//! interrogation (`IAudioClient::IsFormatSupported` in `AUDCLNT_SHAREMODE_EXCLUSIVE`);
//! introduces zero EQ, DSP, or audio coloration.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::Utc;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tracing::debug;

/// Canonical audiophile PCM sample rates probed in WASAPI Exclusive mode (Hz).
pub const PROBE_SAMPLE_RATES: &[u32] = &[
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000,
];

/// Canonical PCM bit depths probed in WASAPI Exclusive mode.
pub const PROBE_BIT_DEPTHS: &[u16] = &[16, 24, 32];

/// Canonical channel configurations probed in WASAPI Exclusive mode (Stereo, 5.1, 7.1).
pub const PROBE_CHANNELS: &[u16] = &[2, 6, 8];

/// Cache lifetime for probed hardware DAC capabilities.
const CACHE_TTL: Duration = Duration::from_secs(30);

/// `WAVE_FORMAT_PCM` (`mmreg.h`).
const WAVE_FORMAT_PCM: u16 = 0x0001;

/// `WAVE_FORMAT_EXTENSIBLE` (`mmreg.h` / `ksmedia.h`).
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`{00000001-0000-0010-8000-00AA00389B71}`).
const KSDATAFORMAT_SUBTYPE_PCM: RawGuid = RawGuid {
    data1: 0x0000_0001,
    data2: 0x0000,
    data3: 0x0010,
    data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};

/// Speaker channel masks (`ksmedia.h`).
#[cfg(any(windows, test))]
const KSAUDIO_SPEAKER_STEREO: u32 = 0x0000_0003; // FL | FR
#[cfg(any(windows, test))]
const KSAUDIO_SPEAKER_5POINT1: u32 = 0x0000_003F; // FL | FR | FC | LFE | BL | BR
#[cfg(any(windows, test))]
const KSAUDIO_SPEAKER_5POINT1_SURROUND: u32 = 0x0000_060F; // FL | FR | FC | LFE | SL | SR
#[cfg(any(windows, test))]
const KSAUDIO_SPEAKER_7POINT1_SURROUND: u32 = 0x0000_063F; // FL | FR | FC | LFE | BL | BR | SL | SR
#[cfg(any(windows, test))]
const KSAUDIO_SPEAKER_7POINT1: u32 = 0x0000_00FF; // FL | FR | FC | LFE | BL | BR | FLC | FRC

/// Binary-compatible `GUID` layout (`16` bytes) usable across all target platforms.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// Packed `WAVEFORMATEX` (`18` bytes, `mmreg.h`).
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct WaveFormatEx {
    pub w_format_tag: u16,
    pub n_channels: u16,
    pub n_samples_per_sec: u32,
    pub n_avg_bytes_per_sec: u32,
    pub n_block_align: u16,
    pub w_bits_per_sample: u16,
    pub cb_size: u16,
}

impl WaveFormatEx {
    /// Constructs a legacy `18`-byte `WAVE_FORMAT_PCM` descriptor (`cb_size = 0`).
    pub const fn new_pcm(channels: u16, sample_rate: u32, bits_per_sample: u16) -> Self {
        let block_align = channels.saturating_mul(bits_per_sample / 8);
        let avg_bytes_per_sec = sample_rate.saturating_mul(block_align as u32);
        Self {
            w_format_tag: WAVE_FORMAT_PCM,
            n_channels: channels,
            n_samples_per_sec: sample_rate,
            n_avg_bytes_per_sec: avg_bytes_per_sec,
            n_block_align: block_align,
            w_bits_per_sample: bits_per_sample,
            cb_size: 0,
        }
    }
}

/// Packed `WAVEFORMATEXTENSIBLE` (`40` bytes, `ksmedia.h`).
///
/// MUST be `#[repr(C, packed)]` so `dw_channel_mask` starts at exact byte offset `20`
/// (unpacked `#[repr(C)]` inserts 2 padding bytes before `dw_channel_mask`, expanding
/// the struct to `44` bytes and causing `IAudioClient::IsFormatSupported` to reject it
/// with `E_INVALIDARG`).
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct WaveFormatExtensible {
    pub format: WaveFormatEx,
    pub w_valid_bits_per_sample: u16,
    pub dw_channel_mask: u32,
    pub sub_format: RawGuid,
}

impl WaveFormatExtensible {
    /// Constructs a `40`-byte `WAVEFORMATEXTENSIBLE` integer PCM descriptor.
    ///
    /// - For packed `24-in-24`: `container_bits = 24`, `valid_bits = 24`, `n_block_align = ch * 3`.
    /// - For `usbaudio2.sys` `24-in-32`: `container_bits = 32`, `valid_bits = 24`, `n_block_align = ch * 4`.
    pub const fn new_pcm(
        channels: u16,
        sample_rate: u32,
        container_bits: u16,
        valid_bits: u16,
        channel_mask: u32,
    ) -> Self {
        let block_align = channels.saturating_mul(container_bits / 8);
        let avg_bytes_per_sec = sample_rate.saturating_mul(block_align as u32);
        Self {
            format: WaveFormatEx {
                w_format_tag: WAVE_FORMAT_EXTENSIBLE,
                n_channels: channels,
                n_samples_per_sec: sample_rate,
                n_avg_bytes_per_sec: avg_bytes_per_sec,
                n_block_align: block_align,
                w_bits_per_sample: container_bits,
                cb_size: 22,
            },
            w_valid_bits_per_sample: valid_bits,
            dw_channel_mask: channel_mask,
            sub_format: KSDATAFORMAT_SUBTYPE_PCM,
        }
    }
}

// Compile-time ABI layout guards: WASAPI rejects mismatched sizes with E_INVALIDARG.
const _: () = assert!(std::mem::size_of::<RawGuid>() == 16);
const _: () = assert!(std::mem::size_of::<WaveFormatEx>() == 18);
const _: () = assert!(std::mem::size_of::<WaveFormatExtensible>() == 40);

/// Returns the ABI byte size of [`WaveFormatExtensible`] (must always be `40`).
pub fn wave_format_extensible_size() -> usize {
    std::mem::size_of::<WaveFormatExtensible>()
}

/// Hardware clock and format capabilities reported by a WASAPI Exclusive DAC endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DacCapabilities {
    pub device_id: String,
    pub device_name: String,
    pub exclusive_supported: bool,
    pub supported_sample_rates: Vec<u32>,
    pub supported_bit_depths: Vec<u16>,
    pub max_channels: u16,
    pub supports_multichannel: bool,
    pub dop64_supported: bool,
    pub dop128_supported: bool,
    pub probed_at: i64,
}

static DAC_CAPS_CACHE: Lazy<Mutex<HashMap<String, (Instant, DacCapabilities)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Clears all cached [`DacCapabilities`] entries (e.g. after audio device switch or hotplug).
pub fn clear_dac_caps_cache() {
    let mut cache = DAC_CAPS_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.clear();
}

/// Probes Windows WASAPI Exclusive hardware capabilities for the given `mpv` audio device ID,
/// using a 30-second thread-safe in-memory cache.
///
/// - `"auto"` or empty string probes the Windows default multimedia render endpoint.
/// - `"wasapi/{guid}"` matches active render endpoints via [`match_mpv_device_guid`].
/// - Never panics; returns an empty capability report (`exclusive_supported = false`) if
///   the endpoint is missing, unavailable, or on non-Windows platforms.
pub fn probe_dac_capabilities(mpv_device_id: &str, friendly_name_hint: &str) -> DacCapabilities {
    let trimmed_id = mpv_device_id.trim();
    let normalized_id = if trimmed_id.is_empty() || trimmed_id.eq_ignore_ascii_case("auto") {
        "auto".to_string()
    } else {
        trimmed_id.to_string()
    };
    let cache_key = normalized_id.to_ascii_lowercase();

    {
        let cache = DAC_CAPS_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((probed_instant, cached)) = cache.get(&cache_key) {
            if probed_instant.elapsed() < CACHE_TTL {
                debug!(
                    device_id = %normalized_id,
                    "Returning cached WASAPI Exclusive DAC capabilities"
                );
                return cached.clone();
            }
        }
    }

    #[cfg(windows)]
    let (caps, transient_exclusive_busy) =
        win::probe_wasapi_exclusive(&normalized_id, friendly_name_hint);

    #[cfg(not(windows))]
    let (caps, transient_exclusive_busy) = {
        debug!(
            device_id = %normalized_id,
            "WASAPI Exclusive probing unavailable on non-Windows platform"
        );
        (
            fallback_capabilities(&normalized_id, resolve_display_name(friendly_name_hint, None)),
            false,
        )
    };

    if !transient_exclusive_busy {
        let mut cache = DAC_CAPS_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.insert(cache_key, (Instant::now(), caps.clone()));
    }

    caps
}

/// Matches an `mpv` WASAPI device identifier (e.g. `"wasapi/{guid}"`) against a Windows
/// `IMMDevice::GetId()` endpoint string (e.g. `"{0.0.0.00000000}.{guid}"`).
///
/// Strips any case-insensitive `"wasapi/"` prefix and matches on the `{guid}` portion
/// case-insensitively while rejecting `"auto"`, empty inputs, non-WASAPI backend prefixes,
/// and false matches against the `{0.0.0.00000000}` endpoint type prefix.
pub fn match_mpv_device_guid(mpv_device_id: &str, wasapi_endpoint_id: &str) -> bool {
    let mpv_trimmed = mpv_device_id.trim();
    let endpoint_trimmed = wasapi_endpoint_id.trim();
    if mpv_trimmed.is_empty()
        || endpoint_trimmed.is_empty()
        || mpv_trimmed.eq_ignore_ascii_case("auto")
    {
        return false;
    }

    // Strip case-insensitive "wasapi/" prefix (UTF-8 safe); reject other mpv backends like "openal/...".
    let stripped = if mpv_trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("wasapi/"))
    {
        mpv_trimmed.get(7..).unwrap_or("").trim()
    } else if mpv_trimmed.contains('/') {
        return false;
    } else {
        mpv_trimmed
    };

    if stripped.is_empty() {
        return false;
    }

    let needle = stripped.to_ascii_lowercase();
    let haystack = endpoint_trimmed.to_ascii_lowercase();

    // Direct exact match (e.g. full "{0.0.0.00000000}.{guid}" passed through).
    if haystack == needle {
        return true;
    }

    // Isolate the `{guid}` segment from "{0.0.0.00000000}.{guid}" when present so the
    // fixed "{0.0.0.00000000}" render-endpoint prefix never falsely matches.
    let needle_guid_seg = needle
        .rsplit_once("}.{")
        .map(|(_, g)| format!("{{{g}"))
        .unwrap_or(needle);
    let needle_core = needle_guid_seg
        .trim_matches(|c| c == '{' || c == '}')
        .trim();
    if needle_core.is_empty() {
        return false;
    }
    let needle_braced = format!("{{{needle_core}}}");

    if let Some((_, ep_after)) = haystack.rsplit_once("}.{") {
        let ep_guid_seg = format!("{{{ep_after}");
        let ep_core = ep_guid_seg
            .trim_matches(|c| c == '{' || c == '}')
            .trim();
        ep_core == needle_core
            || ep_guid_seg.ends_with(&needle_braced)
            || ep_guid_seg.contains(&needle_braced)
    } else {
        let ep_core = haystack
            .trim_matches(|c| c == '{' || c == '}')
            .trim();
        ep_core == needle_core
            || haystack.ends_with(&needle_braced)
            || haystack.contains(&needle_braced)
    }
}

/// Selects the optimal hardware sample rate from `supported_rates` for a given `source_hz`
/// while preserving integer clock-family relationships wherever possible:
///
/// 1. Exact match (`r == source_hz`)
/// 2. Highest integer divisor (`source_hz % r == 0 && r < source_hz`)
/// 3. Lowest integer multiple (`r % source_hz == 0 && r > source_hz`)
/// 4. Highest supported hardware rate fallback
///
/// Returns `None` if `source_hz == 0` or `supported_rates` contains no positive rates.
pub fn select_nearest_integer_rate(source_hz: u32, supported_rates: &[u32]) -> Option<u32> {
    if source_hz == 0 {
        return None;
    }

    // 1. Exact bit-perfect clock match
    if supported_rates.iter().copied().any(|r| r == source_hz) {
        return Some(source_hz);
    }

    // 2. Highest integer divisor (same clock family, minimal integer decimation)
    if let Some(divisor) = supported_rates
        .iter()
        .copied()
        .filter(|&r| r > 0 && r < source_hz && source_hz % r == 0)
        .max()
    {
        return Some(divisor);
    }

    // 3. Lowest integer multiple (same clock family, minimal integer oversampling)
    if let Some(multiple) = supported_rates
        .iter()
        .copied()
        .filter(|&r| r > source_hz && r % source_hz == 0)
        .min()
    {
        return Some(multiple);
    }

    // 4. Highest supported hardware rate fallback
    supported_rates.iter().copied().filter(|&r| r > 0).max()
}

fn resolve_display_name(friendly_name_hint: &str, os_friendly_name: Option<String>) -> String {
    let hint = friendly_name_hint.trim();
    let os_name = os_friendly_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let generic_hint = hint.is_empty() || hint.eq_ignore_ascii_case("auto") || hint == "系统默认";

    if generic_hint {
        if let Some(name) = os_name {
            return name;
        }
    }
    if !hint.is_empty() {
        return hint.to_string();
    }
    os_name.unwrap_or_else(|| "系统默认".to_string())
}

fn fallback_capabilities(device_id: &str, device_name: String) -> DacCapabilities {
    DacCapabilities {
        device_id: device_id.to_string(),
        device_name,
        exclusive_supported: false,
        supported_sample_rates: Vec::new(),
        supported_bit_depths: Vec::new(),
        max_channels: 0,
        supports_multichannel: false,
        dop64_supported: false,
        dop128_supported: false,
        probed_at: Utc::now().timestamp(),
    }
}

#[cfg(any(windows, test))]
fn channel_masks_for(channels: u16) -> &'static [u32] {
    match channels {
        2 => &[KSAUDIO_SPEAKER_STEREO],
        6 => &[KSAUDIO_SPEAKER_5POINT1, KSAUDIO_SPEAKER_5POINT1_SURROUND],
        8 => &[KSAUDIO_SPEAKER_7POINT1_SURROUND, KSAUDIO_SPEAKER_7POINT1],
        _ => &[0],
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::marker::PhantomData;

    use chrono::Utc;
    use tracing::{debug, warn};
    use windows::core::{GUID, HRESULT, IUnknown, Interface};
    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize, STGM_READ,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;

    use super::{
        channel_masks_for, fallback_capabilities, match_mpv_device_guid, resolve_display_name,
        DacCapabilities, WaveFormatEx, WaveFormatExtensible, PROBE_BIT_DEPTHS, PROBE_CHANNELS,
        PROBE_SAMPLE_RATES,
    };

    /// `CLSID_MMDeviceEnumerator` (`BCDE0395-E52F-467C-8E3D-C4579291692E`).
    pub(super) const CLSID_MM_DEVICE_ENUMERATOR: GUID =
        GUID::from_u128(0xbcde0395_e52f_467c_8e3d_c4579291692e);

    /// `IID_IMMDeviceEnumerator` (`A95664D2-9614-4F35-A746-DE8DB63617E6`).
    pub(super) const IID_IMM_DEVICE_ENUMERATOR: GUID =
        GUID::from_u128(0xa95664d2_9614_4f35_a746_de8db63617e6);

    /// `IID_IAudioClient` (`1CB9AD4C-DBFA-4C32-B178-C2F568A703B2`).
    pub(super) const IID_IAUDIO_CLIENT: GUID =
        GUID::from_u128(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);

    /// `PKEY_Device_FriendlyName` (`{A45C254E-DF1C-4EFD-8020-67D146A850E0}, 14`).
    const PKEY_DEVICE_FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };

    /// `EDataFlow::eRender` (`0`).
    const E_DATA_FLOW_RENDER: i32 = 0;
    /// `ERole::eConsole` (`0`).
    const E_ROLE_CONSOLE: i32 = 0;
    /// `ERole::eMultimedia` (`1`).
    const E_ROLE_MULTIMEDIA: i32 = 1;
    /// `DEVICE_STATE_ACTIVE` (`0x00000001`).
    const DEVICE_STATE_ACTIVE: u32 = 0x0000_0001;
    /// `AUDCLNT_SHAREMODE_EXCLUSIVE` (`1`).
    const AUDCLNT_SHAREMODE_EXCLUSIVE: i32 = 1;

    /// `AUDCLNT_E_DEVICE_INVALIDATED` (`0x88890004`).
    const AUDCLNT_E_DEVICE_INVALIDATED: HRESULT = HRESULT(0x8889_0004_u32 as i32);
    /// `AUDCLNT_E_DEVICE_IN_USE` (`0x8889000A`).
    const AUDCLNT_E_DEVICE_IN_USE: HRESULT = HRESULT(0x8889_000A_u32 as i32);
    /// `AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED` (`0x8889000E`).
    const AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED: HRESULT = HRESULT(0x8889_000E_u32 as i32);

    // ========================================================================
    // Manual `#[repr(C)]` COM Vtables (MMDevice API + WASAPI `IAudioClient`)
    // ========================================================================

    #[repr(C)]
    pub(super) struct IUnknownVtbl {
        #[allow(dead_code)] // COM slot 0 (required for vtable ABI layout)
        pub query_interface: unsafe extern "system" fn(
            this: *mut c_void,
            riid: *const GUID,
            ppv_object: *mut *mut c_void,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 1 (required for vtable ABI layout)
        pub add_ref: unsafe extern "system" fn(this: *mut c_void) -> u32,
        pub release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    }

    /// `IMMDeviceEnumerator` (`IID A95664D2-9614-4F35-A746-DE8DB63617E6`).
    #[repr(C)]
    pub(super) struct IMMDeviceEnumeratorVtbl {
        #[allow(dead_code)] // COM slots 0..2 (IUnknown base)
        pub base: IUnknownVtbl,
        pub enum_audio_endpoints: unsafe extern "system" fn(
            this: *mut c_void,
            data_flow: i32,
            dw_state_mask: u32,
            pp_devices: *mut *mut c_void,
        ) -> HRESULT,
        pub get_default_audio_endpoint: unsafe extern "system" fn(
            this: *mut c_void,
            data_flow: i32,
            role: i32,
            pp_endpoint: *mut *mut c_void,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 5 (unused vtable slot)
        pub get_device: unsafe extern "system" fn(
            this: *mut c_void,
            pwstr_id: *const u16,
            pp_device: *mut *mut c_void,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 6 (unused vtable slot)
        pub register_endpoint_notification_callback:
            unsafe extern "system" fn(this: *mut c_void, p_client: *mut c_void) -> HRESULT,
        #[allow(dead_code)] // COM slot 7 (unused vtable slot)
        pub unregister_endpoint_notification_callback:
            unsafe extern "system" fn(this: *mut c_void, p_client: *mut c_void) -> HRESULT,
    }

    /// `IMMDeviceCollection` (`IID 0BD7A1BE-7A1A-44DB-8397-CC5392387B5E`).
    #[repr(C)]
    pub(super) struct IMMDeviceCollectionVtbl {
        #[allow(dead_code)] // COM slots 0..2 (IUnknown base)
        pub base: IUnknownVtbl,
        pub get_count:
            unsafe extern "system" fn(this: *mut c_void, pc_devices: *mut u32) -> HRESULT,
        pub item: unsafe extern "system" fn(
            this: *mut c_void,
            n_device: u32,
            pp_device: *mut *mut c_void,
        ) -> HRESULT,
    }

    /// `IMMDevice` (`IID D666063F-1587-4E43-81F1-B948E807363F`).
    #[repr(C)]
    pub(super) struct IMMDeviceVtbl {
        #[allow(dead_code)] // COM slots 0..2 (IUnknown base)
        pub base: IUnknownVtbl,
        pub activate: unsafe extern "system" fn(
            this: *mut c_void,
            iid: *const GUID,
            dw_cls_ctx: u32,
            p_activation_params: *const c_void,
            pp_interface: *mut *mut c_void,
        ) -> HRESULT,
        pub open_property_store: unsafe extern "system" fn(
            this: *mut c_void,
            stgm_access: u32,
            pp_properties: *mut *mut c_void,
        ) -> HRESULT,
        pub get_id:
            unsafe extern "system" fn(this: *mut c_void, ppstr_id: *mut *mut u16) -> HRESULT,
        #[allow(dead_code)] // COM slot 6 (unused vtable slot)
        pub get_state:
            unsafe extern "system" fn(this: *mut c_void, pdw_state: *mut u32) -> HRESULT,
    }

    /// `IAudioClient` (`IID 1CB9AD4C-DBFA-4C32-B178-C2F568A703B2`, slot 7 = `IsFormatSupported`).
    #[repr(C)]
    pub(super) struct IAudioClientVtbl {
        #[allow(dead_code)] // COM slots 0..2 (IUnknown base)
        pub base: IUnknownVtbl,
        #[allow(dead_code)] // COM slot 3 (unused vtable slot)
        pub initialize: unsafe extern "system" fn(
            this: *mut c_void,
            share_mode: i32,
            stream_flags: u32,
            hns_buffer_duration: i64,
            hns_periodicity: i64,
            p_format: *const c_void,
            audio_session_guid: *const GUID,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 4 (unused vtable slot)
        pub get_buffer_size:
            unsafe extern "system" fn(this: *mut c_void, p_num_buffer_frames: *mut u32) -> HRESULT,
        #[allow(dead_code)] // COM slot 5 (unused vtable slot)
        pub get_stream_latency:
            unsafe extern "system" fn(this: *mut c_void, phns_latency: *mut i64) -> HRESULT,
        #[allow(dead_code)] // COM slot 6 (unused vtable slot)
        pub get_current_padding:
            unsafe extern "system" fn(this: *mut c_void, p_num_padding_frames: *mut u32) -> HRESULT,
        /// COM slot 7: `IAudioClient::IsFormatSupported`.
        pub is_format_supported: unsafe extern "system" fn(
            this: *mut c_void,
            share_mode: i32,
            p_format: *const c_void,
            pp_closest_match: *mut *mut c_void,
        ) -> HRESULT,
        /// COM slot 8: `IAudioClient::GetMixFormat`.
        pub get_mix_format:
            unsafe extern "system" fn(this: *mut c_void, pp_device_format: *mut *mut c_void) -> HRESULT,
        #[allow(dead_code)] // COM slot 9 (unused vtable slot)
        pub get_device_period: unsafe extern "system" fn(
            this: *mut c_void,
            phns_default_device_period: *mut i64,
            phns_minimum_device_period: *mut i64,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 10 (unused vtable slot)
        pub start: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
        #[allow(dead_code)] // COM slot 11 (unused vtable slot)
        pub stop: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
        #[allow(dead_code)] // COM slot 12 (unused vtable slot)
        pub reset: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
        #[allow(dead_code)] // COM slot 13 (unused vtable slot)
        pub set_event_handle:
            unsafe extern "system" fn(this: *mut c_void, event_handle: *mut c_void) -> HRESULT,
        #[allow(dead_code)] // COM slot 14 (unused vtable slot)
        pub get_service: unsafe extern "system" fn(
            this: *mut c_void,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> HRESULT,
    }

    /// `IPropertyStore` (`IID 886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99`).
    #[repr(C)]
    pub(super) struct IPropertyStoreVtbl {
        #[allow(dead_code)] // COM slots 0..2 (IUnknown base)
        pub base: IUnknownVtbl,
        #[allow(dead_code)] // COM slot 3 (unused vtable slot)
        pub get_count: unsafe extern "system" fn(this: *mut c_void, c_props: *mut u32) -> HRESULT,
        #[allow(dead_code)] // COM slot 4 (unused vtable slot)
        pub get_at: unsafe extern "system" fn(
            this: *mut c_void,
            i_prop: u32,
            p_key: *mut PROPERTYKEY,
        ) -> HRESULT,
        pub get_value: unsafe extern "system" fn(
            this: *mut c_void,
            key: *const PROPERTYKEY,
            pv: *mut PROPVARIANT,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 6 (unused vtable slot)
        pub set_value: unsafe extern "system" fn(
            this: *mut c_void,
            key: *const PROPERTYKEY,
            propvar: *const PROPVARIANT,
        ) -> HRESULT,
        #[allow(dead_code)] // COM slot 7 (unused vtable slot)
        pub commit: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
    }

    // ========================================================================
    // RAII Guards for COM Lifetime, Pointers, CoTaskMem Strings & PROPVARIANT
    // ========================================================================

    struct ComInitGuard {
        should_uninit: bool,
    }

    impl ComInitGuard {
        fn init() -> Result<Self, HRESULT> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // Calling thread already uses STA; COM works without calling CoUninitialize.
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(hr)
            }
        }
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct ComPtr<V> {
        ptr: *mut c_void,
        _marker: PhantomData<*const V>,
    }

    impl<V> ComPtr<V> {
        unsafe fn from_raw(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self {
                    ptr,
                    _marker: PhantomData,
                })
            }
        }

        #[inline]
        fn as_raw(&self) -> *mut c_void {
            self.ptr
        }

        #[inline]
        unsafe fn vtbl(&self) -> &V {
            &**(self.ptr as *const *const V)
        }
    }

    impl<V> Drop for ComPtr<V> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe {
                    let unknown_vtbl = &**(self.ptr as *const *const IUnknownVtbl);
                    (unknown_vtbl.release)(self.ptr);
                }
                self.ptr = std::ptr::null_mut();
            }
        }
    }

    struct CoTaskMemWstr(*mut u16);

    impl CoTaskMemWstr {
        fn to_string_lossy(&self) -> String {
            if self.0.is_null() {
                return String::new();
            }
            unsafe { pwstr_to_string(self.0) }
        }
    }

    impl Drop for CoTaskMemWstr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CoTaskMemFree(Some(self.0 as *const c_void));
                }
                self.0 = std::ptr::null_mut();
            }
        }
    }

    #[derive(Default)]
    struct PropVariantGuard(PROPVARIANT);

    impl PropVariantGuard {
        fn as_lpwstr(&self) -> Option<String> {
            unsafe {
                let inner = &*self.0.Anonymous.Anonymous;
                if inner.vt == VT_LPWSTR {
                    let pwstr = inner.Anonymous.pwszVal;
                    if !pwstr.is_null() {
                        return Some(pwstr_to_string(pwstr.0));
                    }
                }
            }
            None
        }
    }

    impl Drop for PropVariantGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = PropVariantClear(&mut self.0);
            }
        }
    }

    unsafe fn pwstr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while len < 4096 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        String::from_utf16_lossy(slice)
    }

    // ========================================================================
    // WASAPI Endpoint Discovery & Exclusive Format Probing
    // ========================================================================

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ProbeVerdict {
        Supported,
        Unsupported,
        ExclusiveUnavailable,
    }

    fn create_device_enumerator() -> Option<ComPtr<IMMDeviceEnumeratorVtbl>> {
        let unknown: IUnknown =
            unsafe { CoCreateInstance(&CLSID_MM_DEVICE_ENUMERATOR, None, CLSCTX_ALL) }
                .map_err(|err| {
                    warn!("CoCreateInstance(MMDeviceEnumerator) failed: {err}");
                    err
                })
                .ok()?;

        let mut raw_enum: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { unknown.query(&IID_IMM_DEVICE_ENUMERATOR, &mut raw_enum) };
        if hr != S_OK {
            warn!(
                "QueryInterface(IMMDeviceEnumerator) failed: 0x{:08X}",
                hr.0 as u32
            );
            return None;
        }

        unsafe { ComPtr::<IMMDeviceEnumeratorVtbl>::from_raw(raw_enum) }
    }

    fn get_default_render_device(
        enumerator: &ComPtr<IMMDeviceEnumeratorVtbl>,
    ) -> Option<ComPtr<IMMDeviceVtbl>> {
        let mut raw_dev: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            (enumerator.vtbl().get_default_audio_endpoint)(
                enumerator.as_raw(),
                E_DATA_FLOW_RENDER,
                E_ROLE_MULTIMEDIA,
                &mut raw_dev,
            )
        };
        if hr == S_OK {
            if let Some(dev) = unsafe { ComPtr::<IMMDeviceVtbl>::from_raw(raw_dev) } {
                return Some(dev);
            }
        }

        let mut raw_console: *mut c_void = std::ptr::null_mut();
        let hr_console = unsafe {
            (enumerator.vtbl().get_default_audio_endpoint)(
                enumerator.as_raw(),
                E_DATA_FLOW_RENDER,
                E_ROLE_CONSOLE,
                &mut raw_console,
            )
        };
        if hr_console == S_OK {
            unsafe { ComPtr::<IMMDeviceVtbl>::from_raw(raw_console) }
        } else {
            debug!(
                "GetDefaultAudioEndpoint(eRender, eMultimedia/eConsole) failed: 0x{:08X} / 0x{:08X}",
                hr.0 as u32,
                hr_console.0 as u32
            );
            None
        }
    }

    fn read_device_endpoint_id(device: &ComPtr<IMMDeviceVtbl>) -> Option<String> {
        let mut raw_id: *mut u16 = std::ptr::null_mut();
        let hr = unsafe { (device.vtbl().get_id)(device.as_raw(), &mut raw_id) };
        if hr != S_OK || raw_id.is_null() {
            return None;
        }
        let guard = CoTaskMemWstr(raw_id);
        let id = guard.to_string_lossy();
        if id.is_empty() { None } else { Some(id) }
    }

    fn read_device_friendly_name(device: &ComPtr<IMMDeviceVtbl>) -> Option<String> {
        let mut raw_store: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            (device.vtbl().open_property_store)(device.as_raw(), STGM_READ.0, &mut raw_store)
        };
        if hr != S_OK {
            return None;
        }
        let store = unsafe { ComPtr::<IPropertyStoreVtbl>::from_raw(raw_store) }?;

        let mut pv = PropVariantGuard::default();
        let hr_val = unsafe {
            (store.vtbl().get_value)(store.as_raw(), &PKEY_DEVICE_FRIENDLY_NAME, &mut pv.0)
        };
        if hr_val != S_OK {
            return None;
        }

        pv.as_lpwstr()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn find_matching_render_device(
        enumerator: &ComPtr<IMMDeviceEnumeratorVtbl>,
        mpv_device_id: &str,
    ) -> Option<ComPtr<IMMDeviceVtbl>> {
        let mut raw_collection: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            (enumerator.vtbl().enum_audio_endpoints)(
                enumerator.as_raw(),
                E_DATA_FLOW_RENDER,
                DEVICE_STATE_ACTIVE,
                &mut raw_collection,
            )
        };
        if hr != S_OK {
            warn!(
                "EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) failed: 0x{:08X}",
                hr.0 as u32
            );
            return None;
        }
        let collection = unsafe { ComPtr::<IMMDeviceCollectionVtbl>::from_raw(raw_collection) }?;

        let mut count: u32 = 0;
        let hr_count = unsafe { (collection.vtbl().get_count)(collection.as_raw(), &mut count) };
        if hr_count != S_OK {
            warn!(
                "IMMDeviceCollection::GetCount failed: 0x{:08X}",
                hr_count.0 as u32
            );
            return None;
        }

        for idx in 0..count {
            let mut raw_dev: *mut c_void = std::ptr::null_mut();
            let hr_item =
                unsafe { (collection.vtbl().item)(collection.as_raw(), idx, &mut raw_dev) };
            if hr_item != S_OK {
                continue;
            }
            let Some(device) = (unsafe { ComPtr::<IMMDeviceVtbl>::from_raw(raw_dev) }) else {
                continue;
            };
            if let Some(endpoint_id) = read_device_endpoint_id(&device) {
                if match_mpv_device_guid(mpv_device_id, &endpoint_id) {
                    return Some(device);
                }
            }
        }

        debug!(
            mpv_device_id,
            endpoint_count = count,
            "No active WASAPI render endpoint matched mpv device ID"
        );
        None
    }

    fn check_format_ptr(
        client: &ComPtr<IAudioClientVtbl>,
        format_ptr: *const c_void,
    ) -> ProbeVerdict {
        // CRITICAL: In AUDCLNT_SHAREMODE_EXCLUSIVE (1), `ppClosestMatch` MUST be null.
        let hr = unsafe {
            (client.vtbl().is_format_supported)(
                client.as_raw(),
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                format_ptr,
                std::ptr::null_mut(),
            )
        };

        if hr == S_OK {
            ProbeVerdict::Supported
        } else if hr == AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED
            || hr == AUDCLNT_E_DEVICE_INVALIDATED
            || hr == AUDCLNT_E_DEVICE_IN_USE
        {
            ProbeVerdict::ExclusiveUnavailable
        } else {
            ProbeVerdict::Unsupported
        }
    }

    /// Reads the OS mix-format channel count (`WAVEFORMATEX::nChannels`) as a non-intrusive
    /// fallback when `IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE)` is temporarily blocked
    /// because an exclusive stream is already open on the endpoint.
    fn read_mix_format_channels(client: &ComPtr<IAudioClientVtbl>) -> Option<u16> {
        struct CoTaskMemRaw(*mut c_void);
        impl Drop for CoTaskMemRaw {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        CoTaskMemFree(Some(self.0 as *const c_void));
                    }
                    self.0 = std::ptr::null_mut();
                }
            }
        }

        let mut raw_fmt: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { (client.vtbl().get_mix_format)(client.as_raw(), &mut raw_fmt) };
        if hr != S_OK || raw_fmt.is_null() {
            return None;
        }
        let _guard = CoTaskMemRaw(raw_fmt);
        let wf = unsafe { std::ptr::read_unaligned(raw_fmt as *const WaveFormatEx) };
        let ch = wf.n_channels;
        if ch > 0 { Some(ch) } else { None }
    }

    fn check_pcm_format(
        client: &ComPtr<IAudioClientVtbl>,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
    ) -> ProbeVerdict {
        let masks = channel_masks_for(channels);

        match bit_depth {
            16 => {
                for &mask in masks {
                    let fmt = WaveFormatExtensible::new_pcm(channels, sample_rate, 16, 16, mask);
                    match check_format_ptr(client, (&fmt as *const WaveFormatExtensible).cast()) {
                        ProbeVerdict::Supported => return ProbeVerdict::Supported,
                        ProbeVerdict::ExclusiveUnavailable => {
                            return ProbeVerdict::ExclusiveUnavailable;
                        }
                        ProbeVerdict::Unsupported => {}
                    }
                }
                if channels == 2 {
                    let legacy = WaveFormatEx::new_pcm(channels, sample_rate, 16);
                    return check_format_ptr(client, (&legacy as *const WaveFormatEx).cast());
                }
                ProbeVerdict::Unsupported
            }
            24 => {
                // Probe BOTH packed 24-in-24 (wBitsPerSample=24, nBlockAlign=ch*3)
                // AND usbaudio2.sys 24-in-32 (wBitsPerSample=32, wValidBitsPerSample=24, nBlockAlign=ch*4).
                for &mask in masks {
                    let packed_24 =
                        WaveFormatExtensible::new_pcm(channels, sample_rate, 24, 24, mask);
                    match check_format_ptr(
                        client,
                        (&packed_24 as *const WaveFormatExtensible).cast(),
                    ) {
                        ProbeVerdict::Supported => return ProbeVerdict::Supported,
                        ProbeVerdict::ExclusiveUnavailable => {
                            return ProbeVerdict::ExclusiveUnavailable;
                        }
                        ProbeVerdict::Unsupported => {}
                    }

                    let container_24_in_32 =
                        WaveFormatExtensible::new_pcm(channels, sample_rate, 32, 24, mask);
                    match check_format_ptr(
                        client,
                        (&container_24_in_32 as *const WaveFormatExtensible).cast(),
                    ) {
                        ProbeVerdict::Supported => return ProbeVerdict::Supported,
                        ProbeVerdict::ExclusiveUnavailable => {
                            return ProbeVerdict::ExclusiveUnavailable;
                        }
                        ProbeVerdict::Unsupported => {}
                    }
                }
                ProbeVerdict::Unsupported
            }
            32 => {
                for &mask in masks {
                    let fmt = WaveFormatExtensible::new_pcm(channels, sample_rate, 32, 32, mask);
                    match check_format_ptr(client, (&fmt as *const WaveFormatExtensible).cast()) {
                        ProbeVerdict::Supported => return ProbeVerdict::Supported,
                        ProbeVerdict::ExclusiveUnavailable => {
                            return ProbeVerdict::ExclusiveUnavailable;
                        }
                        ProbeVerdict::Unsupported => {}
                    }
                }
                ProbeVerdict::Unsupported
            }
            _ => ProbeVerdict::Unsupported,
        }
    }

    pub(super) fn probe_wasapi_exclusive(
        normalized_id: &str,
        friendly_name_hint: &str,
    ) -> (DacCapabilities, bool) {
        let _com = match ComInitGuard::init() {
            Ok(guard) => guard,
            Err(hr) => {
                warn!("CoInitializeEx failed during DAC probe: 0x{:08X}", hr.0 as u32);
                return (
                    fallback_capabilities(
                        normalized_id,
                        resolve_display_name(friendly_name_hint, None),
                    ),
                    false,
                );
            }
        };

        let Some(enumerator) = create_device_enumerator() else {
            return (
                fallback_capabilities(
                    normalized_id,
                    resolve_display_name(friendly_name_hint, None),
                ),
                false,
            );
        };

        let device = if normalized_id == "auto" {
            get_default_render_device(&enumerator)
        } else {
            find_matching_render_device(&enumerator, normalized_id)
        };

        let Some(device) = device else {
            return (
                fallback_capabilities(
                    normalized_id,
                    resolve_display_name(friendly_name_hint, None),
                ),
                false,
            );
        };

        let os_friendly_name = read_device_friendly_name(&device);
        let device_name = resolve_display_name(friendly_name_hint, os_friendly_name);

        let mut raw_client: *mut c_void = std::ptr::null_mut();
        let hr_act = unsafe {
            (device.vtbl().activate)(
                device.as_raw(),
                &IID_IAUDIO_CLIENT,
                CLSCTX_ALL.0,
                std::ptr::null(),
                &mut raw_client,
            )
        };
        if hr_act != S_OK {
            warn!(
                device_id = normalized_id,
                "IMMDevice::Activate(IAudioClient) failed: 0x{:08X}",
                hr_act.0 as u32
            );
            return (fallback_capabilities(normalized_id, device_name), false);
        }
        let Some(audio_client) = (unsafe { ComPtr::<IAudioClientVtbl>::from_raw(raw_client) })
        else {
            return (fallback_capabilities(normalized_id, device_name), false);
        };

        let mut supported_sample_rates: Vec<u32> = Vec::new();
        let mut supported_bit_depths: Vec<u16> = Vec::new();
        let mut max_channels: u16 = 0;
        let mut dop64_supported = false;
        let mut dop128_supported = false;
        let mut exclusive_blocked = false;

        // Phase 1: Stereo (2ch) full matrix across all canonical sample rates & bit depths.
        'stereo: for &hz in PROBE_SAMPLE_RATES {
            let mut rate_ok = false;
            for &bits in PROBE_BIT_DEPTHS {
                match check_pcm_format(&audio_client, hz, bits, 2) {
                    ProbeVerdict::Supported => {
                        rate_ok = true;
                        if !supported_bit_depths.contains(&bits) {
                            supported_bit_depths.push(bits);
                        }
                        max_channels = max_channels.max(2);
                        if bits == 24 {
                            if hz == 176_400 {
                                dop64_supported = true;
                            } else if hz == 352_800 {
                                dop128_supported = true;
                            }
                        }
                    }
                    ProbeVerdict::ExclusiveUnavailable => {
                        exclusive_blocked = true;
                        break 'stereo;
                    }
                    ProbeVerdict::Unsupported => {}
                }
            }
            if rate_ok {
                supported_sample_rates.push(hz);
            }
        }

        // Phase 2: Multichannel (6ch / 8ch) capability probing.
        if !exclusive_blocked {
            for &ch in PROBE_CHANNELS {
                if ch <= 2 {
                    continue;
                }

                let mut ch_rates: Vec<u32> = Vec::with_capacity(PROBE_SAMPLE_RATES.len());
                for &pref in &[48_000_u32, 44_100, 96_000, 192_000] {
                    if !ch_rates.contains(&pref) {
                        ch_rates.push(pref);
                    }
                }
                for &hz in PROBE_SAMPLE_RATES {
                    if !ch_rates.contains(&hz) {
                        ch_rates.push(hz);
                    }
                }

                let stereo_had_rates = !supported_sample_rates.is_empty();
                'ch_probe: for &hz in &ch_rates {
                    let mut rate_ok = false;
                    for &bits in PROBE_BIT_DEPTHS {
                        match check_pcm_format(&audio_client, hz, bits, ch) {
                            ProbeVerdict::Supported => {
                                rate_ok = true;
                                max_channels = max_channels.max(ch);
                                if !supported_bit_depths.contains(&bits) {
                                    supported_bit_depths.push(bits);
                                }
                                if stereo_had_rates {
                                    break 'ch_probe;
                                }
                            }
                            ProbeVerdict::ExclusiveUnavailable => {
                                exclusive_blocked = true;
                                break 'ch_probe;
                            }
                            ProbeVerdict::Unsupported => {}
                        }
                    }
                    if rate_ok && !supported_sample_rates.contains(&hz) {
                        supported_sample_rates.push(hz);
                    }
                }

                if exclusive_blocked {
                    break;
                }
            }
        }

        if exclusive_blocked && max_channels == 0 {
            if let Some(mix_ch) = read_mix_format_channels(&audio_client) {
                max_channels = mix_ch;
            }
        }

        supported_sample_rates.sort_unstable();
        supported_sample_rates.dedup();
        supported_bit_depths.sort_unstable();
        supported_bit_depths.dedup();

        let exclusive_supported = !supported_sample_rates.is_empty();
        let supports_multichannel = max_channels > 2;
        let transient_exclusive_busy = exclusive_blocked && !exclusive_supported;

        debug!(
            device_id = normalized_id,
            device_name = %device_name,
            exclusive_supported,
            transient_exclusive_busy,
            rates = ?supported_sample_rates,
            bit_depths = ?supported_bit_depths,
            max_channels,
            dop64_supported,
            dop128_supported,
            "Probed WASAPI Exclusive DAC capabilities"
        );

        (
            DacCapabilities {
                device_id: normalized_id.to_string(),
                device_name,
                exclusive_supported,
                supported_sample_rates,
                supported_bit_depths,
                max_channels,
                supports_multichannel,
                dop64_supported,
                dop128_supported,
                probed_at: Utc::now().timestamp(),
            },
            transient_exclusive_busy,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_format_extensible_layout_is_40_bytes_and_channel_mask_at_offset_20() {
        assert_eq!(wave_format_extensible_size(), 40);
        assert_eq!(std::mem::size_of::<WaveFormatEx>(), 18);
        assert_eq!(std::mem::size_of::<RawGuid>(), 16);
        assert_eq!(std::mem::size_of::<WaveFormatExtensible>(), 40);

        let packed_24 = WaveFormatExtensible::new_pcm(2, 176_400, 24, 24, KSAUDIO_SPEAKER_STEREO);
        let base = std::ptr::addr_of!(packed_24) as usize;
        let valid_bits_off = std::ptr::addr_of!(packed_24.w_valid_bits_per_sample) as usize - base;
        let channel_mask_off = std::ptr::addr_of!(packed_24.dw_channel_mask) as usize - base;
        let sub_format_off = std::ptr::addr_of!(packed_24.sub_format) as usize - base;

        assert_eq!(valid_bits_off, 18);
        assert_eq!(channel_mask_off, 20);
        assert_eq!(sub_format_off, 24);

        let tag = packed_24.format.w_format_tag;
        let channels = packed_24.format.n_channels;
        let rate = packed_24.format.n_samples_per_sec;
        let avg_bps = packed_24.format.n_avg_bytes_per_sec;
        let block_align = packed_24.format.n_block_align;
        let container_bits = packed_24.format.w_bits_per_sample;
        let cb_size = packed_24.format.cb_size;
        let valid_bits = packed_24.w_valid_bits_per_sample;
        let channel_mask = packed_24.dw_channel_mask;
        let sub_format = packed_24.sub_format;

        assert_eq!(tag, WAVE_FORMAT_EXTENSIBLE);
        assert_eq!(channels, 2);
        assert_eq!(rate, 176_400);
        assert_eq!(block_align, 6);
        assert_eq!(avg_bps, 176_400 * 6);
        assert_eq!(container_bits, 24);
        assert_eq!(cb_size, 22);
        assert_eq!(valid_bits, 24);
        assert_eq!(channel_mask, KSAUDIO_SPEAKER_STEREO);
        assert_eq!(sub_format, KSDATAFORMAT_SUBTYPE_PCM);

        // Verify usbaudio2.sys 24-in-32 container descriptor.
        let padded_24 = WaveFormatExtensible::new_pcm(2, 352_800, 32, 24, KSAUDIO_SPEAKER_STEREO);
        let p_block_align = padded_24.format.n_block_align;
        let p_avg_bps = padded_24.format.n_avg_bytes_per_sec;
        let p_container_bits = padded_24.format.w_bits_per_sample;
        let p_valid_bits = padded_24.w_valid_bits_per_sample;
        assert_eq!(p_block_align, 8);
        assert_eq!(p_avg_bps, 352_800 * 8);
        assert_eq!(p_container_bits, 32);
        assert_eq!(p_valid_bits, 24);

        // Verify speaker masks match expected channel popcounts.
        for &ch in PROBE_CHANNELS {
            for &mask in channel_masks_for(ch) {
                assert_eq!(mask.count_ones(), ch as u32);
            }
        }
    }

    #[test]
    fn match_mpv_device_guid_handles_wasapi_prefixes_case_and_edge_cases() {
        let endpoint = "{0.0.0.00000000}.{0895ce88-1234-4abc-9def-0123456789ab}";

        assert!(match_mpv_device_guid(
            "wasapi/{0895ce88-1234-4abc-9def-0123456789ab}",
            endpoint
        ));
        assert!(match_mpv_device_guid(
            "WASAPI/{0895CE88-1234-4ABC-9DEF-0123456789AB}",
            endpoint
        ));
        assert!(match_mpv_device_guid(
            "wasapi/0895ce88-1234-4abc-9def-0123456789ab",
            endpoint
        ));
        assert!(match_mpv_device_guid(
            "wasapi/{0.0.0.00000000}.{0895ce88-1234-4abc-9def-0123456789ab}",
            endpoint
        ));
        assert!(match_mpv_device_guid(endpoint, endpoint));
        assert!(match_mpv_device_guid(
            "wasapi/{usb-dac-01}",
            "{0.0.0.00000000}.{usb-dac-01}"
        ));

        // Reject default/empty/malformed/other-backend/prefix-only inputs.
        assert!(!match_mpv_device_guid("auto", endpoint));
        assert!(!match_mpv_device_guid("AUTO", endpoint));
        assert!(!match_mpv_device_guid("", endpoint));
        assert!(!match_mpv_device_guid("wasapi/", endpoint));
        assert!(!match_mpv_device_guid("wasapi/{}", endpoint));
        assert!(!match_mpv_device_guid("wasapi/{0895ce88}", endpoint));
        assert!(!match_mpv_device_guid("wasapi/{0.0.0.00000000}", endpoint));
        assert!(!match_mpv_device_guid(
            "openal/{0895ce88-1234-4abc-9def-0123456789ab}",
            endpoint
        ));
        assert!(!match_mpv_device_guid(
            "wasapi/{ffffffff-ffff-ffff-ffff-ffffffffffff}",
            endpoint
        ));
        assert!(!match_mpv_device_guid(
            "wasapi/{0895ce88-1234-4abc-9def-0123456789ab}",
            ""
        ));
        // Non-ASCII multi-byte UTF-8 strings must never panic on prefix check.
        assert!(!match_mpv_device_guid("中文音频设备名称", endpoint));
    }

    #[test]
    fn select_nearest_integer_rate_follows_exact_divisor_multiple_highest_precedence() {
        let dac_192 = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

        // 1. Exact match
        assert_eq!(select_nearest_integer_rate(44_100, &dac_192), Some(44_100));
        assert_eq!(select_nearest_integer_rate(96_000, &dac_192), Some(96_000));
        assert_eq!(
            select_nearest_integer_rate(192_000, &dac_192),
            Some(192_000)
        );

        // 2. Highest integer divisor (same clock family, before integer multiple)
        assert_eq!(
            select_nearest_integer_rate(384_000, &dac_192),
            Some(192_000)
        );
        assert_eq!(
            select_nearest_integer_rate(352_800, &dac_192),
            Some(176_400)
        );
        assert_eq!(
            select_nearest_integer_rate(768_000, &dac_192),
            Some(192_000)
        );
        assert_eq!(
            select_nearest_integer_rate(96_000, &[44_100, 48_000, 192_000]),
            Some(48_000)
        );

        // 3. Lowest integer multiple when no exact match or integer divisor exists
        assert_eq!(
            select_nearest_integer_rate(44_100, &[352_800, 176_400, 88_200]),
            Some(88_200)
        );
        assert_eq!(
            select_nearest_integer_rate(48_000, &[192_000, 96_000]),
            Some(96_000)
        );

        // 4. Highest supported rate fallback when no integer relationship exists
        assert_eq!(
            select_nearest_integer_rate(44_100, &[48_000, 96_000, 192_000]),
            Some(192_000)
        );

        // Edge cases: empty / zero inputs / unsorted duplicates with zero
        assert_eq!(select_nearest_integer_rate(44_100, &[]), None);
        assert_eq!(select_nearest_integer_rate(44_100, &[0, 0]), None);
        assert_eq!(select_nearest_integer_rate(0, &dac_192), None);
        assert_eq!(
            select_nearest_integer_rate(352_800, &[0, 88_200, 176_400, 44_100, 176_400]),
            Some(176_400)
        );
    }

    #[test]
    fn dac_capabilities_serde_camel_case_roundtrip() {
        let caps = DacCapabilities {
            device_id: "wasapi/{usb-dac-01}".to_string(),
            device_name: "Reference USB DAC".to_string(),
            exclusive_supported: true,
            supported_sample_rates: vec![44_100, 48_000, 176_400, 352_800],
            supported_bit_depths: vec![16, 24, 32],
            max_channels: 2,
            supports_multichannel: false,
            dop64_supported: true,
            dop128_supported: true,
            probed_at: 1_735_000_000,
        };

        let json = serde_json::to_string(&caps).expect("serialize DacCapabilities");
        for expected_key in [
            "\"deviceId\"",
            "\"deviceName\"",
            "\"exclusiveSupported\"",
            "\"supportedSampleRates\"",
            "\"supportedBitDepths\"",
            "\"maxChannels\"",
            "\"supportsMultichannel\"",
            "\"dop64Supported\"",
            "\"dop128Supported\"",
            "\"probedAt\"",
        ] {
            assert!(
                json.contains(expected_key),
                "missing camelCase key {expected_key} in {json}"
            );
        }

        let decoded: DacCapabilities =
            serde_json::from_str(&json).expect("deserialize DacCapabilities");
        assert_eq!(decoded, caps);
    }

    #[test]
    fn probe_cache_caches_results_and_clear_resets_cache() {
        let fake_id = "wasapi/{deadbeef-0000-4000-8000-000000000001}";
        let first = probe_dac_capabilities(fake_id, "Synthetic Unplugged DAC");
        assert_eq!(first.device_id, fake_id);
        assert_eq!(first.device_name, "Synthetic Unplugged DAC");
        assert!(!first.exclusive_supported);
        assert!(first.supported_sample_rates.is_empty());
        assert_eq!(first.max_channels, 0);
        assert!(!first.supports_multichannel);
        assert!(!first.dop64_supported);
        assert!(!first.dop128_supported);

        let second = probe_dac_capabilities(fake_id, "Ignored Hint On Cache Hit");
        assert_eq!(second, first);

        clear_dac_caps_cache();
        let cache = DAC_CAPS_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(!cache.contains_key(&fake_id.to_ascii_lowercase()));
    }

    #[test]
    fn probe_default_auto_device_maintains_invariants() {
        let caps = probe_dac_capabilities("auto", "");
        assert_eq!(caps.device_id, "auto");
        assert!(!caps.device_name.is_empty());
        assert!(caps.probed_at > 0);
        assert_eq!(caps.exclusive_supported, !caps.supported_sample_rates.is_empty());
        assert_eq!(caps.supports_multichannel, caps.max_channels > 2);
        if caps.dop64_supported {
            assert!(caps.supported_sample_rates.contains(&176_400));
            assert!(caps.supported_bit_depths.contains(&24));
        }
        if caps.dop128_supported {
            assert!(caps.supported_sample_rates.contains(&352_800));
            assert!(caps.supported_bit_depths.contains(&24));
        }
    }

    #[cfg(windows)]
    #[test]
    fn com_guids_and_audio_client_vtable_slot_7_are_exact() {
        assert_eq!(
            win::CLSID_MM_DEVICE_ENUMERATOR.to_u128(),
            0xbcde0395_e52f_467c_8e3d_c4579291692e
        );
        assert_eq!(
            win::IID_IMM_DEVICE_ENUMERATOR.to_u128(),
            0xa95664d2_9614_4f35_a746_de8db63617e6
        );
        assert_eq!(
            win::IID_IAUDIO_CLIENT.to_u128(),
            0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2
        );

        let uninit = std::mem::MaybeUninit::<win::IAudioClientVtbl>::uninit();
        let base = uninit.as_ptr() as usize;
        let slot7 = unsafe { std::ptr::addr_of!((*uninit.as_ptr()).is_format_supported) as usize };
        let slot8 = unsafe { std::ptr::addr_of!((*uninit.as_ptr()).get_mix_format) as usize };
        assert_eq!(slot7 - base, 7 * std::mem::size_of::<usize>());
        assert_eq!(slot8 - base, 8 * std::mem::size_of::<usize>());

        let enum_uninit = std::mem::MaybeUninit::<win::IMMDeviceEnumeratorVtbl>::uninit();
        let enum_base = enum_uninit.as_ptr() as usize;
        let slot3 = unsafe {
            std::ptr::addr_of!((*enum_uninit.as_ptr()).enum_audio_endpoints) as usize
        };
        let slot4 = unsafe {
            std::ptr::addr_of!((*enum_uninit.as_ptr()).get_default_audio_endpoint) as usize
        };
        assert_eq!(slot3 - enum_base, 3 * std::mem::size_of::<usize>());
        assert_eq!(slot4 - enum_base, 4 * std::mem::size_of::<usize>());

        let dev_uninit = std::mem::MaybeUninit::<win::IMMDeviceVtbl>::uninit();
        let dev_base = dev_uninit.as_ptr() as usize;
        let dev_activate =
            unsafe { std::ptr::addr_of!((*dev_uninit.as_ptr()).activate) as usize };
        let dev_prop =
            unsafe { std::ptr::addr_of!((*dev_uninit.as_ptr()).open_property_store) as usize };
        let dev_id = unsafe { std::ptr::addr_of!((*dev_uninit.as_ptr()).get_id) as usize };
        assert_eq!(dev_activate - dev_base, 3 * std::mem::size_of::<usize>());
        assert_eq!(dev_prop - dev_base, 4 * std::mem::size_of::<usize>());
        assert_eq!(dev_id - dev_base, 5 * std::mem::size_of::<usize>());
    }
}
