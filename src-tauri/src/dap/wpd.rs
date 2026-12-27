use std::collections::HashMap;
#[cfg(not(windows))]
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
use crate::dap::SyncFileItem;
use crate::error::AppError;
#[cfg(not(windows))]
use crate::error::AppResult;
#[cfg(not(windows))]
use crate::models::{
    CachedDapTrackMeta, DapDeviceInfo, DapFolderEntry, DapUpdateAlbumRequest, DapUpdateTrackRequest,
};
use crate::models::{DapAlbum, DapTrack};

pub const WPD_DEVICE_PREFIX: &str = "wpd::";

/// Returns `true` when a WPD/MTP error indicates the device data channel is unreachable or
/// disconnected (such as `HRESULT 0x80070141` / `ERROR_DEVICE_UNREACHABLE`), so background
/// enrichment can stop issuing further WPD file transfers immediately.
pub fn is_wpd_transport_unavailable_error(err: &AppError) -> bool {
    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    lower.contains("0x80070141")
        || lower.contains("80070141")
        || lower.contains("0x8007001f")
        || lower.contains("0x80070490")
        || lower.contains("unreachable")
        || lower.contains("disconnected")
        || lower.contains("device_unreachable")
        || msg.contains("无法连接至设备")
        || msg.contains("无法连接到设备")
        || msg.contains("设备未连接")
}

#[derive(Debug, Clone)]
pub struct WpdCoverCandidate {
    pub object_id: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub modified_at: i64,
    pub priority: u8,
}

/// Snapshot-derived path hint allowing WPD deletion to recover transparently when Android MTP
/// reassigns volatile session `ObjectID`s across USB reconnects or `MediaProvider` re-indexing.
#[derive(Debug, Clone)]
pub struct WpdDeleteTargetHint {
    pub object_id: String,
    pub storage_id: String,
    pub storage_name: String,
    pub relative_path: String,
    pub is_dir: bool,
}

pub struct WpdScanOutput {
    pub albums: Vec<DapAlbum>,
    pub tracks: Vec<DapTrack>,
    pub total_music_bytes: u64,
    pub hidden_junk_count: u32,
    pub hidden_junk_bytes: u64,
    pub junk_object_ids: Vec<String>,
    pub pending_covers: HashMap<String, Vec<WpdCoverCandidate>>,
}

pub fn encode_wpd_device_id(pnp_id: &str) -> String {
    format!("{WPD_DEVICE_PREFIX}{pnp_id}")
}

pub fn decode_wpd_pnp_id(device_id: &str) -> Option<&str> {
    device_id.strip_prefix(WPD_DEVICE_PREFIX)
}

/// Filter out Windows WPD shadow mass-storage devices (`wpdbusenum`/`usbstor`) and Apple PTP (`vid_05ac`).
pub fn should_skip_wpd_pnp_id(pnp_id: &str) -> bool {
    let lower = pnp_id.to_ascii_lowercase();
    lower.contains("wpdbusenum") || lower.contains("usbstor") || lower.contains("vid_05ac")
}

#[cfg(windows)]
mod win_impl {
    use std::collections::{HashMap, HashSet};
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::mem::ManuallyDrop;
    use std::path::{Path, PathBuf};
    use std::time::UNIX_EPOCH;

    use tracing::{debug, warn};
    use uuid::Uuid;
    use windows::core::{GUID, HRESULT, Interface, PCWSTR, PWSTR};
    use windows::Win32::Devices::PortableDevices::{
        IEnumPortableDeviceObjectIDs, IPortableDevice, IPortableDeviceContent,
        IPortableDeviceDataStream, IPortableDeviceKeyCollection, IPortableDeviceManager,
        IPortableDevicePropVariantCollection, IPortableDeviceProperties, IPortableDeviceValues,
        PORTABLE_DEVICE_DELETE_NO_RECURSION, PORTABLE_DEVICE_DELETE_WITH_RECURSION, PortableDevice,
        PortableDeviceFTM, PortableDeviceKeyCollection, PortableDeviceManager,
        PortableDevicePropVariantCollection, PortableDeviceValues, WPD_AUDIO_BITRATE, WPD_AUDIO_BIT_DEPTH, WPD_AUDIO_CHANNEL_COUNT,
        WPD_CLIENT_MAJOR_VERSION, WPD_CLIENT_MINOR_VERSION, WPD_CLIENT_NAME, WPD_CLIENT_REVISION,
        WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, WPD_CONTENT_TYPE_AUDIO, WPD_CONTENT_TYPE_FOLDER,
        WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_CONTENT_TYPE_GENERIC_FILE, WPD_CONTENT_TYPE_IMAGE,
        WPD_DEVICE_FRIENDLY_NAME, WPD_DEVICE_MANUFACTURER, WPD_DEVICE_MODEL, WPD_DEVICE_OBJECT_ID,
        WPD_FUNCTIONAL_CATEGORY_STORAGE, WPD_FUNCTIONAL_OBJECT_CATEGORY, WPD_MEDIA_ALBUM_ARTIST,
        WPD_MEDIA_ARTIST, WPD_MEDIA_DURATION, WPD_MEDIA_SAMPLE_RATE, WPD_MEDIA_TITLE,
        WPD_MUSIC_ALBUM, WPD_MUSIC_TRACK, WPD_OBJECT_CAN_DELETE, WPD_OBJECT_CONTENT_TYPE,
        WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_FORMAT, WPD_OBJECT_FORMAT_AAC,
        WPD_OBJECT_FORMAT_FLAC, WPD_OBJECT_FORMAT_JFIF, WPD_OBJECT_FORMAT_M4A,
        WPD_OBJECT_FORMAT_MP3, WPD_OBJECT_FORMAT_OGG, WPD_OBJECT_FORMAT_PNG,
        WPD_OBJECT_FORMAT_PROPERTIES_ONLY, WPD_OBJECT_FORMAT_UNSPECIFIED, WPD_OBJECT_FORMAT_WAVE,
        WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_PARENT_ID, WPD_OBJECT_SIZE,
        WPD_RESOURCE_DEFAULT, WPD_STORAGE_ACCESS_CAPABILITY,
        WPD_STORAGE_ACCESS_CAPABILITY_READ_ONLY_WITHOUT_OBJECT_DELETION,
        WPD_STORAGE_ACCESS_CAPABILITY_READ_ONLY_WITH_OBJECT_DELETION, WPD_STORAGE_CAPACITY,
        WPD_STORAGE_DESCRIPTION, WPD_STORAGE_FILE_SYSTEM_TYPE, WPD_STORAGE_FREE_SPACE_IN_BYTES,
        WPD_STORAGE_TYPE, WPD_STORAGE_TYPE_FIXED_ROM, WPD_STORAGE_TYPE_REMOVABLE_RAM,
        WPD_STORAGE_TYPE_REMOVABLE_ROM,
    };
    use windows::Win32::Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemAlloc, CoTaskMemFree, CoUninitialize, IStream, STGC_DEFAULT, STGM_READ,
    };
    use windows::Win32::System::Variant::{VT_DATE, VT_ERROR, VT_FILETIME, VT_LPWSTR};

    use super::{
        encode_wpd_device_id, is_wpd_transport_unavailable_error, should_skip_wpd_pnp_id,
        WpdCoverCandidate, WpdDeleteTargetHint, WpdScanOutput,
    };
    use crate::dap::tags::{detect_valid_image_magic, write_audio_cover, write_audio_tags, AudioTagPatch};
    use crate::dap::{
        compute_album_avg_bitrate, cover_filename_priority, dap_track_meta_cache_key,
        estimate_unprobed_track_bitrate_and_duration, format_badge_from_tracks,
        infer_filename_metadata, infer_folder_metadata, is_appledouble_or_hidden_junk,
        is_dap_audio_filename, is_dap_cover_image_filename, is_dap_cover_subdir,
        is_fiio_device_match, is_skipped_android_dir, parse_spec_hint_for_track,
        sanitize_dap_entry_name, stable_dap_id, validate_new_file_name, SyncFileItem,
    };
    use crate::error::{AppError, AppResult};
    use crate::models::{
        CachedDapTrackMeta, DapAlbum, DapDeviceInfo, DapFolderEntry, DapStorageInfo,
        DapStorageKind, DapTrack, DapTransport, DapUpdateAlbumRequest, DapUpdateTrackRequest,
    };

    const MAX_WPD_SCAN_DEPTH: usize = 10;

    /// RAII guard for COM MTA initialization (`CoInitializeEx`).
    pub struct ComInitGuard {
        should_uninit: bool,
    }

    impl ComInitGuard {
        pub fn new() -> AppResult<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(AppError::Internal(format!(
                    "COM CoInitializeEx 失败: 0x{:08X}",
                    hr.0 as u32
                )))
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

    /// RAII wrapper around Win32 `PROPVARIANT` ensuring `PropVariantClear` always runs.
    struct PropVariantGuard(PROPVARIANT);

    impl PropVariantGuard {
        /// Explicitly construct a `VT_LPWSTR` PROPVARIANT via `CoTaskMemAlloc`.
        /// NEVER use `PROPVARIANT::from(&str)` because `windows 0.62` produces `VT_BSTR` which
        /// causes `IPortableDeviceContent::Delete` to fail with `E_INVALIDARG`.
        fn new_lpwstr(s: &str) -> AppResult<Self> {
            let wide = to_wide(s);
            let byte_len = wide.len() * std::mem::size_of::<u16>();
            let mem = unsafe { CoTaskMemAlloc(byte_len) } as *mut u16;
            if mem.is_null() {
                return Err(AppError::Internal(
                    "CoTaskMemAlloc 分配 VT_LPWSTR 缓冲区失败".to_string(),
                ));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len());
                let mut pv = PROPVARIANT::default();
                pv.Anonymous.Anonymous = ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        pwszVal: PWSTR(mem),
                    },
                });
                Ok(Self(pv))
            }
        }

        fn as_ptr(&self) -> *const PROPVARIANT {
            &self.0
        }

        fn as_hresult(&self) -> Option<HRESULT> {
            unsafe {
                let inner = &*self.0.Anonymous.Anonymous;
                if inner.vt == VT_ERROR {
                    Some(HRESULT(inner.Anonymous.scode))
                } else {
                    None
                }
            }
        }

        fn as_unix_timestamp(&self) -> i64 {
            unsafe {
                let inner = &*self.0.Anonymous.Anonymous;
                if inner.vt == VT_DATE {
                    let ole_days = inner.Anonymous.date;
                    if ole_days.is_finite() && ole_days > 25569.0 {
                        return ((ole_days - 25569.0) * 86_400.0) as i64;
                    }
                } else if inner.vt == VT_FILETIME {
                    let ft = inner.Anonymous.filetime;
                    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
                    let secs = (ticks / 10_000_000) as i64 - 11_644_473_600;
                    if secs > 0 {
                        return secs;
                    }
                }
            }
            0
        }
    }

    impl Drop for PropVariantGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = PropVariantClear(&mut self.0);
            }
        }
    }

    /// RAII guard for an opened `IPortableDevice` that always calls `Close()` on drop.
    struct OpenWpdDevice {
        device: IPortableDevice,
        content: IPortableDeviceContent,
        properties: IPortableDeviceProperties,
    }

    impl OpenWpdDevice {
        fn open(pnp_id: &str) -> AppResult<Self> {
            let client_info = build_client_info()?;
            let device: IPortableDevice = unsafe {
                CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)
                    .or_else(|_| CoCreateInstance(&PortableDevice, None, CLSCTX_INPROC_SERVER))
            }
            .map_err(|e| AppError::Internal(format!("创建 IPortableDevice 实例失败: {e}")))?;

            let wide_id = to_wide(pnp_id);
            unsafe { device.Open(PCWSTR(wide_id.as_ptr()), &client_info) }
                .map_err(|e| AppError::Io(format!("打开 MTP 设备失败 ({pnp_id}): {e}")))?;

            let content = unsafe { device.Content() }
                .map_err(|e| AppError::Io(format!("获取 MTP Content 接口失败: {e}")))?;
            let properties = unsafe { content.Properties() }
                .map_err(|e| AppError::Io(format!("获取 MTP Properties 接口失败: {e}")))?;

            Ok(Self {
                device,
                content,
                properties,
            })
        }
    }

    impl Drop for OpenWpdDevice {
        fn drop(&mut self) {
            unsafe {
                let _ = self.device.Close();
            }
        }
    }

    /// RAII guard for deleting a temporary staging file on disk.
    struct TempFileGuard(PathBuf);

    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Convert a COM-allocated `PWSTR` into a Rust `String` and ALWAYS free it via `CoTaskMemFree`.
    unsafe fn take_pwstr(ptr: PWSTR) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let s = ptr.to_string().unwrap_or_default();
        CoTaskMemFree(Some(ptr.0 as *const _));
        s
    }

    fn get_string_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
        let ptr = unsafe { values.GetStringValue(key) }.ok()?;
        let s = unsafe { take_pwstr(ptr) };
        let trimmed = s.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    fn get_u32_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<u32> {
        unsafe { values.GetUnsignedIntegerValue(key) }.ok()
    }

    fn get_u64_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<u64> {
        unsafe { values.GetUnsignedLargeIntegerValue(key) }
            .ok()
            .or_else(|| unsafe { values.GetUnsignedIntegerValue(key) }.ok().map(u64::from))
    }

    fn get_guid_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<GUID> {
        unsafe { values.GetGuidValue(key) }.ok()
    }

    fn get_bool_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<bool> {
        unsafe { values.GetBoolValue(key) }.ok().map(|b| b.as_bool())
    }

    fn get_modified_timestamp(values: &IPortableDeviceValues) -> i64 {
        if let Ok(raw_pv) = unsafe { values.GetValue(&WPD_OBJECT_DATE_MODIFIED) } {
            let guard = PropVariantGuard(raw_pv);
            return guard.as_unix_timestamp();
        }
        0
    }

    fn build_client_info() -> AppResult<IPortableDeviceValues> {
        let values: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| AppError::Internal(format!("创建 WPD ClientInfo 失败: {e}")))?;

        let app_name = to_wide("HiResDesk");
        unsafe {
            let _ = values.SetStringValue(&WPD_CLIENT_NAME, PCWSTR(app_name.as_ptr()));
            let _ = values.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1);
            let _ = values.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0);
            let _ = values.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0);
            // SECURITY_IMPERSONATION = 0x00020000
            let _ = values
                .SetUnsignedIntegerValue(&WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, 0x0002_0000);
        }
        Ok(values)
    }

    fn build_key_collection(keys: &[PROPERTYKEY]) -> AppResult<IPortableDeviceKeyCollection> {
        let coll: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| {
                    AppError::Internal(format!("创建 IPortableDeviceKeyCollection 失败: {e}"))
                })?;
        for k in keys {
            unsafe {
                let _ = coll.Add(k);
            }
        }
        Ok(coll)
    }

    fn read_manager_string<F>(pnp_wide: &[u16], mut call: F) -> String
    where
        F: FnMut(PCWSTR, PWSTR, *mut u32) -> windows::core::Result<()>,
    {
        let mut len: u32 = 0;
        if call(PCWSTR(pnp_wide.as_ptr()), PWSTR::null(), &mut len).is_err() || len == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize];
        if call(PCWSTR(pnp_wide.as_ptr()), PWSTR(buf.as_mut_ptr()), &mut len).is_err() {
            return String::new();
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end]).trim().to_string()
    }

    fn enumerate_child_ids(
        content: &IPortableDeviceContent,
        parent_id: &str,
    ) -> AppResult<Vec<String>> {
        let wide_parent = to_wide(parent_id);
        let enumerator: IEnumPortableDeviceObjectIDs =
            unsafe { content.EnumObjects(0, PCWSTR(wide_parent.as_ptr()), None) }.map_err(|e| {
                AppError::Io(format!("WPD EnumObjects({parent_id}) 失败: {e}"))
            })?;

        let mut out = Vec::new();
        let mut batch = [PWSTR::null(); 64];
        loop {
            let mut fetched: u32 = 0;
            let hr = unsafe { enumerator.Next(&mut batch, &mut fetched) };
            let count = (fetched as usize).min(batch.len());
            for slot in batch.iter_mut().take(count) {
                let oid = unsafe { take_pwstr(*slot) };
                *slot = PWSTR::null();
                if !oid.is_empty() {
                    out.push(oid);
                }
            }
            if hr == S_OK && fetched > 0 {
                continue;
            }
            if hr == S_FALSE || fetched == 0 {
                break;
            }
            if hr.is_err() {
                if out.is_empty() {
                    return Err(AppError::Io(format!(
                        "WPD IEnumPortableDeviceObjectIDs::Next({parent_id}) 失败: 0x{:08X}",
                        hr.0 as u32
                    )));
                }
                break;
            }
        }
        Ok(out)
    }

    fn enumerate_device_storages(dev: &OpenWpdDevice) -> AppResult<Vec<DapStorageInfo>> {
        let storage_keys = build_key_collection(&[
            WPD_OBJECT_CONTENT_TYPE,
            WPD_FUNCTIONAL_OBJECT_CATEGORY,
            WPD_OBJECT_NAME,
            WPD_STORAGE_DESCRIPTION,
            WPD_STORAGE_TYPE,
            WPD_STORAGE_FILE_SYSTEM_TYPE,
            WPD_STORAGE_CAPACITY,
            WPD_STORAGE_FREE_SPACE_IN_BYTES,
            WPD_STORAGE_ACCESS_CAPABILITY,
        ])?;

        let top_ids = enumerate_child_ids(&dev.content, "DEVICE")?;
        let mut storages = Vec::new();

        for oid in top_ids {
            let wide_oid = to_wide(&oid);
            let Ok(vals) = (unsafe { dev.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &storage_keys) }) else {
                continue;
            };

            let content_type = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE);
            let category = get_guid_value(&vals, &WPD_FUNCTIONAL_OBJECT_CATEGORY);
            let capacity_opt = get_u64_value(&vals, &WPD_STORAGE_CAPACITY);

            let is_storage = (content_type == Some(WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT)
                && category == Some(WPD_FUNCTIONAL_CATEGORY_STORAGE))
                || capacity_opt.is_some();
            if !is_storage {
                continue;
            }

            let raw_name = get_string_value(&vals, &WPD_OBJECT_NAME);
            let raw_desc = get_string_value(&vals, &WPD_STORAGE_DESCRIPTION);
            let display_name = raw_desc
                .clone()
                .or(raw_name.clone())
                .unwrap_or_else(|| oid.clone());
            let file_system = get_string_value(&vals, &WPD_STORAGE_FILE_SYSTEM_TYPE)
                .unwrap_or_else(|| "MTP".to_string());
            let total_bytes = capacity_opt.unwrap_or(0);
            let free_bytes = get_u64_value(&vals, &WPD_STORAGE_FREE_SPACE_IN_BYTES).unwrap_or(0);
            let used_bytes = total_bytes.saturating_sub(free_bytes);
            let storage_type = get_u32_value(&vals, &WPD_STORAGE_TYPE).unwrap_or(0);
            let access_cap = get_u32_value(&vals, &WPD_STORAGE_ACCESS_CAPABILITY).unwrap_or(0);

            let label_lower = format!(
                "{} {}",
                raw_name.as_deref().unwrap_or(""),
                raw_desc.as_deref().unwrap_or("")
            )
            .to_ascii_lowercase();

            let is_removable_type = storage_type == WPD_STORAGE_TYPE_REMOVABLE_RAM.0 as u32
                || storage_type == WPD_STORAGE_TYPE_REMOVABLE_ROM.0 as u32;
            let looks_like_sd = label_lower.contains("sd")
                || label_lower.contains("tf")
                || label_lower.contains("microsd")
                || label_lower.contains("external")
                || label_lower.contains("card")
                || display_name.contains("存储卡")
                || display_name.contains("卡");

            let kind = if is_removable_type || looks_like_sd {
                DapStorageKind::SdCard
            } else {
                DapStorageKind::Internal
            };

            let read_only = access_cap
                == WPD_STORAGE_ACCESS_CAPABILITY_READ_ONLY_WITHOUT_OBJECT_DELETION.0 as u32
                || access_cap
                    == WPD_STORAGE_ACCESS_CAPABILITY_READ_ONLY_WITH_OBJECT_DELETION.0 as u32
                || storage_type == WPD_STORAGE_TYPE_FIXED_ROM.0 as u32
                || storage_type == WPD_STORAGE_TYPE_REMOVABLE_ROM.0 as u32;

            storages.push(DapStorageInfo {
                storage_id: oid,
                name: display_name,
                kind,
                file_system,
                total_bytes,
                free_bytes,
                used_bytes,
                read_only,
            });
        }

        // Order SD card storages first so UI highlights TF card prominently, followed by Internal.
        storages.sort_by_key(|s| match s.kind {
            DapStorageKind::SdCard => 0u8,
            DapStorageKind::Internal => 1u8,
            DapStorageKind::CustomFolder => 2u8,
        });

        Ok(storages)
    }

    pub fn list_wpd_devices(preferred_id: Option<&str>) -> AppResult<Vec<DapDeviceInfo>> {
        let _com = ComInitGuard::new()?;
        let manager: IPortableDeviceManager =
            unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| {
                    AppError::Internal(format!("创建 IPortableDeviceManager 失败: {e}"))
                })?;

        let _ = unsafe { manager.RefreshDeviceList() };

        let mut count: u32 = 0;
        unsafe { manager.GetDevices(std::ptr::null_mut(), &mut count) }
            .map_err(|e| AppError::Io(format!("枚举 WPD 设备数量失败: {e}")))?;
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut raw_ids = vec![PWSTR::null(); count as usize];
        let get_res = unsafe { manager.GetDevices(raw_ids.as_mut_ptr(), &mut count) };
        let valid_count = (count as usize).min(raw_ids.len());
        let mut pnp_ids = Vec::with_capacity(valid_count);
        for slot in raw_ids.iter_mut() {
            let s = unsafe { take_pwstr(*slot) };
            *slot = PWSTR::null();
            if !s.is_empty() {
                pnp_ids.push(s);
            }
        }
        if let Err(e) = get_res {
            return Err(AppError::Io(format!("读取 WPD 设备列表失败: {e}")));
        }

        let dev_prop_keys = build_key_collection(&[
            WPD_DEVICE_FRIENDLY_NAME,
            WPD_DEVICE_MODEL,
            WPD_DEVICE_MANUFACTURER,
        ])?;

        let mut devices = Vec::new();
        for pnp_id in pnp_ids {
            if should_skip_wpd_pnp_id(&pnp_id) {
                debug!("Skipping non-MTP / Apple WPD device: {pnp_id}");
                continue;
            }

            let wide_pnp = to_wide(&pnp_id);
            let mut friendly = read_manager_string(&wide_pnp, |id, buf, len| unsafe {
                manager.GetDeviceFriendlyName(id, buf, len)
            });
            let desc = read_manager_string(&wide_pnp, |id, buf, len| unsafe {
                manager.GetDeviceDescription(id, buf, len)
            });
            let mut manufacturer = read_manager_string(&wide_pnp, |id, buf, len| unsafe {
                manager.GetDeviceManufacturer(id, buf, len)
            });
            let mut model = desc.clone();
            let mut storages = Vec::new();

            match OpenWpdDevice::open(&pnp_id) {
                Ok(opened) => {
                    if let Ok(vals) =
                        unsafe { opened.properties.GetValues(WPD_DEVICE_OBJECT_ID, &dev_prop_keys) }
                    {
                        if let Some(m) = get_string_value(&vals, &WPD_DEVICE_MODEL) {
                            model = m;
                        }
                        if let Some(f) = get_string_value(&vals, &WPD_DEVICE_FRIENDLY_NAME) {
                            friendly = f;
                        }
                        if let Some(mfr) = get_string_value(&vals, &WPD_DEVICE_MANUFACTURER) {
                            manufacturer = mfr;
                        }
                    }
                    match enumerate_device_storages(&opened) {
                        Ok(s) => storages = s,
                        Err(err) => {
                            debug!("Could not enumerate storages for {pnp_id}: {err}");
                        }
                    }
                }
                Err(err) => {
                    debug!("Skipping unopened WPD device {pnp_id}: {err}");
                }
            }

            let display_name = if !friendly.is_empty() {
                friendly
            } else if !model.is_empty() {
                model.clone()
            } else if !desc.is_empty() {
                desc.clone()
            } else {
                "MTP Portable Device".to_string()
            };
            if model.is_empty() {
                model = display_name.clone();
            }
            if manufacturer.is_empty() {
                manufacturer = "Unknown".to_string();
            }

            let device_id = encode_wpd_device_id(&pnp_id);
            let is_fiio_matched = is_fiio_device_match(
                &device_id,
                &display_name,
                &model,
                &desc,
                &manufacturer,
                preferred_id,
            ) || is_fiio_device_match(
                &pnp_id,
                &display_name,
                &model,
                &desc,
                &manufacturer,
                preferred_id,
            );

            devices.push(DapDeviceInfo {
                device_id,
                name: display_name,
                model,
                manufacturer,
                transport: DapTransport::WpdMtp,
                is_fiio_matched,
                connected: true,
                root_path_hint: None,
                storages,
            });
        }

        Ok(devices)
    }

    struct RawWpdAudioFile {
        object_id: String,
        parent_object_id: String,
        storage_name: String,
        storage_kind: DapStorageKind,
        folder_name: String,
        folder_parent_id: String,
        folder_rel_path: String,
        file_name: String,
        relative_path: String,
        title: Option<String>,
        artist: Option<String>,
        album: Option<String>,
        track_no: Option<u32>,
        duration_secs: f64,
        size_bytes: u64,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
        bitrate_kbps: u32,
        modified_at: i64,
        can_delete: bool,
    }

    const MAX_WPD_COVER_BYTES: u64 = 15 * 1024 * 1024;

    pub fn scan_wpd_library(
        device: &DapDeviceInfo,
        pnp_id: &str,
        covers_cache_dir: &Path,
        cached_meta: &HashMap<String, CachedDapTrackMeta>,
    ) -> AppResult<WpdScanOutput> {
        scan_wpd_library_preemptible(device, pnp_id, covers_cache_dir, cached_meta, &|| false)?
            .ok_or_else(|| AppError::Internal("WPD scan unexpectedly preempted".to_string()))
    }

    /// Preemptible metadata-only WPD library traversal (`EnumObjects` + `GetValues`, zero `IStream`
    /// transfers). When `should_preempt()` returns `true` (e.g. a foreground user Delete / Play /
    /// Browse operation is waiting on `io_lock`), aborts cleanly between folders in `< 20ms`
    /// and returns `Ok(None)` so foreground actions never block behind a 45s background scan.
    pub fn scan_wpd_library_preemptible(
        device: &DapDeviceInfo,
        pnp_id: &str,
        covers_cache_dir: &Path,
        cached_meta: &HashMap<String, CachedDapTrackMeta>,
        should_preempt: &dyn Fn() -> bool,
    ) -> AppResult<Option<WpdScanOutput>> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        // Reuse ONE IPortableDeviceKeyCollection across the entire device traversal for speed.
        let scan_keys = build_key_collection(&[
            WPD_OBJECT_NAME,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_SIZE,
            WPD_OBJECT_PARENT_ID,
            WPD_OBJECT_CAN_DELETE,
            WPD_OBJECT_DATE_MODIFIED,
            WPD_MEDIA_TITLE,
            WPD_MEDIA_ARTIST,
            WPD_MEDIA_ALBUM_ARTIST,
            WPD_MUSIC_ALBUM,
            WPD_MUSIC_TRACK,
            WPD_MEDIA_DURATION,
            WPD_MEDIA_SAMPLE_RATE,
            WPD_AUDIO_BITRATE,
            WPD_AUDIO_CHANNEL_COUNT,
            WPD_AUDIO_BIT_DEPTH,
        ])?;

        let storages = if device.storages.is_empty() {
            enumerate_device_storages(&opened)?
        } else {
            device.storages.clone()
        };

        let mut grouped: HashMap<(String, String), Vec<RawWpdAudioFile>> = HashMap::new();
        let mut folder_covers: HashMap<(String, String), Vec<WpdCoverCandidate>> = HashMap::new();
        let mut total_music_bytes: u64 = 0;
        let mut hidden_junk_count: u32 = 0;
        let mut hidden_junk_bytes: u64 = 0;
        let mut junk_object_ids: Vec<String> = Vec::new();

        for storage in &storages {
            // Stack: (folder_oid, folder_parent_oid, folder_name, folder_rel_path, depth)
            let mut stack: Vec<(String, String, String, String, usize)> = vec![(
                storage.storage_id.clone(),
                storage.storage_id.clone(),
                storage.name.clone(),
                String::new(),
                0,
            )];

            while let Some((dir_oid, dir_parent_oid, dir_name, dir_rel, depth)) = stack.pop() {
                if should_preempt() {
                    debug!("Preempting background WPD library scan for foreground I/O waiter");
                    return Ok(None);
                }
                if depth >= MAX_WPD_SCAN_DEPTH {
                    continue;
                }
                let child_ids = match enumerate_child_ids(&opened.content, &dir_oid) {
                    Ok(ids) => ids,
                    Err(e) => {
                        debug!("Skipping unreadable WPD folder {dir_oid}: {e}");
                        continue;
                    }
                };

                let is_cover_sub = depth > 0 && is_dap_cover_subdir(&dir_name);

                for child_oid in child_ids {
                    let wide_oid = to_wide(&child_oid);
                    let Ok(vals) =
                        (unsafe { opened.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &scan_keys) })
                    else {
                        continue;
                    };

                    let content_type = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE);
                    let orig_name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME);
                    let obj_name = get_string_value(&vals, &WPD_OBJECT_NAME);
                    let file_name = orig_name
                        .or(obj_name)
                        .unwrap_or_else(|| child_oid.clone());

                    let is_folder = content_type == Some(WPD_CONTENT_TYPE_FOLDER);
                    if is_folder {
                        if file_name.eq_ignore_ascii_case("__MACOSX") {
                            hidden_junk_count = hidden_junk_count.saturating_add(1);
                            junk_object_ids.push(child_oid);
                            continue;
                        }
                        let next_depth = depth + 1;
                        if next_depth <= 2 && is_skipped_android_dir(&file_name) {
                            continue;
                        }
                        let child_rel = if dir_rel.is_empty() {
                            file_name.clone()
                        } else {
                            format!("{dir_rel}/{file_name}")
                        };
                        stack.push((
                            child_oid,
                            dir_oid.clone(),
                            file_name,
                            child_rel,
                            next_depth,
                        ));
                        continue;
                    }

                    // Filter & count macOS AppleDouble (`._*`) and OS hidden junk files immediately.
                    if is_appledouble_or_hidden_junk(&file_name) {
                        let size_bytes = get_u64_value(&vals, &WPD_OBJECT_SIZE).unwrap_or(0);
                        hidden_junk_count = hidden_junk_count.saturating_add(1);
                        hidden_junk_bytes = hidden_junk_bytes.saturating_add(size_bytes);
                        junk_object_ids.push(child_oid);
                        continue;
                    }

                    if is_dap_cover_image_filename(&file_name) {
                        let size_bytes = get_u64_value(&vals, &WPD_OBJECT_SIZE).unwrap_or(0);
                        if size_bytes <= MAX_WPD_COVER_BYTES {
                            let modified_at = get_modified_timestamp(&vals);
                            folder_covers
                                .entry((storage.storage_id.clone(), dir_oid.clone()))
                                .or_default()
                                .push(WpdCoverCandidate {
                                    object_id: child_oid.clone(),
                                    file_name: file_name.clone(),
                                    size_bytes,
                                    modified_at,
                                    priority: cover_filename_priority(&file_name, false),
                                });
                            if is_cover_sub && dir_parent_oid != dir_oid {
                                folder_covers
                                    .entry((storage.storage_id.clone(), dir_parent_oid.clone()))
                                    .or_default()
                                    .push(WpdCoverCandidate {
                                        object_id: child_oid,
                                        file_name: file_name.clone(),
                                        size_bytes,
                                        modified_at,
                                        priority: cover_filename_priority(&file_name, true),
                                    });
                            }
                        }
                        continue;
                    }

                    if !is_dap_audio_filename(&file_name) {
                        continue;
                    }

                    let size_bytes = get_u64_value(&vals, &WPD_OBJECT_SIZE).unwrap_or(0);
                    total_music_bytes = total_music_bytes.saturating_add(size_bytes);

                    let duration_ms = get_u64_value(&vals, &WPD_MEDIA_DURATION).unwrap_or(0);
                    let duration_secs = (duration_ms as f64) / 1000.0;
                    let sample_rate = get_u32_value(&vals, &WPD_MEDIA_SAMPLE_RATE).unwrap_or(0);
                    let bit_depth = get_u32_value(&vals, &WPD_AUDIO_BIT_DEPTH)
                        .unwrap_or(0)
                        .min(u16::MAX as u32) as u16;
                    let channels = get_u32_value(&vals, &WPD_AUDIO_CHANNEL_COUNT)
                        .filter(|&c| c > 0)
                        .unwrap_or(2)
                        .min(u16::MAX as u32) as u16;
                    let bitrate_bps = get_u32_value(&vals, &WPD_AUDIO_BITRATE).unwrap_or(0);
                    let bitrate_kbps = bitrate_bps / 1000;
                    let track_no = get_u32_value(&vals, &WPD_MUSIC_TRACK).filter(|&n| n > 0);
                    let can_delete = get_bool_value(&vals, &WPD_OBJECT_CAN_DELETE)
                        .unwrap_or(!storage.read_only);
                    let modified_at = get_modified_timestamp(&vals);

                    let title = get_string_value(&vals, &WPD_MEDIA_TITLE);
                    let artist = get_string_value(&vals, &WPD_MEDIA_ARTIST)
                        .or_else(|| get_string_value(&vals, &WPD_MEDIA_ALBUM_ARTIST));
                    let album = get_string_value(&vals, &WPD_MUSIC_ALBUM);

                    let rel_path = if dir_rel.is_empty() {
                        file_name.clone()
                    } else {
                        format!("{dir_rel}/{file_name}")
                    };

                    grouped
                        .entry((storage.storage_id.clone(), dir_oid.clone()))
                        .or_default()
                        .push(RawWpdAudioFile {
                            object_id: child_oid,
                            parent_object_id: dir_oid.clone(),
                            storage_name: storage.name.clone(),
                            storage_kind: storage.kind,
                            folder_name: dir_name.clone(),
                            folder_parent_id: dir_parent_oid.clone(),
                            folder_rel_path: dir_rel.clone(),
                            file_name,
                            relative_path: rel_path,
                            title,
                            artist,
                            album,
                            track_no,
                            duration_secs,
                            size_bytes,
                            sample_rate,
                            bit_depth,
                            channels,
                            bitrate_kbps,
                            modified_at,
                            can_delete,
                        });
                }
            }
        }

        let mut albums = Vec::new();
        let mut tracks = Vec::new();
        let mut pending_covers: HashMap<String, Vec<WpdCoverCandidate>> = HashMap::new();

        for ((storage_id, folder_oid), mut raw_files) in grouped {
            raw_files.sort_by(|a, b| {
                a.file_name
                    .to_ascii_lowercase()
                    .cmp(&b.file_name.to_ascii_lowercase())
            });
            let first = &raw_files[0];
            let storage_name = first.storage_name.clone();
            let storage_kind = first.storage_kind;
            let folder_name = first.folder_name.clone();
            let folder_parent_id = first.folder_parent_id.clone();
            let folder_rel_path = first.folder_rel_path.clone();

            let (dir_artist, dir_album, dir_format_hint) = infer_folder_metadata(&folder_name);
            let album_id =
                stable_dap_id(&format!("{}|{}|{}", device.device_id, storage_id, folder_oid));

            let mut inferred_album_title: Option<String> = None;
            let mut inferred_artist: Option<String> = None;
            let mut cached_album_cover: Option<(String, i64)> = None;
            let mut album_bytes: u64 = 0;
            let mut album_tracks = Vec::with_capacity(raw_files.len());

            for (idx, rf) in raw_files.into_iter().enumerate() {
                if inferred_album_title.is_none() {
                    inferred_album_title = rf.album.clone();
                }
                if inferred_artist.is_none() {
                    inferred_artist = rf.artist.clone();
                }
                let (fname_track, fname_title, fname_fmt) = infer_filename_metadata(&rf.file_name);
                let track_no = rf.track_no.or(fname_track).unwrap_or((idx + 1) as u32);
                let title = rf.title.unwrap_or(fname_title);
                let artist = rf
                    .artist
                    .or_else(|| dir_artist.clone())
                    .unwrap_or_else(|| "Unknown Artist".to_string());
                let album_title = rf.album.unwrap_or_else(|| dir_album.clone());
                let track_id = stable_dap_id(&format!("{}|{}", device.device_id, rf.object_id));

                let mut sample_rate = rf.sample_rate;
                let mut bit_depth = rf.bit_depth;
                let mut channels = rf.channels;
                let mut duration_secs = rf.duration_secs;
                let mut bitrate_kbps = rf.bitrate_kbps;

                // Instant join from SQLite probed metadata cache (zero MTP I/O!).
                let cache_key = dap_track_meta_cache_key(
                    &device.device_id,
                    &rf.relative_path,
                    rf.size_bytes,
                    rf.modified_at,
                );
                if let Some(cached) = cached_meta.get(&cache_key) {
                    if cached.sample_rate > 0 {
                        sample_rate = cached.sample_rate;
                    }
                    if cached.bit_depth > 0 {
                        bit_depth = cached.bit_depth;
                    }
                    if cached.channels > 0 {
                        channels = cached.channels;
                    }
                    if cached.duration_secs > 0.0 {
                        duration_secs = cached.duration_secs;
                    }
                    if cached.bitrate_kbps > 0 {
                        bitrate_kbps = cached.bitrate_kbps;
                    }
                    if cached_album_cover.is_none() {
                        if let Some(ref cov) = cached.cover_path {
                            if Path::new(cov).is_file() {
                                let mtime = fs::metadata(cov)
                                    .ok()
                                    .and_then(|m| m.modified().ok())
                                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                    .map(|d| d.as_secs() as i64)
                                    .unwrap_or(0);
                                cached_album_cover = Some((cov.clone(), mtime));
                            }
                        }
                    }
                }

                // Full-path spec hint fallback (checks file_name, folder_name, full relative_path,
                // album, and artist — e.g. `/[KK 24-96]NineOne/NARCHIVE [E] 2024/03. Next Story.flac`).
                if sample_rate == 0 && bit_depth == 0 {
                    if let Some((hsr, hbd)) = parse_spec_hint_for_track(
                        &rf.relative_path,
                        &folder_name,
                        &artist,
                        &album_title,
                        &rf.file_name,
                    ) {
                        sample_rate = hsr;
                        bit_depth = hbd;
                    }
                }

                // Deterministic acoustic bitrate & duration estimation when WPD omits them (zero MTP I/O).
                if rf.size_bytes > 0 && (bitrate_kbps == 0 || duration_secs <= 0.0) {
                    let (est_sr, est_bd, est_br, est_dur) =
                        estimate_unprobed_track_bitrate_and_duration(
                            &fname_fmt,
                            rf.size_bytes,
                            sample_rate,
                            bit_depth,
                            channels,
                            duration_secs,
                        );
                    if sample_rate == 0 && est_sr > 0 {
                        sample_rate = est_sr;
                    }
                    if bit_depth == 0 && est_bd > 0 {
                        bit_depth = est_bd;
                    }
                    if bitrate_kbps == 0 && est_br > 0 {
                        bitrate_kbps = est_br;
                    }
                    if duration_secs <= 0.0 && est_dur > 0.0 {
                        duration_secs = est_dur;
                    }
                }

                album_bytes = album_bytes.saturating_add(rf.size_bytes);
                album_tracks.push(DapTrack {
                    id: track_id,
                    device_id: device.device_id.clone(),
                    storage_id: storage_id.clone(),
                    storage_name: storage_name.clone(),
                    object_id: rf.object_id,
                    parent_object_id: rf.parent_object_id,
                    album_id: album_id.clone(),
                    album_title,
                    title,
                    artist,
                    file_name: rf.file_name,
                    relative_path: rf.relative_path,
                    disc_no: 1,
                    track_no,
                    duration_secs,
                    size_bytes: rf.size_bytes,
                    format: fname_fmt,
                    sample_rate,
                    bit_depth,
                    channels,
                    bitrate_kbps,
                    modified_at: rf.modified_at,
                    can_delete: rf.can_delete,
                });
            }

            album_tracks.sort_by(|a, b| {
                a.disc_no
                    .cmp(&b.disc_no)
                    .then_with(|| a.track_no.cmp(&b.track_no))
                    .then_with(|| {
                        a.file_name
                            .to_ascii_lowercase()
                            .cmp(&b.file_name.to_ascii_lowercase())
                    })
            });

            let final_album_title = inferred_album_title.unwrap_or(dir_album);
            let final_artist = inferred_artist
                .or(dir_artist)
                .unwrap_or_else(|| "Unknown Artist".to_string());
            let (format_badge, sample_rate, bit_depth) =
                format_badge_from_tracks(&album_tracks, dir_format_hint.as_deref());
            let bitrate_kbps = compute_album_avg_bitrate(&album_tracks);
            let total_duration_secs: f64 = album_tracks
                .iter()
                .map(|t| t.duration_secs.max(0.0))
                .sum();

            // NEVER transfer cover images synchronously during directory enumeration!
            // Check local cover cache hits on disk only; defer uncached covers to background enrichment.
            let mut candidates = folder_covers
                .remove(&(storage_id.clone(), folder_oid.clone()))
                .unwrap_or_default();
            candidates.sort_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then_with(|| {
                        a.file_name
                            .to_ascii_lowercase()
                            .cmp(&b.file_name.to_ascii_lowercase())
                    })
            });

            let (cover_path, cover_updated_at) =
                if let Some((hit_path, hit_ts)) =
                    lookup_existing_cached_wpd_cover(&device.device_id, &candidates, covers_cache_dir)
                {
                    (Some(hit_path), hit_ts)
                } else if let Some((cached_path, cached_ts)) = cached_album_cover {
                    (Some(cached_path), cached_ts)
                } else {
                    if !candidates.is_empty() {
                        pending_covers.insert(album_id.clone(), candidates);
                    }
                    (None, 0)
                };

            albums.push(DapAlbum {
                id: album_id,
                device_id: device.device_id.clone(),
                storage_id,
                storage_name,
                storage_kind,
                folder_object_id: folder_oid,
                parent_object_id: folder_parent_id,
                title: final_album_title,
                artist: final_artist,
                folder_name,
                relative_path: folder_rel_path,
                format_badge,
                sample_rate,
                bit_depth,
                bitrate_kbps,
                track_count: album_tracks.len() as u32,
                total_bytes: album_bytes,
                total_duration_secs,
                cover_path,
                cover_thumb_path: None,
                cover_updated_at,
            });

            tracks.extend(album_tracks);
        }

        albums.sort_by(|a, b| {
            a.artist
                .to_ascii_lowercase()
                .cmp(&b.artist.to_ascii_lowercase())
                .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
        });

        Ok(Some(WpdScanOutput {
            albums,
            tracks,
            total_music_bytes,
            hidden_junk_count,
            hidden_junk_bytes,
            junk_object_ids,
            pending_covers,
        }))
    }

    fn lookup_existing_cached_wpd_cover(
        device_id: &str,
        candidates: &[WpdCoverCandidate],
        covers_cache_dir: &Path,
    ) -> Option<(String, i64)> {
        for cov in candidates {
            let ext = Path::new(&cov.file_name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .map(|e| if e == "jpeg" { "jpg".to_string() } else { e })
                .unwrap_or_else(|| "jpg".to_string());
            let hash = stable_dap_id(&format!("{}{}", device_id, cov.object_id));
            let cached_path = covers_cache_dir.join(format!("{hash}.{ext}"));

            let cache_hit = fs::metadata(&cached_path)
                .map(|m| {
                    m.is_file()
                        && m.len() > 0
                        && (cov.size_bytes == 0 || m.len() == cov.size_bytes)
                })
                .unwrap_or(false);

            if cache_hit {
                let updated_at = if cov.modified_at > 0 {
                    cov.modified_at
                } else {
                    fs::metadata(&cached_path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)
                };
                return Some((cached_path.to_string_lossy().into_owned(), updated_at));
            }
        }
        None
    }

    /// Download and cache the best pending WPD album cover candidate to 100% EOF
    /// (called per-album from the yielding background enrichment worker).
    /// Returns `Err(...)` immediately if the WPD/MTP transport is unreachable (`0x80070141`, etc.)
    /// so the caller can stop issuing further MTP file transfers for the remainder of the pass.
    pub fn cache_wpd_cover_candidates(
        pnp_id: &str,
        device_id: &str,
        candidates: &[WpdCoverCandidate],
        covers_cache_dir: &Path,
    ) -> AppResult<Option<(String, i64)>> {
        if candidates.is_empty() {
            return Ok(None);
        }
        if let Some(hit) = lookup_existing_cached_wpd_cover(device_id, candidates, covers_cache_dir)
        {
            return Ok(Some(hit));
        }

        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        for cov in candidates {
            let ext = Path::new(&cov.file_name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .map(|e| if e == "jpeg" { "jpg".to_string() } else { e })
                .unwrap_or_else(|| "jpg".to_string());
            let hash = stable_dap_id(&format!("{}{}", device_id, cov.object_id));
            let cached_path = covers_cache_dir.join(format!("{hash}.{ext}"));

            if fs::create_dir_all(covers_cache_dir).is_err() {
                return Ok(None);
            }
            if let Err(err) = download_wpd_object_on_open(&opened, &cov.object_id, &cached_path) {
                if is_wpd_transport_unavailable_error(&err) {
                    return Err(err);
                }
                debug!(
                    "Failed caching WPD album cover '{}' ({}): {}",
                    cov.file_name, cov.object_id, err
                );
                continue;
            }

            // Validate magic bytes so corrupted/empty images never pollute the cover cache.
            let valid = fs::read(&cached_path)
                .ok()
                .and_then(|b| detect_valid_image_magic(&b))
                .is_some();
            if !valid {
                let _ = fs::remove_file(&cached_path);
                continue;
            }

            let updated_at = if cov.modified_at > 0 {
                cov.modified_at
            } else {
                fs::metadata(&cached_path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0)
            };
            return Ok(Some((cached_path.to_string_lossy().into_owned(), updated_at)));
        }

        Ok(None)
    }

    /// Safely enumerate all confirmed AppleDouble (`._*`) & OS hidden junk object IDs on a WPD device.
    pub fn find_wpd_junk_objects(pnp_id: &str) -> AppResult<Vec<String>> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;
        let storages = enumerate_device_storages(&opened)?;
        let keys = build_key_collection(&[
            WPD_OBJECT_NAME,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_CONTENT_TYPE,
        ])?;

        let mut junk_ids = Vec::new();
        for storage in &storages {
            let mut stack: Vec<(String, usize)> = vec![(storage.storage_id.clone(), 0)];
            while let Some((dir_oid, depth)) = stack.pop() {
                if depth >= MAX_WPD_SCAN_DEPTH {
                    continue;
                }
                let Ok(child_ids) = enumerate_child_ids(&opened.content, &dir_oid) else {
                    continue;
                };
                for child_oid in child_ids {
                    let wide_oid = to_wide(&child_oid);
                    let Ok(vals) =
                        (unsafe { opened.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &keys) })
                    else {
                        continue;
                    };
                    let is_folder = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE)
                        == Some(WPD_CONTENT_TYPE_FOLDER);
                    let file_name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                        .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                        .unwrap_or_default();

                    if is_folder {
                        if file_name.eq_ignore_ascii_case("__MACOSX") {
                            junk_ids.push(child_oid);
                            continue;
                        }
                        let next_depth = depth + 1;
                        if next_depth <= 2 && is_skipped_android_dir(&file_name) {
                            continue;
                        }
                        stack.push((child_oid, next_depth));
                    } else if is_appledouble_or_hidden_junk(&file_name) {
                        junk_ids.push(child_oid);
                    }
                }
            }
        }
        Ok(junk_ids)
    }

    fn resolve_wpd_relative_path(
        props: &IPortableDeviceProperties,
        storage_id: &str,
        object_id: &str,
    ) -> String {
        if object_id == storage_id || object_id.eq_ignore_ascii_case("DEVICE") {
            return String::new();
        }
        let Ok(keys) = build_key_collection(&[
            WPD_OBJECT_PARENT_ID,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
        ]) else {
            return String::new();
        };
        let mut parts = Vec::new();
        let mut cur = object_id.to_string();
        for _ in 0..16 {
            if cur == storage_id || cur.eq_ignore_ascii_case("DEVICE") || cur.is_empty() {
                break;
            }
            let wide = to_wide(&cur);
            let Ok(vals) = (unsafe { props.GetValues(PCWSTR(wide.as_ptr()), &keys) }) else {
                break;
            };
            let name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                .unwrap_or_else(|| cur.clone());
            parts.push(name);
            match get_string_value(&vals, &WPD_OBJECT_PARENT_ID) {
                Some(parent) if parent != cur => cur = parent,
                _ => break,
            }
        }
        parts.reverse();
        parts.join("/")
    }

    pub fn browse_wpd_folder(
        pnp_id: &str,
        storage_id: &str,
        parent_object_id: Option<&str>,
    ) -> AppResult<Vec<DapFolderEntry>> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        let parent_id = parent_object_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(storage_id);
        let parent_rel = resolve_wpd_relative_path(&opened.properties, storage_id, parent_id);

        let keys = build_key_collection(&[
            WPD_OBJECT_NAME,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_SIZE,
            WPD_OBJECT_DATE_MODIFIED,
        ])?;

        let child_ids = enumerate_child_ids(&opened.content, parent_id)?;
        let mut entries = Vec::with_capacity(child_ids.len());

        for oid in child_ids {
            let wide_oid = to_wide(&oid);
            let Ok(vals) =
                (unsafe { opened.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &keys) })
            else {
                continue;
            };
            let content_type = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE);
            let is_dir = content_type == Some(WPD_CONTENT_TYPE_FOLDER);
            let name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                .unwrap_or_else(|| oid.clone());
            let size_bytes = if is_dir {
                0
            } else {
                get_u64_value(&vals, &WPD_OBJECT_SIZE).unwrap_or(0)
            };
            let modified_at = get_modified_timestamp(&vals);
            let rel = if parent_rel.is_empty() {
                name.clone()
            } else {
                format!("{parent_rel}/{name}")
            };
            let is_audio = !is_dir && is_dap_audio_filename(&name);

            entries.push(DapFolderEntry {
                object_id: oid,
                parent_object_id: parent_id.to_string(),
                storage_id: storage_id.to_string(),
                name,
                relative_path: rel,
                is_dir,
                is_audio,
                size_bytes,
                modified_at,
            });
        }

        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        Ok(entries)
    }

    fn find_child_by_name(
        dev: &OpenWpdDevice,
        parent_id: &str,
        target_name: &str,
        folders_only: bool,
    ) -> AppResult<Option<(String, bool, u64)>> {
        let keys = build_key_collection(&[
            WPD_OBJECT_NAME,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_SIZE,
        ])?;
        let child_ids = enumerate_child_ids(&dev.content, parent_id)?;
        for oid in child_ids {
            let wide_oid = to_wide(&oid);
            let Ok(vals) = (unsafe { dev.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &keys) })
            else {
                continue;
            };
            let content_type = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE);
            let is_dir = content_type == Some(WPD_CONTENT_TYPE_FOLDER);
            if folders_only && !is_dir {
                continue;
            }
            let name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                .unwrap_or_default();
            if name.eq_ignore_ascii_case(target_name) {
                let sz = get_u64_value(&vals, &WPD_OBJECT_SIZE).unwrap_or(0);
                return Ok(Some((oid, is_dir, sz)));
            }
        }
        Ok(None)
    }

    fn create_wpd_folder_on_open(
        dev: &OpenWpdDevice,
        parent_id: &str,
        folder_name: &str,
    ) -> AppResult<String> {
        let clean = sanitize_dap_entry_name(folder_name)?;
        if let Some((existing_id, true, _)) = find_child_by_name(dev, parent_id, &clean, true)? {
            return Ok(existing_id);
        }

        let values: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| AppError::Internal(format!("创建 WPD 目录属性集合失败: {e}")))?;
        let wide_parent = to_wide(parent_id);
        let wide_name = to_wide(&clean);

        unsafe {
            values
                .SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(wide_parent.as_ptr()))
                .map_err(|e| AppError::Io(format!("设置父目录 ID 失败: {e}")))?;
            values
                .SetStringValue(&WPD_OBJECT_NAME, PCWSTR(wide_name.as_ptr()))
                .map_err(|e| AppError::Io(format!("设置目录名称失败: {e}")))?;
            values
                .SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(wide_name.as_ptr()))
                .map_err(|e| AppError::Io(format!("设置目录原始文件名失败: {e}")))?;
            values
                .SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)
                .map_err(|e| AppError::Io(format!("设置目录内容类型失败: {e}")))?;
            values
                .SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY)
                .map_err(|e| AppError::Io(format!("设置目录对象格式失败: {e}")))?;
        }

        let mut new_id = PWSTR::null();
        let res = unsafe {
            dev.content
                .CreateObjectWithPropertiesOnly(&values, &mut new_id)
        };
        let created = unsafe { take_pwstr(new_id) };
        res.map_err(|e| AppError::Io(format!("在 MTP 设备创建目录 '{clean}' 失败: {e}")))?;

        if created.is_empty() {
            if let Some((found_id, true, _)) = find_child_by_name(dev, parent_id, &clean, true)? {
                return Ok(found_id);
            }
            return Err(AppError::Io(format!(
                "MTP 创建目录 '{clean}' 后未返回有效对象 ID"
            )));
        }
        Ok(created)
    }

    pub fn create_wpd_folder(
        pnp_id: &str,
        storage_id: &str,
        parent_object_id: Option<&str>,
        folder_name: &str,
    ) -> AppResult<DapFolderEntry> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;
        let parent_id = parent_object_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(storage_id);
        let clean = sanitize_dap_entry_name(folder_name)?;
        let object_id = create_wpd_folder_on_open(&opened, parent_id, &clean)?;
        let parent_rel = resolve_wpd_relative_path(&opened.properties, storage_id, parent_id);
        let rel = if parent_rel.is_empty() {
            clean.clone()
        } else {
            format!("{parent_rel}/{clean}")
        };

        Ok(DapFolderEntry {
            object_id,
            parent_object_id: parent_id.to_string(),
            storage_id: storage_id.to_string(),
            name: clean,
            relative_path: rel,
            is_dir: true,
            is_audio: false,
            size_bytes: 0,
            modified_at: chrono::Utc::now().timestamp(),
        })
    }

    fn ensure_wpd_folder_path(
        dev: &OpenWpdDevice,
        storage_id: &str,
        rel_dir: &str,
    ) -> AppResult<String> {
        let mut current_id = storage_id.to_string();
        for seg in rel_dir.split('/').filter(|s| !s.trim().is_empty()) {
            let clean = sanitize_dap_entry_name(seg)?;
            current_id = create_wpd_folder_on_open(dev, &current_id, &clean)?;
        }
        Ok(current_id)
    }

    fn wpd_content_type_and_format(file_name: &str) -> (GUID, GUID) {
        let ext = Path::new(file_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "flac" => (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_FLAC),
            "wav" => (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_WAVE),
            "mp3" => (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_MP3),
            "m4a" | "alac" => (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_M4A),
            "aac" => (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_AAC),
            "ogg" => (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_OGG),
            "dsf" | "dff" | "ape" | "wv" | "opus" | "aiff" | "aif" => {
                (WPD_CONTENT_TYPE_AUDIO, WPD_OBJECT_FORMAT_UNSPECIFIED)
            }
            "jpg" | "jpeg" => (WPD_CONTENT_TYPE_IMAGE, WPD_OBJECT_FORMAT_JFIF),
            "png" => (WPD_CONTENT_TYPE_IMAGE, WPD_OBJECT_FORMAT_PNG),
            "webp" => (WPD_CONTENT_TYPE_IMAGE, WPD_OBJECT_FORMAT_UNSPECIFIED),
            _ => (WPD_CONTENT_TYPE_GENERIC_FILE, WPD_OBJECT_FORMAT_UNSPECIFIED),
        }
    }

    fn upload_file_to_wpd_open<F>(
        dev: &OpenWpdDevice,
        parent_id: &str,
        local_path: &Path,
        target_file_name: &str,
        mut on_chunk: F,
    ) -> AppResult<String>
    where
        F: FnMut(u64),
    {
        let clean_name = sanitize_dap_entry_name(target_file_name)?;
        let file_size = fs::metadata(local_path)
            .map_err(|e| AppError::Io(format!("读取本地源文件失败 {}: {e}", local_path.display())))?
            .len();

        let (primary_type, primary_fmt) = wpd_content_type_and_format(&clean_name);
        let attempts = if primary_type != WPD_CONTENT_TYPE_GENERIC_FILE {
            vec![
                (primary_type, primary_fmt),
                (WPD_CONTENT_TYPE_GENERIC_FILE, WPD_OBJECT_FORMAT_UNSPECIFIED),
            ]
        } else {
            vec![(primary_type, primary_fmt)]
        };

        let mut last_err: Option<AppError> = None;
        for (content_type, obj_format) in attempts {
            let values: IPortableDeviceValues =
                unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                    .map_err(|e| AppError::Internal(format!("创建上传属性集合失败: {e}")))?;
            let wide_parent = to_wide(parent_id);
            let wide_name = to_wide(&clean_name);

            unsafe {
                values
                    .SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(wide_parent.as_ptr()))
                    .map_err(|e| AppError::Io(format!("设置上传父目录失败: {e}")))?;
                values
                    .SetStringValue(&WPD_OBJECT_NAME, PCWSTR(wide_name.as_ptr()))
                    .map_err(|e| AppError::Io(format!("设置上传对象名失败: {e}")))?;
                values
                    .SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(wide_name.as_ptr()))
                    .map_err(|e| AppError::Io(format!("设置上传文件名失败: {e}")))?;
                values
                    .SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, file_size)
                    .map_err(|e| AppError::Io(format!("设置上传文件大小失败: {e}")))?;
                values
                    .SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &content_type)
                    .map_err(|e| AppError::Io(format!("设置上传内容类型失败: {e}")))?;
                values
                    .SetGuidValue(&WPD_OBJECT_FORMAT, &obj_format)
                    .map_err(|e| AppError::Io(format!("设置上传文件格式失败: {e}")))?;
            }

            let mut stream_opt: Option<IStream> = None;
            let mut optimal_buf: u32 = 256 * 1024;
            let create_res = unsafe {
                dev.content.CreateObjectWithPropertiesAndData(
                    &values,
                    &mut stream_opt,
                    &mut optimal_buf,
                    std::ptr::null_mut(),
                )
            };

            match create_res {
                Ok(()) => {
                    let stream = stream_opt.ok_or_else(|| {
                        AppError::Io("WPD CreateObjectWithPropertiesAndData 未返回 IStream".to_string())
                    })?;

                    let buf_size = (optimal_buf as usize).clamp(64 * 1024, 1024 * 1024);
                    let mut buf = vec![0u8; buf_size];
                    let mut src = File::open(local_path).map_err(|e| {
                        AppError::Io(format!("打开本地源文件失败 {}: {e}", local_path.display()))
                    })?;

                    loop {
                        let n = src.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        let mut offset = 0usize;
                        while offset < n {
                            let mut written: u32 = 0;
                            let hr = unsafe {
                                stream.Write(
                                    buf[offset..n].as_ptr() as *const _,
                                    (n - offset) as u32,
                                    Some(&mut written),
                                )
                            };
                            hr.ok().map_err(|e| {
                                AppError::Io(format!("MTP 写入流数据失败 '{clean_name}': {e}"))
                            })?;
                            if written == 0 {
                                return Err(AppError::Io(format!(
                                    "MTP 写入流返回 0 字节 '{clean_name}'"
                                )));
                            }
                            offset += written as usize;
                            on_chunk(written as u64);
                        }
                    }

                    // CRITICAL: Always Commit the MTP data stream before dropping!
                    unsafe { stream.Commit(STGC_DEFAULT) }.map_err(|e| {
                        AppError::Io(format!("MTP 提交文件流 Commit 失败 '{clean_name}': {e}"))
                    })?;

                    let new_oid = if let Ok(data_stream) = stream.cast::<IPortableDeviceDataStream>() {
                        if let Ok(pwstr) = unsafe { data_stream.GetObjectID() } {
                            unsafe { take_pwstr(pwstr) }
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };

                    return Ok(new_oid);
                }
                Err(err) => {
                    last_err = Some(AppError::Io(format!(
                        "MTP 创建上传对象失败 '{clean_name}': {err}"
                    )));
                }
            }
        }

        Err(last_err.unwrap_or_else(|| AppError::Io(format!("MTP 上传失败 '{clean_name}'"))))
    }

    fn download_wpd_object_on_open_with_progress<F: FnMut(u64)>(
        dev: &OpenWpdDevice,
        object_id: &str,
        dest_path: &Path,
        mut on_progress: F,
    ) -> AppResult<u64> {
        if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }

        let tmp_path = dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join(format!(".hrd_dl_{}.tmp", Uuid::new_v4().simple()));
        let tmp_guard = TempFileGuard(tmp_path.clone());
        let mut out = File::create(&tmp_path)?;

        let resources = unsafe { dev.content.Transfer() }
            .map_err(|e| AppError::Io(format!("获取 WPD Transfer 资源接口失败: {e}")))?;
        let wide_oid = to_wide(object_id);
        let mut optimal_buf: u32 = 256 * 1024;
        let mut stream_opt: Option<IStream> = None;

        unsafe {
            resources.GetStream(
                PCWSTR(wide_oid.as_ptr()),
                &WPD_RESOURCE_DEFAULT,
                STGM_READ.0,
                &mut optimal_buf,
                &mut stream_opt,
            )
        }
        .map_err(|e| AppError::Io(format!("MTP 打开读取流失败 ({object_id}): {e}")))?;

        let stream = stream_opt
            .ok_or_else(|| AppError::Io(format!("MTP GetStream 未返回流 ({object_id})")))?;

        let buf_size = (optimal_buf as usize).clamp(64 * 1024, 1024 * 1024);
        let mut buf = vec![0u8; buf_size];
        let mut total_read: u64 = 0;
        let mut write_err: Option<std::io::Error> = None;

        // WPD/MTP IRON LAW: ALWAYS drain `stream.Read` 100% to EOF (`bytes_read == 0 || hr == S_FALSE`)
        // before dropping `stream`. Dropping early can hang `WpdMtp.dll` (`0x80070141`).
        loop {
            let mut bytes_read: u32 = 0;
            let hr = unsafe {
                stream.Read(
                    buf.as_mut_ptr() as *mut _,
                    buf.len() as u32,
                    Some(&mut bytes_read),
                )
            };
            if hr.is_err() {
                return Err(AppError::Io(format!(
                    "MTP 读取流失败 ({object_id}): 0x{:08X}",
                    hr.0 as u32
                )));
            }
            if bytes_read == 0 {
                break;
            }
            if write_err.is_none() {
                if let Err(err) = out.write_all(&buf[..(bytes_read as usize)]) {
                    write_err = Some(err);
                } else {
                    total_read = total_read.saturating_add(bytes_read as u64);
                    on_progress(total_read);
                }
            }
            if hr == S_FALSE {
                break;
            }
        }
        drop(stream);

        if let Some(err) = write_err {
            return Err(err.into());
        }

        out.flush()?;
        drop(out);

        if dest_path.exists() {
            let _ = fs::remove_file(dest_path);
        }
        fs::rename(&tmp_path, dest_path)?;
        // File moved successfully; guard will silently ignore missing tmp_path on drop.
        drop(tmp_guard);
        Ok(total_read)
    }

    fn download_wpd_object_on_open(
        dev: &OpenWpdDevice,
        object_id: &str,
        dest_path: &Path,
    ) -> AppResult<u64> {
        download_wpd_object_on_open_with_progress(dev, object_id, dest_path, |_| {})
    }

    pub fn download_wpd_object_to_path_with_progress<F: FnMut(u64)>(
        pnp_id: &str,
        object_id: &str,
        dest_path: &Path,
        on_progress: F,
    ) -> AppResult<u64> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;
        download_wpd_object_on_open_with_progress(&opened, object_id, dest_path, on_progress)
    }

    pub fn download_wpd_object_to_path(
        pnp_id: &str,
        object_id: &str,
        dest_path: &Path,
    ) -> AppResult<u64> {
        download_wpd_object_to_path_with_progress(pnp_id, object_id, dest_path, |_| {})
    }

    fn is_wpd_object_missing_msg(msg: &str) -> bool {
        let lower = msg.to_ascii_lowercase();
        // 0x80042009 = WPD_ERROR_INVALID_OBJECT_ID
        // 0x80070002 = ERROR_FILE_NOT_FOUND
        // 0x80070003 = ERROR_PATH_NOT_FOUND
        // 0x80070490 = ERROR_NOT_FOUND
        lower.contains("0x80042009")
            || lower.contains("80042009")
            || lower.contains("0x80070002")
            || lower.contains("80070002")
            || lower.contains("0x80070003")
            || lower.contains("80070003")
            || lower.contains("0x80070490")
            || lower.contains("80070490")
    }

    fn delete_single_wpd_object_with_mode(
        dev: &OpenWpdDevice,
        object_id: &str,
        recursive: bool,
    ) -> AppResult<()> {
        let collection: IPortableDevicePropVariantCollection = unsafe {
            CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|e| AppError::Internal(format!("创建 WPD 删除集合失败: {e}")))?;

        let pv_id = PropVariantGuard::new_lpwstr(object_id)?;
        unsafe { collection.Add(pv_id.as_ptr()) }
            .map_err(|e| AppError::Io(format!("向 WPD 删除集合添加对象 ID 失败: {e}")))?;

        let flag = if recursive {
            PORTABLE_DEVICE_DELETE_WITH_RECURSION.0 as u32
        } else {
            PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32
        };

        let mut results: Option<IPortableDevicePropVariantCollection> = None;
        unsafe { dev.content.Delete(flag, &collection, &mut results) }
            .map_err(|e| AppError::Io(format!("MTP 删除对象失败 ({object_id}): {e}")))?;

        if let Some(res_coll) = results {
            let mut count: u32 = 0;
            if unsafe { res_coll.GetCount(&mut count as *mut u32 as *const u32) }.is_ok() {
                for i in 0..count {
                    let mut pv_res = PropVariantGuard(PROPVARIANT::default());
                    if unsafe {
                        res_coll.GetAt(
                            i,
                            &mut pv_res.0 as *mut PROPVARIANT as *const PROPVARIANT,
                        )
                    }
                    .is_ok()
                    {
                        if let Some(hr) = pv_res.as_hresult() {
                            hr.ok().map_err(|e| {
                                AppError::Io(format!("MTP 删除子项返回错误 ({object_id}): {e}"))
                            })?;
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn delete_single_wpd_object_no_recursion(
        dev: &OpenWpdDevice,
        object_id: &str,
    ) -> AppResult<()> {
        delete_single_wpd_object_with_mode(dev, object_id, false)
    }

    /// Resolve a requested WPD `ObjectID` against the live MTP session, automatically falling back
    /// to walking `hint.relative_path` from the matching storage if Android MTP reassigned handles
    /// across USB reconnects (`0x80042009`) or recycled the old handle onto a different filename.
    /// Returns `Ok(None)` if the object is confirmed already absent on the device (ghost cache entry).
    fn resolve_live_wpd_delete_target(
        dev: &OpenWpdDevice,
        requested_oid: &str,
        hint: Option<&WpdDeleteTargetHint>,
        live_storages: &[DapStorageInfo],
        verify_keys: &IPortableDeviceKeyCollection,
    ) -> AppResult<Option<String>> {
        let trimmed_oid = requested_oid.trim();
        let expected_leaf = hint.and_then(|h| {
            let rel = h.relative_path.trim().trim_matches('/');
            if rel.is_empty() {
                None
            } else {
                rel.rsplit('/').next().map(str::trim).filter(|s| !s.is_empty())
            }
        });

        let wide_oid = to_wide(trimmed_oid);
        match unsafe { dev.properties.GetValues(PCWSTR(wide_oid.as_ptr()), verify_keys) } {
            Ok(vals) => {
                let live_name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                    .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                    .unwrap_or_default();
                let name_matches = match expected_leaf {
                    Some(exp) if !live_name.is_empty() => live_name.eq_ignore_ascii_case(exp),
                    _ => true,
                };
                if name_matches {
                    return Ok(Some(trimmed_oid.to_string()));
                }
                debug!(
                    "WPD handle '{}' name '{}' differed from expected '{}'; resolving by relative path",
                    trimmed_oid,
                    live_name,
                    expected_leaf.unwrap_or("")
                );
            }
            Err(err) => {
                let err_msg = err.to_string();
                if is_wpd_device_unreachable_msg(&err_msg) {
                    return Err(AppError::Io(format!(
                        "MTP 设备连接已中断 ({trimmed_oid}): {err}"
                    )));
                }
            }
        }

        // Fallback: resolve by walking `(storage, relative_path)` from snapshot hint.
        if let Some(h) = hint {
            let segments: Vec<&str> = h
                .relative_path
                .split('/')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !segments.is_empty() {
                let mut candidate_storages: Vec<&DapStorageInfo> = Vec::new();
                for s in live_storages {
                    if !h.storage_id.is_empty() && s.storage_id == h.storage_id {
                        candidate_storages.push(s);
                    }
                }
                for s in live_storages {
                    if !h.storage_name.is_empty()
                        && s.name.eq_ignore_ascii_case(&h.storage_name)
                        && !candidate_storages.iter().any(|c| c.storage_id == s.storage_id)
                    {
                        candidate_storages.push(s);
                    }
                }
                for s in live_storages {
                    if !candidate_storages.iter().any(|c| c.storage_id == s.storage_id) {
                        candidate_storages.push(s);
                    }
                }

                for storage in candidate_storages {
                    let mut cur_id = storage.storage_id.clone();
                    let mut matched_all = true;
                    for (idx, &seg) in segments.iter().enumerate() {
                        let is_last = idx + 1 == segments.len();
                        let folders_only = !is_last || h.is_dir;
                        match find_child_by_name(dev, &cur_id, seg, folders_only)? {
                            Some((found_oid, _, _)) => {
                                cur_id = found_oid;
                            }
                            None => {
                                matched_all = false;
                                break;
                            }
                        }
                    }
                    if matched_all && cur_id != storage.storage_id {
                        debug!(
                            "Resolved stale WPD handle '{}' -> live handle '{}' via path '{}'",
                            trimmed_oid, cur_id, h.relative_path
                        );
                        return Ok(Some(cur_id));
                    }
                }
            }
        }

        // Device & storages are live and responsive, and neither `requested_oid` nor `relative_path`
        // exists on the device anymore: treat as already-deleted ghost item so cache prunes cleanly.
        Ok(None)
    }

    /// Single-pass subtree collector (1 `GetValues` per object, zero duplicate COM calls):
    /// populates `leaf_files` (`(object_id, size_bytes)`) and bottom-up `dirs_post_order` (`object_id`).
    fn collect_wpd_subtree_for_delete(
        dev: &OpenWpdDevice,
        object_id: &str,
        keys: &IPortableDeviceKeyCollection,
        visited: &mut HashSet<String>,
        leaf_files: &mut Vec<(String, u64)>,
        dirs_post_order: &mut Vec<String>,
        depth: usize,
    ) -> AppResult<()> {
        if depth > MAX_WPD_SCAN_DEPTH + 2 || !visited.insert(object_id.to_string()) {
            return Ok(());
        }

        let wide_oid = to_wide(object_id);
        let vals = match unsafe { dev.properties.GetValues(PCWSTR(wide_oid.as_ptr()), keys) } {
            Ok(v) => v,
            Err(err) => {
                let msg = err.to_string();
                if is_wpd_object_missing_msg(&msg) {
                    return Ok(());
                }
                return Err(AppError::Io(format!(
                    "读取 MTP 待删除对象属性失败 ({object_id}): {err}"
                )));
            }
        };

        let is_folder = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE) == Some(WPD_CONTENT_TYPE_FOLDER);
        if !is_folder {
            let sz = get_u64_value(&vals, &WPD_OBJECT_SIZE).unwrap_or(0);
            leaf_files.push((object_id.to_string(), sz));
            return Ok(());
        }

        collect_wpd_folder_children_for_delete(
            dev,
            object_id,
            keys,
            visited,
            leaf_files,
            dirs_post_order,
            depth,
        )
    }

    fn collect_wpd_folder_children_for_delete(
        dev: &OpenWpdDevice,
        folder_oid: &str,
        keys: &IPortableDeviceKeyCollection,
        visited: &mut HashSet<String>,
        leaf_files: &mut Vec<(String, u64)>,
        dirs_post_order: &mut Vec<String>,
        depth: usize,
    ) -> AppResult<()> {
        if depth <= MAX_WPD_SCAN_DEPTH + 2 {
            let children = match enumerate_child_ids(&dev.content, folder_oid) {
                Ok(c) => c,
                Err(err) => {
                    if is_wpd_object_missing_msg(&err.to_string()) {
                        return Ok(());
                    }
                    return Err(err);
                }
            };

            let mut sub_dirs = Vec::new();
            for cid in children {
                if !visited.insert(cid.clone()) {
                    continue;
                }
                let wide_cid = to_wide(&cid);
                let Ok(c_vals) =
                    (unsafe { dev.properties.GetValues(PCWSTR(wide_cid.as_ptr()), keys) })
                else {
                    continue;
                };
                let is_child_dir = get_guid_value(&c_vals, &WPD_OBJECT_CONTENT_TYPE)
                    == Some(WPD_CONTENT_TYPE_FOLDER);
                if is_child_dir {
                    sub_dirs.push(cid);
                } else {
                    let sz = get_u64_value(&c_vals, &WPD_OBJECT_SIZE).unwrap_or(0);
                    leaf_files.push((cid, sz));
                }
            }

            for sub_dir in sub_dirs {
                collect_wpd_folder_children_for_delete(
                    dev,
                    &sub_dir,
                    keys,
                    visited,
                    leaf_files,
                    dirs_post_order,
                    depth + 1,
                )?;
            }
        }

        dirs_post_order.push(folder_oid.to_string());
        Ok(())
    }

    fn delete_wpd_leaf_chunk_on_open(
        dev: &OpenWpdDevice,
        chunk: &[(String, u64)],
    ) -> AppResult<(u32, u64)> {
        if chunk.is_empty() {
            return Ok((0, 0));
        }

        if chunk.len() > 1 {
            if let Ok(collection) = unsafe {
                CoCreateInstance::<_, IPortableDevicePropVariantCollection>(
                    &PortableDevicePropVariantCollection,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
            } {
                let mut added_all = true;
                for (oid, _) in chunk {
                    match PropVariantGuard::new_lpwstr(oid) {
                        Ok(pv) => {
                            if unsafe { collection.Add(pv.as_ptr()) }.is_err() {
                                added_all = false;
                                break;
                            }
                        }
                        Err(_) => {
                            added_all = false;
                            break;
                        }
                    }
                }

                if added_all {
                    let mut results: Option<IPortableDevicePropVariantCollection> = None;
                    let batch_res = unsafe {
                        dev.content.Delete(
                            PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32,
                            &collection,
                            &mut results,
                        )
                    };
                    if batch_res.is_ok() {
                        if let Some(ref res_coll) = results {
                            let mut count: u32 = 0;
                            if unsafe { res_coll.GetCount(&mut count as *mut u32 as *const u32) }
                                .is_ok()
                                && count as usize == chunk.len()
                            {
                                let mut del_count: u32 = 0;
                                let mut del_bytes: u64 = 0;
                                let mut failed_indices: Vec<usize> = Vec::new();
                                for (idx, (_, sz)) in chunk.iter().enumerate() {
                                    let mut pv_res = PropVariantGuard(PROPVARIANT::default());
                                    let got = unsafe {
                                        res_coll.GetAt(
                                            idx as u32,
                                            &mut pv_res.0 as *mut PROPVARIANT as *const PROPVARIANT,
                                        )
                                    };
                                    if got.is_ok() {
                                        match pv_res.as_hresult() {
                                            Some(hr) if hr == S_OK => {
                                                del_count = del_count.saturating_add(1);
                                                del_bytes = del_bytes.saturating_add(*sz);
                                            }
                                            Some(hr)
                                                if is_wpd_object_missing_msg(&format!(
                                                    "0x{:08x}",
                                                    hr.0 as u32
                                                )) =>
                                            {
                                                // Companion file was auto-removed by Android MediaProvider
                                                del_count = del_count.saturating_add(1);
                                                del_bytes = del_bytes.saturating_add(*sz);
                                            }
                                            _ => failed_indices.push(idx),
                                        }
                                    } else {
                                        failed_indices.push(idx);
                                    }
                                }
                                if failed_indices.is_empty() {
                                    return Ok((del_count, del_bytes));
                                }
                                for idx in failed_indices {
                                    let (ref oid, sz) = chunk[idx];
                                    match delete_single_wpd_object_no_recursion(dev, oid) {
                                        Ok(()) => {
                                            del_count = del_count.saturating_add(1);
                                            del_bytes = del_bytes.saturating_add(sz);
                                        }
                                        Err(e) if is_wpd_object_missing_msg(&e.to_string()) => {
                                            del_count = del_count.saturating_add(1);
                                            del_bytes = del_bytes.saturating_add(sz);
                                        }
                                        Err(e) => return Err(e),
                                    }
                                }
                                return Ok((del_count, del_bytes));
                            }
                        } else {
                            let total_sz: u64 = chunk.iter().map(|(_, s)| *s).sum();
                            return Ok((chunk.len() as u32, total_sz));
                        }
                    } else if let Err(ref e) = batch_res {
                        if is_wpd_device_unreachable_msg(&e.to_string()) {
                            return Err(AppError::Io(format!("MTP 批量删除文件失败: {e}")));
                        }
                    }
                }
            }
        }

        // Single-item fallback path
        let mut del_count: u32 = 0;
        let mut del_bytes: u64 = 0;
        for (oid, sz) in chunk {
            match delete_single_wpd_object_no_recursion(dev, oid) {
                Ok(()) => {
                    del_count = del_count.saturating_add(1);
                    del_bytes = del_bytes.saturating_add(*sz);
                }
                Err(err) if is_wpd_object_missing_msg(&err.to_string()) => {
                    del_count = del_count.saturating_add(1);
                    del_bytes = del_bytes.saturating_add(*sz);
                }
                Err(err) => return Err(err),
            }
        }
        Ok((del_count, del_bytes))
    }

    fn delete_wpd_objects_on_open_with_hints(
        dev: &OpenWpdDevice,
        object_ids: &[String],
        hints: &[WpdDeleteTargetHint],
    ) -> AppResult<(u32, u64)> {
        let live_storages = enumerate_device_storages(dev)?;
        let protected_storages: HashSet<String> =
            live_storages.iter().map(|s| s.storage_id.clone()).collect();

        for oid in object_ids {
            let trimmed = oid.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("DEVICE")
                || protected_storages.contains(trimmed)
            {
                return Err(AppError::SecurityViolation(
                    "安全保护：禁止删除 MTP 设备根对象或顶层存储卷".to_string(),
                ));
            }
        }

        let hint_map: HashMap<&str, &WpdDeleteTargetHint> =
            hints.iter().map(|h| (h.object_id.trim(), h)).collect();

        let verify_keys = build_key_collection(&[
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
        ])?;
        let collect_keys = build_key_collection(&[WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_SIZE])?;

        let mut visited = HashSet::new();
        let mut leaf_files: Vec<(String, u64)> = Vec::new();
        let mut dirs_post_order: Vec<String> = Vec::new();

        for oid in object_ids {
            let trimmed = oid.trim();
            let hint = hint_map.get(trimmed).copied();
            if let Some(live_oid) = resolve_live_wpd_delete_target(
                dev,
                trimmed,
                hint,
                &live_storages,
                &verify_keys,
            )? {
                if live_oid.eq_ignore_ascii_case("DEVICE")
                    || protected_storages.contains(&live_oid)
                {
                    return Err(AppError::SecurityViolation(
                        "安全保护：禁止删除 MTP 设备根对象或顶层存储卷".to_string(),
                    ));
                }
                collect_wpd_subtree_for_delete(
                    dev,
                    &live_oid,
                    &collect_keys,
                    &mut visited,
                    &mut leaf_files,
                    &mut dirs_post_order,
                    0,
                )?;
            }
        }

        let mut deleted_count: u32 = 0;
        let mut freed_bytes: u64 = 0;

        // 1. Delete leaf files in 64-object MTP batches (30x fewer USB transactions on large albums).
        for chunk in leaf_files.chunks(64) {
            let (c_del, c_bytes) = delete_wpd_leaf_chunk_on_open(dev, chunk)?;
            deleted_count = deleted_count.saturating_add(c_del);
            freed_bytes = freed_bytes.saturating_add(c_bytes);
        }

        // 2. Delete now-empty directories bottom-up, with recursive fallback if Android MTP
        //    synthesized a hidden system entry inside the folder during file deletion.
        for dir_oid in dirs_post_order {
            match delete_single_wpd_object_with_mode(dev, &dir_oid, false) {
                Ok(()) => {
                    deleted_count = deleted_count.saturating_add(1);
                }
                Err(err) if is_wpd_object_missing_msg(&err.to_string()) => {
                    deleted_count = deleted_count.saturating_add(1);
                }
                Err(first_err) => {
                    if is_wpd_device_unreachable_msg(&first_err.to_string()) {
                        return Err(first_err);
                    }
                    match delete_single_wpd_object_with_mode(dev, &dir_oid, true) {
                        Ok(()) => {
                            deleted_count = deleted_count.saturating_add(1);
                        }
                        Err(rec_err) if is_wpd_object_missing_msg(&rec_err.to_string()) => {
                            deleted_count = deleted_count.saturating_add(1);
                        }
                        Err(_) => return Err(first_err),
                    }
                }
            }
        }

        Ok((deleted_count, freed_bytes))
    }

    fn delete_wpd_objects_on_open(
        dev: &OpenWpdDevice,
        object_ids: &[String],
    ) -> AppResult<(u32, u64)> {
        delete_wpd_objects_on_open_with_hints(dev, object_ids, &[])
    }

    pub fn delete_wpd_objects(pnp_id: &str, object_ids: &[String]) -> AppResult<(u32, u64)> {
        delete_wpd_objects_with_hints(pnp_id, object_ids, &[])
    }

    pub fn delete_wpd_objects_with_hints(
        pnp_id: &str,
        object_ids: &[String],
        hints: &[WpdDeleteTargetHint],
    ) -> AppResult<(u32, u64)> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;
        delete_wpd_objects_on_open_with_hints(&opened, object_ids, hints)
    }

    fn is_wpd_device_unreachable_msg(msg: &str) -> bool {
        let lower = msg.to_ascii_lowercase();
        lower.contains("0x80070141")
            || lower.contains("80070141")
            || lower.contains("unreachable")
            || lower.contains("disconnected")
            || lower.contains("device_unreachable")
            || msg.contains("无法连接至设备")
            || msg.contains("无法连接到设备")
            || msg.contains("设备未连接")
    }

    /// Fast batch deletion for known leaf WPD/MTP objects (e.g. `._*` / `.DS_Store` junk files)
    /// without redundant per-item `GetValues` calls.
    pub fn delete_wpd_leaf_batch(pnp_id: &str, leaf_object_ids: &[String]) -> AppResult<u32> {
        if leaf_object_ids.is_empty() {
            return Ok(0);
        }

        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        let protected_storages: HashSet<String> = enumerate_device_storages(&opened)?
            .into_iter()
            .map(|s| s.storage_id)
            .collect();

        let mut seen: HashSet<&str> = HashSet::with_capacity(leaf_object_ids.len());
        let mut filtered: Vec<&str> = Vec::with_capacity(leaf_object_ids.len());
        for oid in leaf_object_ids {
            let trimmed = oid.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("DEVICE")
                || protected_storages.contains(trimmed)
            {
                continue;
            }
            if seen.insert(trimmed) {
                filtered.push(trimmed);
            }
        }
        if filtered.is_empty() {
            return Ok(0);
        }

        let collection: IPortableDevicePropVariantCollection = unsafe {
            CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|e| AppError::Internal(format!("创建 WPD 批量删除集合失败: {e}")))?;

        for &oid in &filtered {
            let pv_id = PropVariantGuard::new_lpwstr(oid)?;
            unsafe { collection.Add(pv_id.as_ptr()) }
                .map_err(|e| AppError::Io(format!("向 WPD 批量删除集合添加对象 ID 失败: {e}")))?;
        }

        let mut results: Option<IPortableDevicePropVariantCollection> = None;
        let batch_res = unsafe {
            opened.content.Delete(
                PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32,
                &collection,
                &mut results,
            )
        };

        match batch_res {
            Ok(()) => {
                let deleted_count = if let Some(res_coll) = results {
                    let mut count: u32 = 0;
                    if unsafe { res_coll.GetCount(&mut count as *mut u32 as *const u32) }.is_ok()
                        && count > 0
                    {
                        let mut ok_count: u32 = 0;
                        for i in 0..count {
                            let mut pv_res = PropVariantGuard(PROPVARIANT::default());
                            if unsafe {
                                res_coll.GetAt(
                                    i,
                                    &mut pv_res.0 as *mut PROPVARIANT as *const PROPVARIANT,
                                )
                            }
                            .is_ok()
                                && pv_res.as_hresult() == Some(S_OK)
                            {
                                ok_count = ok_count.saturating_add(1);
                            }
                        }
                        ok_count
                    } else {
                        filtered.len() as u32
                    }
                } else {
                    filtered.len() as u32
                };
                Ok(deleted_count)
            }
            Err(batch_err) => {
                if is_wpd_device_unreachable_msg(&batch_err.to_string()) {
                    return Err(AppError::Io(format!("MTP 批量删除失败: {batch_err}")));
                }
                warn!(
                    "WPD batch Delete ({} leaf items) failed ({batch_err}); falling back to single-item delete",
                    filtered.len()
                );
                let mut deleted_count: u32 = 0;
                for &oid in &filtered {
                    match delete_single_wpd_object_no_recursion(&opened, oid) {
                        Ok(()) => {
                            deleted_count = deleted_count.saturating_add(1);
                        }
                        Err(item_err) => {
                            if is_wpd_device_unreachable_msg(&item_err.to_string()) {
                                if deleted_count > 0 {
                                    return Ok(deleted_count);
                                }
                                return Err(item_err);
                            }
                            debug!(
                                "WPD fallback single delete ignored object '{oid}': {item_err}"
                            );
                        }
                    }
                }
                Ok(deleted_count)
            }
        }
    }

    fn rename_wpd_object_direct(
        dev: &OpenWpdDevice,
        object_id: &str,
        new_name: &str,
    ) -> AppResult<()> {
        let values: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| AppError::Internal(format!("创建重命名属性集合失败: {e}")))?;
        let wide_oid = to_wide(object_id);
        let wide_name = to_wide(new_name);

        unsafe {
            values
                .SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(wide_name.as_ptr()))
                .map_err(|e| AppError::Io(format!("设置新文件名失败: {e}")))?;
        }

        let res = unsafe { dev.properties.SetValues(PCWSTR(wide_oid.as_ptr()), &values) }
            .map_err(|e| AppError::Io(format!("MTP 重命名 SetValues 失败: {e}")))?;

        // CRITICAL: Always inspect the per-key HRESULT in SetValues result!
        if let Ok(hr) = unsafe { res.GetErrorValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) } {
            hr.ok().map_err(|e| {
                AppError::Io(format!(
                    "MTP 设备拒绝重命名 ({object_id} -> {new_name}): {e}"
                ))
            })?;
        }

        Ok(())
    }

    fn move_or_copy_wpd_children(
        dev: &OpenWpdDevice,
        src_folder_id: &str,
        dst_folder_id: &str,
        cache_dir: &Path,
        depth: usize,
    ) -> AppResult<()> {
        if depth > MAX_WPD_SCAN_DEPTH {
            return Ok(());
        }
        let child_ids = enumerate_child_ids(&dev.content, src_folder_id)?;
        if child_ids.is_empty() {
            return Ok(());
        }

        // First try native MTP Move for all immediate children.
        let move_coll: IPortableDevicePropVariantCollection = unsafe {
            CoCreateInstance(
                &PortableDevicePropVariantCollection,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .map_err(|e| AppError::Internal(format!("创建 WPD Move 集合失败: {e}")))?;

        for cid in &child_ids {
            let pv = PropVariantGuard::new_lpwstr(cid)?;
            unsafe { move_coll.Add(pv.as_ptr()) }
                .map_err(|e| AppError::Io(format!("向 WPD Move 集合添加对象 ID 失败: {e}")))?;
        }
        let wide_dst = to_wide(dst_folder_id);
        let mut move_results: Option<IPortableDevicePropVariantCollection> = None;
        let move_ok = unsafe {
            dev.content
                .Move(&move_coll, PCWSTR(wide_dst.as_ptr()), &mut move_results)
        }
        .is_ok()
            && check_propvariant_results_ok(&move_results);

        if move_ok {
            return Ok(());
        }

        // Fallback: recursively stage-download and re-upload each child into the new folder.
        let keys = build_key_collection(&[
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
        ])?;
        fs::create_dir_all(cache_dir)?;

        for cid in child_ids {
            let wide_cid = to_wide(&cid);
            let vals = unsafe { dev.properties.GetValues(PCWSTR(wide_cid.as_ptr()), &keys) }
                .map_err(|e| AppError::Io(format!("读取待迁移对象属性失败: {e}")))?;
            let is_dir = get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE)
                == Some(WPD_CONTENT_TYPE_FOLDER);
            let name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                .unwrap_or_else(|| cid.clone());

            if is_dir {
                let new_sub = create_wpd_folder_on_open(dev, dst_folder_id, &name)?;
                move_or_copy_wpd_children(dev, &cid, &new_sub, cache_dir, depth + 1)?;
            } else {
                let tmp_file =
                    cache_dir.join(format!("move_{}_{}", Uuid::new_v4().simple(), sanitize_dap_entry_name(&name)?));
                let _guard = TempFileGuard(tmp_file.clone());
                download_wpd_object_on_open(dev, &cid, &tmp_file)?;
                upload_file_to_wpd_open(dev, dst_folder_id, &tmp_file, &name, |_| {})?;
            }
        }
        Ok(())
    }

    fn check_propvariant_results_ok(
        results: &Option<IPortableDevicePropVariantCollection>,
    ) -> bool {
        let Some(coll) = results else {
            return true;
        };
        let mut count: u32 = 0;
        if unsafe { coll.GetCount(&mut count as *mut u32 as *const u32) }.is_err() {
            return false;
        }
        for i in 0..count {
            let mut pv = PropVariantGuard(PROPVARIANT::default());
            if unsafe { coll.GetAt(i, &mut pv.0 as *mut PROPVARIANT as *const PROPVARIANT) }
                .is_err()
            {
                return false;
            }
            if let Some(hr) = pv.as_hresult() {
                if hr.is_err() {
                    return false;
                }
            }
        }
        true
    }

    fn rename_wpd_folder_with_fallback(
        dev: &OpenWpdDevice,
        folder_oid: &str,
        new_folder_name: &str,
        cache_dir: &Path,
    ) -> AppResult<()> {
        let clean = sanitize_dap_entry_name(new_folder_name)?;
        if rename_wpd_object_direct(dev, folder_oid, &clean).is_ok() {
            return Ok(());
        }

        warn!(
            "Direct MTP folder rename rejected for {folder_oid}, falling back to create+move/copy+delete"
        );
        let keys = build_key_collection(&[WPD_OBJECT_PARENT_ID])?;
        let wide_oid = to_wide(folder_oid);
        let vals = unsafe { dev.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &keys) }
            .map_err(|e| AppError::Io(format!("读取原目录父 ID 失败: {e}")))?;
        let parent_id = get_string_value(&vals, &WPD_OBJECT_PARENT_ID)
            .ok_or_else(|| AppError::Io("原目录缺少 WPD_OBJECT_PARENT_ID".to_string()))?;

        let new_folder_id = create_wpd_folder_on_open(dev, &parent_id, &clean)?;
        move_or_copy_wpd_children(dev, folder_oid, &new_folder_id, cache_dir, 0)?;
        let _ = delete_wpd_objects_on_open(dev, &[folder_oid.to_string()])?;
        Ok(())
    }

    /// Safe zero-data-loss MTP track tag update & optional rename:
    /// download -> local tag edit -> upload staged `.hrd_tmp_<target>` + Commit -> delete old -> rename staged.
    pub fn update_wpd_track(
        pnp_id: &str,
        req: &DapUpdateTrackRequest,
        cache_dir: &Path,
    ) -> AppResult<(bool, bool)> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        let info_keys = build_key_collection(&[
            WPD_OBJECT_PARENT_ID,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
        ])?;
        let wide_oid = to_wide(&req.object_id);
        let vals = unsafe { opened.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &info_keys) }
            .map_err(|e| AppError::NotFound(format!("找不到 MTP 曲目对象: {e}")))?;

        let parent_id = get_string_value(&vals, &WPD_OBJECT_PARENT_ID)
            .ok_or_else(|| AppError::Io("曲目缺少父目录 ID".to_string()))?;
        let orig_name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
            .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
            .ok_or_else(|| AppError::Io("曲目缺少原始文件名".to_string()))?;

        let target_name = if let Some(requested) = req
            .new_file_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_new_file_name(&orig_name, requested)?
        } else {
            orig_name.clone()
        };
        let wants_rename = target_name != orig_name;

        let patch = AudioTagPatch {
            title: req.title.clone(),
            artist: req.artist.clone(),
            album: req.album.clone(),
            track_no: req.track_no,
            disc_no: req.disc_no,
        };

        if patch.is_empty() {
            if wants_rename {
                rename_wpd_object_direct(&opened, &req.object_id, &target_name)?;
                return Ok((false, true));
            }
            return Ok((false, false));
        }

        fs::create_dir_all(cache_dir)?;
        let safe_local_name = sanitize_dap_entry_name(&orig_name)?;
        let staging_path = cache_dir.join(format!("edit_{}_{}", Uuid::new_v4().simple(), safe_local_name));
        let _tmp_guard = TempFileGuard(staging_path.clone());

        download_wpd_object_on_open(&opened, &req.object_id, &staging_path)?;
        let tags_written = write_audio_tags(&staging_path, &patch)?;

        if !tags_written {
            if wants_rename {
                rename_wpd_object_direct(&opened, &req.object_id, &target_name)?;
                return Ok((false, true));
            }
            return Ok((false, false));
        }

        if target_name.eq_ignore_ascii_case(&orig_name) {
            // Safe atomic-style swap: upload temp staging name + Commit, delete old, rename staged -> target.
            let staged_remote = format!(".hrd_tmp_{}", target_name);
            let new_oid =
                upload_file_to_wpd_open(&opened, &parent_id, &staging_path, &staged_remote, |_| {})?;
            delete_single_wpd_object_no_recursion(&opened, &req.object_id)?;
            let staged_oid = if !new_oid.is_empty() {
                new_oid
            } else {
                find_child_by_name(&opened, &parent_id, &staged_remote, false)?
                    .map(|(id, _, _)| id)
                    .ok_or_else(|| AppError::Io("上传临时文件后无法定位对象 ID".to_string()))?
            };
            rename_wpd_object_direct(&opened, &staged_oid, &target_name)?;
            Ok((true, wants_rename))
        } else {
            // Target filename is distinct: upload directly under target name + Commit, then delete old.
            let _ =
                upload_file_to_wpd_open(&opened, &parent_id, &staging_path, &target_name, |_| {})?;
            delete_single_wpd_object_no_recursion(&opened, &req.object_id)?;
            Ok((true, true))
        }
    }

    pub fn update_wpd_album(
        pnp_id: &str,
        req: &DapUpdateAlbumRequest,
        cache_dir: &Path,
    ) -> AppResult<(u32, bool, bool)> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        let protected_storages: HashSet<String> = enumerate_device_storages(&opened)?
            .into_iter()
            .map(|s| s.storage_id)
            .collect();

        let mut updated_count: u32 = 0;
        let mut tags_written = false;

        if req.update_embedded_tags {
            let patch = AudioTagPatch {
                title: None,
                artist: req.artist.clone(),
                album: req.album_title.clone(),
                track_no: None,
                disc_no: None,
            };
            if !patch.is_empty() {
                let keys = build_key_collection(&[
                    WPD_OBJECT_CONTENT_TYPE,
                    WPD_OBJECT_ORIGINAL_FILE_NAME,
                    WPD_OBJECT_NAME,
                ])?;
                let child_ids = enumerate_child_ids(&opened.content, &req.folder_object_id)?;
                fs::create_dir_all(cache_dir)?;

                for cid in child_ids {
                    let wide_cid = to_wide(&cid);
                    let Ok(vals) =
                        (unsafe { opened.properties.GetValues(PCWSTR(wide_cid.as_ptr()), &keys) })
                    else {
                        continue;
                    };
                    if get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE)
                        == Some(WPD_CONTENT_TYPE_FOLDER)
                    {
                        continue;
                    }
                    let orig_name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                        .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                        .unwrap_or_default();
                    if !is_dap_audio_filename(&orig_name) {
                        continue;
                    }

                    let safe_local = sanitize_dap_entry_name(&orig_name)?;
                    let staging_path = cache_dir
                        .join(format!("edit_{}_{}", Uuid::new_v4().simple(), safe_local));
                    let _guard = TempFileGuard(staging_path.clone());

                    if let Err(e) = download_wpd_object_on_open(&opened, &cid, &staging_path) {
                        warn!("Failed downloading MTP track {orig_name} for album tag edit: {e}");
                        continue;
                    }
                    match write_audio_tags(&staging_path, &patch) {
                        Ok(true) => {
                            let staged_remote = format!(".hrd_tmp_{}", orig_name);
                            let new_oid = upload_file_to_wpd_open(
                                &opened,
                                &req.folder_object_id,
                                &staging_path,
                                &staged_remote,
                                |_| {},
                            )?;
                            delete_single_wpd_object_no_recursion(&opened, &cid)?;
                            let staged_oid = if !new_oid.is_empty() {
                                new_oid
                            } else {
                                find_child_by_name(
                                    &opened,
                                    &req.folder_object_id,
                                    &staged_remote,
                                    false,
                                )?
                                .map(|(id, _, _)| id)
                                .ok_or_else(|| {
                                    AppError::Io("上传临时曲目后无法定位对象 ID".to_string())
                                })?
                            };
                            rename_wpd_object_direct(&opened, &staged_oid, &orig_name)?;
                            tags_written = true;
                            updated_count = updated_count.saturating_add(1);
                        }
                        Ok(false) => {}
                        Err(e) => {
                            warn!("Failed writing album tags to MTP track {orig_name}: {e}");
                        }
                    }
                }
            }
        }

        let mut renamed = false;
        if let Some(requested_folder) = req
            .new_folder_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if req.folder_object_id.eq_ignore_ascii_case("DEVICE")
                || protected_storages.contains(&req.folder_object_id)
            {
                return Err(AppError::SecurityViolation(
                    "安全保护：禁止重命名存储根目录".to_string(),
                ));
            }
            let keys = build_key_collection(&[WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_NAME])?;
            let wide_oid = to_wide(&req.folder_object_id);
            let current_name = unsafe { opened.properties.GetValues(PCWSTR(wide_oid.as_ptr()), &keys) }
                .ok()
                .and_then(|v| {
                    get_string_value(&v, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                        .or_else(|| get_string_value(&v, &WPD_OBJECT_NAME))
                })
                .unwrap_or_default();
            let clean = sanitize_dap_entry_name(requested_folder)?;
            if clean != current_name {
                rename_wpd_folder_with_fallback(&opened, &req.folder_object_id, &clean, cache_dir)?;
                renamed = true;
                if updated_count == 0 {
                    updated_count = 1;
                }
            }
        }

        Ok((updated_count, tags_written, renamed))
    }

    /// Upload a new `cover.<ext>` image to a WPD/MTP album folder (replacing any existing
    /// `cover.*` image), save a fresh copy in `covers_cache_dir`, and optionally embed artwork
    /// into supported audio tracks inside that album folder.
    #[allow(clippy::too_many_arguments)]
    pub fn set_wpd_album_cover(
        device_id: &str,
        pnp_id: &str,
        folder_object_id: &str,
        image_bytes: &[u8],
        ext: &str,
        mime: &str,
        embed_to_tracks: bool,
        cache_dir: &Path,
        covers_cache_dir: &Path,
    ) -> AppResult<(PathBuf, bool, u32)> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        let keys = build_key_collection(&[
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
        ])?;
        let child_ids = enumerate_child_ids(&opened.content, folder_object_id)?;

        let mut existing_cover_oids: Vec<String> = Vec::new();
        let mut audio_children: Vec<(String, String)> = Vec::new();

        for cid in child_ids {
            let wide_cid = to_wide(&cid);
            let Ok(vals) =
                (unsafe { opened.properties.GetValues(PCWSTR(wide_cid.as_ptr()), &keys) })
            else {
                continue;
            };
            if get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE) == Some(WPD_CONTENT_TYPE_FOLDER) {
                continue;
            }
            let orig_name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
                .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
                .unwrap_or_default();
            if orig_name.is_empty() {
                continue;
            }
            let is_existing_cover = Path::new(&orig_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("cover"))
                && is_dap_cover_image_filename(&orig_name);
            if is_existing_cover {
                existing_cover_oids.push(cid);
            } else if embed_to_tracks && is_dap_audio_filename(&orig_name) {
                audio_children.push((cid, orig_name));
            }
        }

        // Remove any previous `cover.*` on the player so the new cover is authoritative.
        for old_oid in existing_cover_oids {
            if let Err(err) = delete_single_wpd_object_no_recursion(&opened, &old_oid) {
                warn!("Failed removing old WPD cover object {old_oid}: {err}");
            }
        }

        fs::create_dir_all(cache_dir)?;
        let target_cover_name = format!("cover.{ext}");
        let staging_cover = cache_dir.join(format!("cov_{}.{ext}", Uuid::new_v4().simple()));
        let _cover_tmp_guard = TempFileGuard(staging_cover.clone());
        fs::write(&staging_cover, image_bytes)?;

        let uploaded_oid = upload_file_to_wpd_open(
            &opened,
            folder_object_id,
            &staging_cover,
            &target_cover_name,
            |_| {},
        )?;

        let resolved_cover_oid = if !uploaded_oid.is_empty() {
            uploaded_oid
        } else {
            find_child_by_name(&opened, folder_object_id, &target_cover_name, false)?
                .map(|(oid, _, _)| oid)
                .unwrap_or_else(|| format!("{folder_object_id}_cover"))
        };

        // Persist a fresh local cached copy immediately so the UI renders without re-downloading.
        fs::create_dir_all(covers_cache_dir)?;
        let cache_hash = stable_dap_id(&format!("{}{}", device_id, resolved_cover_oid));
        let cached_cover_path = covers_cache_dir.join(format!("{cache_hash}.{ext}"));
        let cache_tmp =
            covers_cache_dir.join(format!(".hrd_cov_{}.tmp", Uuid::new_v4().simple()));
        fs::write(&cache_tmp, image_bytes)?;
        if cached_cover_path.exists() {
            let _ = fs::remove_file(&cached_cover_path);
        }
        fs::rename(&cache_tmp, &cached_cover_path).map_err(|e| {
            let _ = fs::remove_file(&cache_tmp);
            AppError::Io(format!("保存本地封面缓存失败: {e}"))
        })?;

        let mut embedded_tracks_updated: u32 = 0;
        if embed_to_tracks {
            for (cid, orig_name) in audio_children {
                let Ok(safe_local) = sanitize_dap_entry_name(&orig_name) else {
                    continue;
                };
                let staging_track =
                    cache_dir.join(format!("covemb_{}_{}", Uuid::new_v4().simple(), safe_local));
                let _track_tmp_guard = TempFileGuard(staging_track.clone());

                if let Err(err) = download_wpd_object_on_open(&opened, &cid, &staging_track) {
                    warn!("Failed pulling MTP track '{orig_name}' for cover embedding: {err}");
                    continue;
                }

                match write_audio_cover(&staging_track, image_bytes, mime) {
                    Ok(true) => {
                        let staged_remote = format!(".hrd_tmp_{}", orig_name);
                        match upload_file_to_wpd_open(
                            &opened,
                            folder_object_id,
                            &staging_track,
                            &staged_remote,
                            |_| {},
                        ) {
                            Ok(new_oid) => {
                                if let Err(err) =
                                    delete_single_wpd_object_no_recursion(&opened, &cid)
                                {
                                    warn!(
                                        "Failed removing old MTP track '{orig_name}' after cover embed: {err}"
                                    );
                                    continue;
                                }
                                let staged_oid = if !new_oid.is_empty() {
                                    Some(new_oid)
                                } else {
                                    find_child_by_name(
                                        &opened,
                                        folder_object_id,
                                        &staged_remote,
                                        false,
                                    )
                                    .ok()
                                    .flatten()
                                    .map(|(id, _, _)| id)
                                };
                                if let Some(soid) = staged_oid {
                                    if let Err(err) =
                                        rename_wpd_object_direct(&opened, &soid, &orig_name)
                                    {
                                        warn!(
                                            "Failed renaming embedded MTP track '{orig_name}': {err}"
                                        );
                                    } else {
                                        embedded_tracks_updated =
                                            embedded_tracks_updated.saturating_add(1);
                                    }
                                }
                            }
                            Err(err) => {
                                warn!(
                                    "Failed uploading embedded-cover MTP track '{orig_name}': {err}"
                                );
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(err) => {
                        warn!("Failed embedding cover into MTP track '{orig_name}': {err}");
                    }
                }
            }
        }

        Ok((cached_cover_path, true, embedded_tracks_updated))
    }

    pub fn sync_files_to_wpd<F>(
        pnp_id: &str,
        storage_id: &str,
        target_rel_dir: &str,
        files: &[SyncFileItem],
        overwrite_existing: bool,
        mut on_progress: F,
    ) -> AppResult<(u32, u32, u64)>
    where
        F: FnMut(&str, u32, u64),
    {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;

        let base_folder_id = ensure_wpd_folder_path(&opened, storage_id, target_rel_dir)?;
        let mut folder_cache: HashMap<String, String> = HashMap::new();
        folder_cache.insert(String::new(), base_folder_id.clone());

        let mut files_copied: u32 = 0;
        let mut files_skipped: u32 = 0;
        let mut bytes_transferred: u64 = 0;

        for (idx, item) in files.iter().enumerate() {
            let (rel_subdir, file_name) = match item.rel_path.rsplit_once('/') {
                Some((sub, fname)) => (sub.to_string(), fname.to_string()),
                None => (String::new(), item.rel_path.clone()),
            };
            let clean_fname = sanitize_dap_entry_name(&file_name)?;

            let parent_oid = if let Some(cached) = folder_cache.get(&rel_subdir) {
                cached.clone()
            } else {
                let mut cur = base_folder_id.clone();
                let mut accum = String::new();
                for seg in rel_subdir.split('/').filter(|s| !s.trim().is_empty()) {
                    let clean_seg = sanitize_dap_entry_name(seg)?;
                    if !accum.is_empty() {
                        accum.push('/');
                    }
                    accum.push_str(&clean_seg);
                    if let Some(c) = folder_cache.get(&accum) {
                        cur = c.clone();
                    } else {
                        cur = create_wpd_folder_on_open(&opened, &cur, &clean_seg)?;
                        folder_cache.insert(accum.clone(), cur.clone());
                    }
                }
                cur
            };

            if let Some((existing_oid, false, existing_size)) =
                find_child_by_name(&opened, &parent_oid, &clean_fname, false)?
            {
                if !overwrite_existing && existing_size == item.size_bytes {
                    files_skipped = files_skipped.saturating_add(1);
                    on_progress(&clean_fname, (idx + 1) as u32, bytes_transferred);
                    continue;
                }
                // Overwriting or replacing mismatched size: delete existing before uploading.
                delete_single_wpd_object_no_recursion(&opened, &existing_oid)?;
            }

            let mut file_written: u64 = 0;
            upload_file_to_wpd_open(&opened, &parent_oid, &item.src_path, &clean_fname, |delta| {
                file_written = file_written.saturating_add(delta);
                on_progress(
                    &clean_fname,
                    idx as u32,
                    bytes_transferred.saturating_add(file_written),
                );
            })?;

            bytes_transferred = bytes_transferred.saturating_add(file_written);
            files_copied = files_copied.saturating_add(1);
            on_progress(&clean_fname, (idx + 1) as u32, bytes_transferred);
        }

        Ok((files_copied, files_skipped, bytes_transferred))
    }

    pub fn import_wpd_items_to_local(
        pnp_id: &str,
        object_ids: &[String],
        dest_dir: &Path,
    ) -> AppResult<(u32, u64)> {
        let _com = ComInitGuard::new()?;
        let opened = OpenWpdDevice::open(pnp_id)?;
        fs::create_dir_all(dest_dir)?;

        let keys = build_key_collection(&[
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
        ])?;

        let mut files_imported: u32 = 0;
        let mut bytes_copied: u64 = 0;

        for oid in object_ids {
            import_wpd_node_recursive(
                &opened,
                oid,
                dest_dir,
                &keys,
                0,
                &mut files_imported,
                &mut bytes_copied,
            )?;
        }

        Ok((files_imported, bytes_copied))
    }

    fn import_wpd_node_recursive(
        dev: &OpenWpdDevice,
        object_id: &str,
        dest_dir: &Path,
        keys: &IPortableDeviceKeyCollection,
        depth: usize,
        files_imported: &mut u32,
        bytes_copied: &mut u64,
    ) -> AppResult<()> {
        if depth > MAX_WPD_SCAN_DEPTH {
            return Ok(());
        }
        let wide_oid = to_wide(object_id);
        let vals = unsafe { dev.properties.GetValues(PCWSTR(wide_oid.as_ptr()), keys) }
            .map_err(|e| AppError::NotFound(format!("读取 MTP 对象失败 ({object_id}): {e}")))?;

        let is_dir =
            get_guid_value(&vals, &WPD_OBJECT_CONTENT_TYPE) == Some(WPD_CONTENT_TYPE_FOLDER);
        let name = get_string_value(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME)
            .or_else(|| get_string_value(&vals, &WPD_OBJECT_NAME))
            .unwrap_or_else(|| object_id.to_string());
        if is_appledouble_or_hidden_junk(&name) {
            return Ok(());
        }
        let clean = sanitize_dap_entry_name(&name)?;

        if is_dir {
            let sub_dest = if depth == 0
                && dest_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&clean))
            {
                dest_dir.to_path_buf()
            } else {
                dest_dir.join(&clean)
            };
            fs::create_dir_all(&sub_dest)?;
            let children = enumerate_child_ids(&dev.content, object_id)?;
            for cid in children {
                import_wpd_node_recursive(
                    dev,
                    &cid,
                    &sub_dest,
                    keys,
                    depth + 1,
                    files_imported,
                    bytes_copied,
                )?;
            }
        } else {
            let target = dest_dir.join(&clean);
            let n = download_wpd_object_on_open(dev, object_id, &target)?;
            *files_imported = files_imported.saturating_add(1);
            *bytes_copied = bytes_copied.saturating_add(n);
        }

        Ok(())
    }
}

#[cfg(windows)]
pub use win_impl::{
    browse_wpd_folder, cache_wpd_cover_candidates, create_wpd_folder, delete_wpd_leaf_batch,
    delete_wpd_objects, delete_wpd_objects_with_hints, download_wpd_object_to_path,
    download_wpd_object_to_path_with_progress, find_wpd_junk_objects, import_wpd_items_to_local,
    list_wpd_devices, scan_wpd_library, scan_wpd_library_preemptible, set_wpd_album_cover,
    sync_files_to_wpd, update_wpd_album, update_wpd_track,
};

#[cfg(not(windows))]
pub fn list_wpd_devices(_preferred_id: Option<&str>) -> AppResult<Vec<DapDeviceInfo>> {
    Ok(Vec::new())
}

#[cfg(not(windows))]
pub fn scan_wpd_library(
    _device: &DapDeviceInfo,
    _pnp_id: &str,
    _covers_cache_dir: &Path,
    _cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> AppResult<WpdScanOutput> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn scan_wpd_library_preemptible(
    _device: &DapDeviceInfo,
    _pnp_id: &str,
    _covers_cache_dir: &Path,
    _cached_meta: &HashMap<String, CachedDapTrackMeta>,
    _should_preempt: &dyn Fn() -> bool,
) -> AppResult<Option<WpdScanOutput>> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn cache_wpd_cover_candidates(
    _pnp_id: &str,
    _device_id: &str,
    _candidates: &[WpdCoverCandidate],
    _covers_cache_dir: &Path,
) -> AppResult<Option<(String, i64)>> {
    Ok(None)
}

#[cfg(not(windows))]
pub fn find_wpd_junk_objects(_pnp_id: &str) -> AppResult<Vec<String>> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
#[allow(clippy::too_many_arguments)]
pub fn set_wpd_album_cover(
    _device_id: &str,
    _pnp_id: &str,
    _folder_object_id: &str,
    _image_bytes: &[u8],
    _ext: &str,
    _mime: &str,
    _embed_to_tracks: bool,
    _cache_dir: &Path,
    _covers_cache_dir: &Path,
) -> AppResult<(PathBuf, bool, u32)> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn browse_wpd_folder(
    _pnp_id: &str,
    _storage_id: &str,
    _parent_object_id: Option<&str>,
) -> AppResult<Vec<DapFolderEntry>> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn create_wpd_folder(
    _pnp_id: &str,
    _storage_id: &str,
    _parent_object_id: Option<&str>,
    _folder_name: &str,
) -> AppResult<DapFolderEntry> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn download_wpd_object_to_path_with_progress<F: FnMut(u64)>(
    _pnp_id: &str,
    _object_id: &str,
    _dest_path: &Path,
    _on_progress: F,
) -> AppResult<u64> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn download_wpd_object_to_path(
    _pnp_id: &str,
    _object_id: &str,
    _dest_path: &Path,
) -> AppResult<u64> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn delete_wpd_objects(_pnp_id: &str, _object_ids: &[String]) -> AppResult<(u32, u64)> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn delete_wpd_objects_with_hints(
    _pnp_id: &str,
    _object_ids: &[String],
    _hints: &[WpdDeleteTargetHint],
) -> AppResult<(u32, u64)> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn delete_wpd_leaf_batch(_pnp_id: &str, _leaf_object_ids: &[String]) -> AppResult<u32> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn update_wpd_track(
    _pnp_id: &str,
    _req: &DapUpdateTrackRequest,
    _cache_dir: &Path,
) -> AppResult<(bool, bool)> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn update_wpd_album(
    _pnp_id: &str,
    _req: &DapUpdateAlbumRequest,
    _cache_dir: &Path,
) -> AppResult<(u32, bool, bool)> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn sync_files_to_wpd<F>(
    _pnp_id: &str,
    _storage_id: &str,
    _target_rel_dir: &str,
    _files: &[SyncFileItem],
    _overwrite_existing: bool,
    _on_progress: F,
) -> AppResult<(u32, u32, u64)>
where
    F: FnMut(&str, u32, u64),
{
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}

#[cfg(not(windows))]
pub fn import_wpd_items_to_local(
    _pnp_id: &str,
    _object_ids: &[String],
    _dest_dir: &Path,
) -> AppResult<(u32, u64)> {
    Err(crate::error::AppError::Internal(
        "WPD/MTP 仅支持 Windows 平台".to_string(),
    ))
}
