use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

pub const CDDA_SECTOR_BYTES: usize = 2352;
pub const CDDA_FRAMES_PER_SEC: u32 = 75;

pub const DRIVE_CDROM: u32 = 5;
pub const IOCTL_STORAGE_CHECK_VERIFY2: u32 = 0x002D_0800;
pub const IOCTL_STORAGE_CHECK_VERIFY: u32 = 0x002D_4800;
pub const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
pub const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;
pub const IOCTL_STORAGE_LOAD_MEDIA: u32 = 0x002D_480C;
pub const IOCTL_CDROM_READ_TOC: u32 = 0x0002_4000;
pub const IOCTL_CDROM_READ_TOC_EX: u32 = 0x0002_4054;
pub const IOCTL_CDROM_RAW_READ: u32 = 0x0002_403E;
pub const TRACK_MODE_CDDA: u32 = 2;

const MULTISESSION_GAP_SECTORS: u32 = 11_400;

const CDTEXT_PACK_TITLE: u8 = 0x80;
const CDTEXT_PACK_PERFORMER: u8 = 0x81;
const CDTEXT_PACK_UPC_ISRC: u8 = 0x8E;
const CDTEXT_PACK_SIZE_INFO: u8 = 0x8F;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawOpticalDrive {
    pub drive_letter: String,
    pub root_path: String,
    pub vendor: String,
    pub product: String,
    pub revision: String,
    pub friendly_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaVerifyStatus {
    pub media_present: bool,
    pub change_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawTocTrack {
    pub track_no: u8,
    pub start_lba: u32,
    pub sector_count: u32,
    pub is_audio: bool,
    pub has_preemphasis: bool,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawCdToc {
    pub first_track: u8,
    pub last_track: u8,
    pub leadout_lba: u32,
    pub audio_leadout_lba: u32,
    pub tracks: Vec<RawTocTrack>,
    pub has_audio_tracks: bool,
    pub has_data_tracks: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdTextMetadata {
    pub album_title: Option<String>,
    pub album_artist: Option<String>,
    pub upc_ean: Option<String>,
    pub track_titles: HashMap<u8, String>,
    pub track_artists: HashMap<u8, String>,
    pub track_isrcs: HashMap<u8, String>,
}

#[cfg(windows)]
mod win32 {
    use core::ffi::c_void;

    pub const INVALID_HANDLE_VALUE: isize = -1;
    pub const GENERIC_READ: u32 = 0x8000_0000;
    pub const FILE_SHARE_READ: u32 = 0x0000_0001;
    pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    pub const OPEN_EXISTING: u32 = 3;

    pub const ERROR_NOT_READY: u32 = 21;
    pub const ERROR_READ_FAULT: u32 = 30;
    pub const ERROR_NO_MEDIA_IN_DRIVE: u32 = 1112;

    pub const CDROM_TOC_SIZE: usize = 804;
    pub const CDROM_READ_TOC_EX_FORMAT_CDTEXT: u8 = 0x05;
    pub const MAX_CDDA_SECTORS_PER_BURST: u32 = 26;
    pub const CDROM_LOGICAL_BLOCK_BYTES: i64 = 2048;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetLogicalDrives() -> u32;
        pub fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
        pub fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: isize,
        ) -> isize;
        pub fn CloseHandle(h_object: isize) -> i32;
        pub fn DeviceIoControl(
            h_device: isize,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        pub fn GetLastError() -> u32;
    }

    pub struct HandleGuard(isize);

    impl HandleGuard {
        pub fn new(raw: isize) -> Option<Self> {
            if raw == 0 || raw == INVALID_HANDLE_VALUE {
                None
            } else {
                Some(Self(raw))
            }
        }

        pub fn raw(&self) -> isize {
            self.0
        }
    }

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an exclusively-owned valid Win32 HANDLE.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
                self.0 = INVALID_HANDLE_VALUE;
            }
        }
    }

    #[repr(C)]
    pub struct StoragePropertyQuery {
        pub property_id: u32,
        pub query_type: u32,
        pub additional_parameters: [u8; 4],
    }

    #[repr(C)]
    pub struct CdromReadTocEx {
        pub format_and_msf: u8,
        pub session_track: u8,
        pub reserved2: u8,
        pub reserved3: u8,
    }

    #[repr(C)]
    pub struct RawReadInfo {
        pub disk_offset: i64,
        pub sector_count: u32,
        pub track_mode: u32,
    }
}

/// Normalize drive representations (`"G"`, `"G:"`, `"g:\\"`, `"\\\\.\\G:"`) into an uppercase ASCII drive letter (`'G'`).
pub fn normalize_drive_letter(input: &str) -> AppResult<char> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("光驱盘符不能为空".to_string()));
    }

    let without_prefix = trimmed
        .strip_prefix(r"\\.\")
        .or_else(|| trimmed.strip_prefix(r"\\?\"))
        .or_else(|| trimmed.strip_prefix("//./"))
        .unwrap_or(trimmed);

    let without_slashes = without_prefix.trim_end_matches(['\\', '/']);
    let core = without_slashes.strip_suffix(':').unwrap_or(without_slashes);

    let mut chars = core.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if ch.is_ascii_alphabetic() => Ok(ch.to_ascii_uppercase()),
        _ => Err(AppError::InvalidInput(format!(
            "无效的光驱盘符格式: {input}"
        ))),
    }
}

/// Convert Red Book MSF (`min:sec:frame`, 75 frames/sec, 2-second / 150-frame pregap offset) to 0-based LBA.
pub fn msf_to_lba(min: u8, sec: u8, frame: u8) -> u32 {
    ((min as u32 * 60 + sec as u32) * CDDA_FRAMES_PER_SEC + frame as u32).saturating_sub(150)
}

#[cfg(windows)]
fn open_optical_device_read(letter: char) -> Result<win32::HandleGuard, u32> {
    use core::ffi::c_void;
    use std::ptr;

    // `\\.\X:\0` encoded as UTF-16LE
    let device_wide: [u16; 7] = [
        b'\\' as u16,
        b'\\' as u16,
        b'.' as u16,
        b'\\' as u16,
        letter as u16,
        b':' as u16,
        0,
    ];

    // SAFETY: `device_wide` is null-terminated UTF-16; non-admin `GENERIC_READ` only (never `GENERIC_WRITE`).
    let raw = unsafe {
        win32::CreateFileW(
            device_wide.as_ptr(),
            win32::GENERIC_READ,
            win32::FILE_SHARE_READ | win32::FILE_SHARE_WRITE,
            ptr::null::<c_void>(),
            win32::OPEN_EXISTING,
            0,
            0,
        )
    };

    win32::HandleGuard::new(raw).ok_or_else(|| unsafe { win32::GetLastError() })
}

#[cfg(windows)]
fn win32_io_error(context: &str, code: u32) -> AppError {
    let hint = match code {
        5 => "拒绝访问（请检查光驱是否被其他刻录或独占程序占用）",
        21 | 1112 => "光驱内未检测到就绪碟片",
        23 => "光盘扇区 CRC 数据校验错误（盘面可能存在划痕或污渍）",
        30 => "光盘扇区读取错误",
        31 => "外置光驱硬件通信异常",
        50 => "当前光驱固件不支持该指令",
        1117 => "外置光驱 I/O 设备请求失败（请检查 USB 供电或线材连接）",
        _ => "Win32 设备 I/O 调用失败",
    };
    AppError::Io(format!("{context} ({hint}, Win32 error {code})"))
}

#[cfg(any(windows, test))]
fn collapse_ascii_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_ascii_whitespace() {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if (' '..='~').contains(&ch) {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

#[cfg(any(windows, test))]
fn extract_descriptor_cstr(buf: &[u8], offset: usize) -> String {
    if offset < 24 || offset >= buf.len() {
        return String::new();
    }
    let slice = &buf[offset..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let raw = String::from_utf8_lossy(&slice[..end]);
    collapse_ascii_whitespace(&raw)
}

#[cfg(any(windows, test))]
fn parse_storage_device_descriptor(buf: &[u8]) -> (String, String, String) {
    if buf.len() < 24 {
        return (String::new(), String::new(), String::new());
    }
    let vendor_offset = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]) as usize;
    let product_offset = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]) as usize;
    let revision_offset = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]) as usize;

    let vendor = extract_descriptor_cstr(buf, vendor_offset);
    let product = extract_descriptor_cstr(buf, product_offset);
    let revision = extract_descriptor_cstr(buf, revision_offset);
    (vendor, product, revision)
}

#[cfg(any(windows, test))]
fn build_drive_friendly_name(drive_letter: &str, vendor: &str, product: &str) -> String {
    let v = vendor.trim();
    let p = product.trim();
    let model = match (!v.is_empty(), !p.is_empty()) {
        (true, true) => {
            if p.to_ascii_uppercase().starts_with(&v.to_ascii_uppercase()) {
                p.to_string()
            } else {
                format!("{v} {p}")
            }
        }
        (true, false) => v.to_string(),
        (false, true) => p.to_string(),
        (false, false) => String::new(),
    };

    if model.is_empty() {
        format!("外置光驱 ({drive_letter})")
    } else {
        format!("{model} ({drive_letter})")
    }
}

#[cfg(windows)]
fn query_optical_drive_descriptor(letter: char) -> (String, String, String) {
    use core::ffi::c_void;
    use std::{mem, ptr};

    let Ok(handle) = open_optical_device_read(letter) else {
        return (String::new(), String::new(), String::new());
    };

    let query = win32::StoragePropertyQuery {
        property_id: 0, // StorageDeviceProperty
        query_type: 0,  // PropertyStandardQuery
        additional_parameters: [0; 4],
    };
    let mut out_buf = [0u8; 1024];
    let mut bytes_returned: u32 = 0;

    // SAFETY: `query` and `out_buf` are stack-allocated with exact byte lengths passed to `DeviceIoControl`.
    let ok = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const win32::StoragePropertyQuery).cast::<c_void>(),
            mem::size_of::<win32::StoragePropertyQuery>() as u32,
            out_buf.as_mut_ptr().cast::<c_void>(),
            out_buf.len() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok == 0 || (bytes_returned as usize) < 24 {
        return (String::new(), String::new(), String::new());
    }

    let valid_len = (bytes_returned as usize).min(out_buf.len());
    parse_storage_device_descriptor(&out_buf[..valid_len])
}

#[cfg(windows)]
static DRIVE_DESCRIPTOR_CACHE: once_cell::sync::Lazy<
    std::sync::Mutex<HashMap<char, (String, String, String)>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(HashMap::new()));

#[cfg(windows)]
fn cached_optical_drive_descriptor(letter: char) -> (String, String, String) {
    if let Ok(cache) = DRIVE_DESCRIPTOR_CACHE.lock() {
        if let Some(found) = cache.get(&letter) {
            return found.clone();
        }
    }
    let queried = query_optical_drive_descriptor(letter);
    if !queried.0.is_empty() || !queried.1.is_empty() || !queried.2.is_empty() {
        if let Ok(mut cache) = DRIVE_DESCRIPTOR_CACHE.lock() {
            cache.insert(letter, queried.clone());
        }
    }
    queried
}

/// Enumerate all logical optical (`DRIVE_CDROM`) drives using pure Win32 `kernel32` FFI without WMI or subprocesses.
/// Caches hardware vendor/product descriptors per mounted drive letter so background hotplug polling
/// never opens `\\.\X:` or sends ATAPI `INQUIRY` commands during active CD-DA playback.
#[cfg(windows)]
pub fn enumerate_optical_drives() -> Vec<RawOpticalDrive> {
    // SAFETY: `GetLogicalDrives` takes no arguments and returns a bitmask of mounted logical drives.
    let mask = unsafe { win32::GetLogicalDrives() };
    if mask == 0 {
        if let Ok(mut cache) = DRIVE_DESCRIPTOR_CACHE.lock() {
            cache.clear();
        }
        return Vec::new();
    }

    let mut seen_letters = [false; 26];
    let mut drives = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_wide: [u16; 4] = [letter as u16, b':' as u16, b'\\' as u16, 0];

        // SAFETY: `root_wide` is a valid null-terminated UTF-16 root path (`X:\`).
        let drive_type = unsafe { win32::GetDriveTypeW(root_wide.as_ptr()) };
        if drive_type != DRIVE_CDROM {
            continue;
        }

        seen_letters[bit as usize] = true;
        let drive_letter = format!("{letter}:");
        let root_path = format!("{letter}:\\");
        let (vendor, product, revision) = cached_optical_drive_descriptor(letter);
        let friendly_name = build_drive_friendly_name(&drive_letter, &vendor, &product);

        drives.push(RawOpticalDrive {
            drive_letter,
            root_path,
            vendor,
            product,
            revision,
            friendly_name,
        });
    }

    if let Ok(mut cache) = DRIVE_DESCRIPTOR_CACHE.lock() {
        cache.retain(|&ch, _| {
            let idx = (ch.to_ascii_uppercase() as usize).wrapping_sub(b'A' as usize);
            idx < 26 && seen_letters[idx]
        });
    }

    drives
}

#[cfg(not(windows))]
pub fn enumerate_optical_drives() -> Vec<RawOpticalDrive> {
    Vec::new()
}

/// Non-blocking `< 0.5ms` media presence & change-counter check (`IOCTL_STORAGE_CHECK_VERIFY2` with fallback to `IOCTL_STORAGE_CHECK_VERIFY`).
#[cfg(windows)]
pub fn check_media_verify(drive_letter: &str) -> MediaVerifyStatus {
    use core::ffi::c_void;
    use std::{mem, ptr};

    let Ok(letter) = normalize_drive_letter(drive_letter) else {
        return MediaVerifyStatus {
            media_present: false,
            change_count: 0,
        };
    };

    let Ok(handle) = open_optical_device_read(letter) else {
        return MediaVerifyStatus {
            media_present: false,
            change_count: 0,
        };
    };

    let mut change_count: u32 = 0;
    let mut bytes_returned: u32 = 0;

    // SAFETY: `change_count` is a 4-byte `u32` output buffer for `IOCTL_STORAGE_CHECK_VERIFY2`.
    let ok2 = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_CHECK_VERIFY2,
            ptr::null(),
            0,
            (&mut change_count as *mut u32).cast::<c_void>(),
            mem::size_of::<u32>() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok2 != 0 {
        return MediaVerifyStatus {
            media_present: true,
            change_count: if bytes_returned >= 4 { change_count } else { 0 },
        };
    }

    // SAFETY: Read thread-local Win32 error code immediately after failed `DeviceIoControl`.
    let err = unsafe { win32::GetLastError() };
    if err == win32::ERROR_NOT_READY || err == win32::ERROR_NO_MEDIA_IN_DRIVE {
        return MediaVerifyStatus {
            media_present: false,
            change_count: 0,
        };
    }

    change_count = 0;
    bytes_returned = 0;
    // Fallback to `IOCTL_STORAGE_CHECK_VERIFY` for older filter or virtual optical drivers.
    let ok1 = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_CHECK_VERIFY,
            ptr::null(),
            0,
            (&mut change_count as *mut u32).cast::<c_void>(),
            mem::size_of::<u32>() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok1 != 0 {
        return MediaVerifyStatus {
            media_present: true,
            change_count: if bytes_returned >= 4 { change_count } else { 0 },
        };
    }

    // Some legacy drivers reject a 4-byte output buffer on `IOCTL_STORAGE_CHECK_VERIFY` and expect 0 bytes.
    let ok_zero = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_CHECK_VERIFY,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    MediaVerifyStatus {
        media_present: ok_zero != 0,
        change_count: 0,
    }
}

#[cfg(not(windows))]
pub fn check_media_verify(drive_letter: &str) -> MediaVerifyStatus {
    let _ = normalize_drive_letter(drive_letter);
    MediaVerifyStatus {
        media_present: false,
        change_count: 0,
    }
}

/// Parse raw `CDROM_TOC` bytes (up to 804 bytes) into `RawCdToc`, accurately handling Multisession / Enhanced CDs.
pub fn parse_raw_cdrom_toc_bytes(buf: &[u8]) -> AppResult<RawCdToc> {
    if buf.len() < 12 {
        return Err(AppError::Parse(format!(
            "CDROM_TOC 数据长度不足: {} 字节",
            buf.len()
        )));
    }

    let declared_len = u16::from_be_bytes([buf[0], buf[1]]) as usize;
    let first_track_hdr = buf[2];
    let last_track_hdr = buf[3];

    let effective_end = if declared_len >= 2 {
        (2 + declared_len).min(buf.len()).min(804)
    } else {
        buf.len().min(804)
    };

    if effective_end < 12 {
        return Err(AppError::Parse(
            "CDROM_TOC 声明的有效轨道描述符为空".to_string(),
        ));
    }

    #[derive(Clone, Copy)]
    struct RawDescriptor {
        track_no: u8,
        start_lba: u32,
        control: u8,
    }

    let mut descriptors: Vec<RawDescriptor> = Vec::new();
    let mut leadout_lba: Option<u32> = None;

    for entry in buf[4..effective_end].chunks_exact(8) {
        let control = entry[1] & 0x0F;
        let track_no = entry[2];
        if track_no == 0 {
            continue;
        }
        let lba = msf_to_lba(entry[5], entry[6], entry[7]);
        if track_no == 0xAA {
            leadout_lba = Some(lba);
        } else if (1..=99).contains(&track_no)
            && !descriptors.iter().any(|d| d.track_no == track_no)
        {
            descriptors.push(RawDescriptor {
                track_no,
                start_lba: lba,
                control,
            });
        }
    }

    if descriptors.is_empty() {
        return Err(AppError::Parse(
            "CDROM_TOC 未解析到任何有效音轨或数据轨".to_string(),
        ));
    }

    let leadout_lba = leadout_lba.ok_or_else(|| {
        AppError::Parse("CDROM_TOC 缺少 Lead-Out (0xAA) 结束地址描述符".to_string())
    })?;

    descriptors.sort_by_key(|d| d.track_no);

    let mut tracks = Vec::with_capacity(descriptors.len());
    let mut audio_leadout_lba = leadout_lba;
    let mut has_audio_tracks = false;
    let mut has_data_tracks = false;

    for (idx, cur) in descriptors.iter().enumerate() {
        let is_audio = (cur.control & 0x04) == 0;
        let has_preemphasis = (cur.control & 0x01) != 0;
        let channels: u16 = if (cur.control & 0x08) != 0 { 4 } else { 2 };

        if is_audio {
            has_audio_tracks = true;
        } else {
            has_data_tracks = true;
        }

        let sector_count = if let Some(next) = descriptors.get(idx + 1) {
            let next_is_audio = (next.control & 0x04) == 0;
            let raw_span = next.start_lba.saturating_sub(cur.start_lba);
            if is_audio && !next_is_audio {
                let audio_sectors = if next.start_lba > cur.start_lba.saturating_add(MULTISESSION_GAP_SECTORS) {
                    raw_span - MULTISESSION_GAP_SECTORS
                } else {
                    raw_span
                };
                audio_leadout_lba = cur.start_lba.saturating_add(audio_sectors);
                audio_sectors
            } else {
                raw_span
            }
        } else {
            leadout_lba.saturating_sub(cur.start_lba)
        };

        tracks.push(RawTocTrack {
            track_no: cur.track_no,
            start_lba: cur.start_lba,
            sector_count,
            is_audio,
            has_preemphasis,
            channels,
        });
    }

    let first_track = if (1..=99).contains(&first_track_hdr) {
        first_track_hdr
    } else {
        tracks.first().map(|t| t.track_no).unwrap_or(1)
    };
    let last_track = if (1..=99).contains(&last_track_hdr) && last_track_hdr >= first_track {
        last_track_hdr
    } else {
        tracks.last().map(|t| t.track_no).unwrap_or(first_track)
    };

    Ok(RawCdToc {
        first_track,
        last_track,
        leadout_lba,
        audio_leadout_lba,
        tracks,
        has_audio_tracks,
        has_data_tracks,
    })
}

/// Read physical disc TOC via `IOCTL_CDROM_READ_TOC`.
#[cfg(windows)]
pub fn read_cdrom_toc(drive_letter: &str) -> AppResult<RawCdToc> {
    use core::ffi::c_void;
    use std::ptr;

    let letter = normalize_drive_letter(drive_letter)?;
    let handle = open_optical_device_read(letter)
        .map_err(|code| win32_io_error(&format!("打开光驱 {letter}: 失败"), code))?;

    let mut toc_buf = [0u8; win32::CDROM_TOC_SIZE];
    let mut bytes_returned: u32 = 0;

    // SAFETY: `toc_buf` is an 804-byte `CDROM_TOC` output buffer.
    let ok = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_CDROM_READ_TOC,
            ptr::null(),
            0,
            toc_buf.as_mut_ptr().cast::<c_void>(),
            toc_buf.len() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok == 0 {
        let code = unsafe { win32::GetLastError() };
        return Err(win32_io_error(&format!("读取光驱 {letter}: TOC 失败"), code));
    }

    let valid_len = (bytes_returned as usize).min(toc_buf.len());
    parse_raw_cdrom_toc_bytes(&toc_buf[..valid_len])
}

#[cfg(not(windows))]
pub fn read_cdrom_toc(drive_letter: &str) -> AppResult<RawCdToc> {
    let _ = normalize_drive_letter(drive_letter)?;
    Err(AppError::Io(
        "当前操作系统不支持 Win32 IOCTL_CDROM_READ_TOC".to_string(),
    ))
}

fn is_tab_repeat_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(|&b| b == b'\t')
}

fn decode_cdtext_bytes(bytes: &[u8], is_dbcc: bool, char_code_hint: Option<u8>) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    if bytes.iter().all(|&b| b < 0x80) {
        return String::from_utf8_lossy(bytes).into_owned();
    }

    if is_dbcc {
        if char_code_hint == Some(0x82) {
            let (cow, had_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
            if !had_errors {
                return cow.into_owned();
            }
        }
        let (cow, had_errors) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(bytes);
        if !had_errors {
            return cow.into_owned();
        }
        if let Ok(utf8) = std::str::from_utf8(bytes) {
            return utf8.to_string();
        }
        let (gb_cow, gb_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
        if !gb_errors {
            return gb_cow.into_owned();
        }
        let (win_cow, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
        return win_cow.into_owned();
    }

    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    match char_code_hint {
        Some(0x80) => {
            let (cow, had_errors) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(bytes);
            if !had_errors {
                return cow.into_owned();
            }
        }
        Some(0x82) => {
            let (cow, had_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
            if !had_errors {
                return cow.into_owned();
            }
        }
        Some(0x00) | Some(0x01) => {
            let (cow, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
            return cow.into_owned();
        }
        _ => {}
    }

    let has_sjis_low_lead = bytes.iter().any(|&b| (0x81..=0x9F).contains(&b));
    let has_adjacent_high_pair = bytes.windows(2).any(|w| w[0] >= 0x80 && w[1] >= 0x80);

    if has_sjis_low_lead {
        let (cow, had_errors) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(bytes);
        if !had_errors {
            return cow.into_owned();
        }
        let (gb_cow, gb_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
        if !gb_errors {
            return gb_cow.into_owned();
        }
    } else if has_adjacent_high_pair {
        let all_gb_range = bytes
            .iter()
            .filter(|&&b| b >= 0x80)
            .all(|&b| (0xA1..=0xFE).contains(&b));
        if all_gb_range {
            let (gb_cow, gb_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
            if !gb_errors {
                return gb_cow.into_owned();
            }
        }
        let (sjis_cow, sjis_errors) = encoding_rs::SHIFT_JIS.decode_without_bom_handling(bytes);
        if !sjis_errors {
            return sjis_cow.into_owned();
        }
        let (gb_cow, gb_errors) = encoding_rs::GB18030.decode_without_bom_handling(bytes);
        if !gb_errors {
            return gb_cow.into_owned();
        }
    }

    let (cow, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
    cow.into_owned()
}

fn sanitize_cdtext_string(raw: &str) -> String {
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    cleaned.trim().to_string()
}

fn store_cdtext_field(
    meta: &mut CdTextMetadata,
    pack_type: u8,
    track_no: u8,
    value: String,
) {
    if value.is_empty() {
        return;
    }
    match pack_type {
        CDTEXT_PACK_TITLE => {
            if track_no == 0 {
                if meta.album_title.is_none() {
                    meta.album_title = Some(value);
                }
            } else if (1..=99).contains(&track_no) {
                meta.track_titles.entry(track_no).or_insert(value);
            }
        }
        CDTEXT_PACK_PERFORMER => {
            if track_no == 0 {
                if meta.album_artist.is_none() {
                    meta.album_artist = Some(value);
                }
            } else if (1..=99).contains(&track_no) {
                meta.track_artists.entry(track_no).or_insert(value);
            }
        }
        CDTEXT_PACK_UPC_ISRC => {
            if track_no == 0 {
                if meta.upc_ean.is_none() {
                    meta.upc_ean = Some(value);
                }
            } else if (1..=99).contains(&track_no) {
                meta.track_isrcs.entry(track_no).or_insert(value);
            }
        }
        _ => {}
    }
}

fn flush_cdtext_entry(
    meta: &mut CdTextMetadata,
    pack_type: u8,
    track_no: u8,
    raw_field: &[u8],
    is_dbcc: bool,
    char_code_hint: Option<u8>,
    last_value: &mut Option<String>,
) {
    if raw_field.is_empty() {
        return;
    }

    let resolved = if is_tab_repeat_bytes(raw_field) {
        last_value.clone().unwrap_or_default()
    } else {
        let decoded = decode_cdtext_bytes(raw_field, is_dbcc, char_code_hint);
        if !decoded.is_empty() && decoded.chars().all(|c| c == '\t') {
            last_value.clone().unwrap_or_default()
        } else {
            sanitize_cdtext_string(&decoded)
        }
    };

    if !resolved.is_empty() {
        *last_value = Some(resolved.clone());
        store_cdtext_field(meta, pack_type, track_no, resolved);
    }
}

/// Decode Red Book 18-byte CD-TEXT packs (`0x80` Title, `0x81` Performer, `0x8E` UPC/ISRC) with Tab repeat & Shift-JIS/UTF-8/GB18030/Windows-1252 support.
pub fn decode_cdtext_packs(raw_bytes: &[u8]) -> CdTextMetadata {
    let payload = if raw_bytes.len() >= 22
        && raw_bytes.len() % 18 == 4
        && raw_bytes[0] < 0x80
        && 2 + (u16::from_be_bytes([raw_bytes[0], raw_bytes[1]]) as usize) == raw_bytes.len()
    {
        &raw_bytes[4..]
    } else {
        raw_bytes
    };

    #[derive(Clone, Copy)]
    struct RawPack {
        pack_type: u8,
        track_no: u8,
        seq_no: u8,
        is_dbcc: bool,
        data: [u8; 12],
    }

    let mut blocks: [Vec<RawPack>; 8] = Default::default();
    let mut block_char_codes: [Option<u8>; 8] = [None; 8];

    for chunk in payload.chunks_exact(18) {
        let pack_type = chunk[0];
        let track_info = chunk[1];
        // Bit 7 of `track_no_or_info` is Extension Flag (`EF`); skip extension packs.
        if (track_info & 0x80) != 0 {
            continue;
        }
        let seq_no = chunk[2];
        let block_char_pos = chunk[3];
        let block_idx = ((block_char_pos >> 4) & 0x07) as usize;
        let is_dbcc = (block_char_pos & 0x80) != 0;

        let mut data = [0u8; 12];
        data.copy_from_slice(&chunk[4..16]);

        if pack_type == CDTEXT_PACK_SIZE_INFO && (track_info & 0x7F) == 0 {
            block_char_codes[block_idx] = Some(data[0]);
            continue;
        }

        if matches!(
            pack_type,
            CDTEXT_PACK_TITLE | CDTEXT_PACK_PERFORMER | CDTEXT_PACK_UPC_ISRC
        ) {
            blocks[block_idx].push(RawPack {
                pack_type,
                track_no: track_info & 0x7F,
                seq_no,
                is_dbcc,
                data,
            });
        }
    }

    let mut meta = CdTextMetadata::default();

    for (block_idx, block_packs) in blocks.iter_mut().enumerate() {
        if block_packs.is_empty() {
            continue;
        }
        block_packs.sort_by_key(|p| p.seq_no);
        let char_code_hint = block_char_codes[block_idx];

        for target_type in [
            CDTEXT_PACK_TITLE,
            CDTEXT_PACK_PERFORMER,
            CDTEXT_PACK_UPC_ISRC,
        ] {
            let mut cur_bytes: Vec<u8> = Vec::new();
            let mut current_track: u8 = 0;
            let mut cur_is_dbcc = false;
            let mut awaiting_dbcc_second_nul = false;
            let mut last_value: Option<String> = None;

            for pack in block_packs.iter().filter(|p| p.pack_type == target_type) {
                let pack_dbcc = pack.is_dbcc && target_type != CDTEXT_PACK_UPC_ISRC;

                if cur_bytes.is_empty() && !awaiting_dbcc_second_nul {
                    current_track = pack.track_no;
                    cur_is_dbcc = pack_dbcc;
                }

                let mut last_nul_had_content = false;
                for &byte in &pack.data {
                    if awaiting_dbcc_second_nul {
                        awaiting_dbcc_second_nul = false;
                        last_nul_had_content = false;
                        if byte == 0 {
                            continue;
                        }
                    }

                    if byte == 0 {
                        let had_content = !cur_bytes.is_empty();
                        flush_cdtext_entry(
                            &mut meta,
                            target_type,
                            current_track,
                            &cur_bytes,
                            cur_is_dbcc,
                            char_code_hint,
                            &mut last_value,
                        );
                        cur_bytes.clear();
                        current_track = current_track.saturating_add(1);
                        if cur_is_dbcc {
                            awaiting_dbcc_second_nul = true;
                            last_nul_had_content = had_content;
                        }
                    } else {
                        if cur_bytes.is_empty() {
                            cur_is_dbcc = pack_dbcc;
                        }
                        cur_bytes.push(byte);
                        last_nul_had_content = false;
                    }
                }

                // Only carry `awaiting_dbcc_second_nul` across a 12-byte pack boundary if a non-empty DBCC string ended at byte 11.
                if awaiting_dbcc_second_nul && !last_nul_had_content {
                    awaiting_dbcc_second_nul = false;
                }
            }

            if !cur_bytes.is_empty() {
                flush_cdtext_entry(
                    &mut meta,
                    target_type,
                    current_track,
                    &cur_bytes,
                    cur_is_dbcc,
                    char_code_hint,
                    &mut last_value,
                );
            }
        }
    }

    meta
}

fn cdtext_has_any_data(meta: &CdTextMetadata) -> bool {
    meta.album_title.is_some()
        || meta.album_artist.is_some()
        || meta.upc_ean.is_some()
        || !meta.track_titles.is_empty()
        || !meta.track_artists.is_empty()
        || !meta.track_isrcs.is_empty()
}

/// Read Red Book CD-TEXT metadata via `IOCTL_CDROM_READ_TOC_EX` (`Format = 0x05`). Returns `None` if disc or drive lacks CD-TEXT.
#[cfg(windows)]
pub fn read_cd_text(drive_letter: &str) -> Option<CdTextMetadata> {
    use core::ffi::c_void;
    use std::{mem, ptr};

    let letter = normalize_drive_letter(drive_letter).ok()?;
    let handle = open_optical_device_read(letter).ok()?;

    let req = win32::CdromReadTocEx {
        format_and_msf: win32::CDROM_READ_TOC_EX_FORMAT_CDTEXT,
        session_track: 0,
        reserved2: 0,
        reserved3: 0,
    };

    let mut header = [0u8; 4];
    let mut bytes_returned: u32 = 0;

    // SAFETY: First 4-byte probe reads the 2-byte big-endian CD-TEXT length header.
    let ok_hdr = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_CDROM_READ_TOC_EX,
            (&req as *const win32::CdromReadTocEx).cast::<c_void>(),
            mem::size_of::<win32::CdromReadTocEx>() as u32,
            header.as_mut_ptr().cast::<c_void>(),
            header.len() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok_hdr == 0 || bytes_returned < 2 {
        return None;
    }

    let data_len = u16::from_be_bytes([header[0], header[1]]) as usize;
    if data_len < 2 + 18 {
        return None;
    }

    let total_len = 2 + data_len;
    let mut full_buf = vec![0u8; total_len];
    bytes_returned = 0;

    // SAFETY: `full_buf` is sized to `2 + data_len` (`4 + N * 18` bytes) reported by the drive.
    let ok_full = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_CDROM_READ_TOC_EX,
            (&req as *const win32::CdromReadTocEx).cast::<c_void>(),
            mem::size_of::<win32::CdromReadTocEx>() as u32,
            full_buf.as_mut_ptr().cast::<c_void>(),
            full_buf.len() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok_full == 0 || (bytes_returned as usize) < 4 + 18 {
        return None;
    }

    let valid_end = (bytes_returned as usize).min(full_buf.len());
    let decoded = decode_cdtext_packs(&full_buf[4..valid_end]);
    if cdtext_has_any_data(&decoded) {
        Some(decoded)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn read_cd_text(drive_letter: &str) -> Option<CdTextMetadata> {
    let _ = normalize_drive_letter(drive_letter);
    let _ = cdtext_has_any_data(&CdTextMetadata::default());
    None
}

#[cfg(windows)]
fn ioctl_raw_read_exact(
    raw_handle: isize,
    lba: u32,
    sectors: u32,
    dst: &mut [u8],
) -> Result<(), u32> {
    use core::ffi::c_void;
    use std::{mem, ptr};

    debug_assert_eq!(dst.len(), (sectors as usize) * CDDA_SECTOR_BYTES);

    // CRITICAL `cdrom.sys` contract: `DiskOffset` MUST be `lba * 2048`, while output receives `sectors * 2352` bytes!
    let info = win32::RawReadInfo {
        disk_offset: (lba as i64) * win32::CDROM_LOGICAL_BLOCK_BYTES,
        sector_count: sectors,
        track_mode: TRACK_MODE_CDDA,
    };

    let mut bytes_returned: u32 = 0;

    // SAFETY: `info` is 16-byte `RAW_READ_INFO`; `dst` has exact capacity `sectors * 2352`.
    let ok = unsafe {
        win32::DeviceIoControl(
            raw_handle,
            IOCTL_CDROM_RAW_READ,
            (&info as *const win32::RawReadInfo).cast::<c_void>(),
            mem::size_of::<win32::RawReadInfo>() as u32,
            dst.as_mut_ptr().cast::<c_void>(),
            dst.len() as u32,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok == 0 {
        return Err(unsafe { win32::GetLastError() });
    }
    if (bytes_returned as usize) != dst.len() {
        return Err(win32::ERROR_READ_FAULT);
    }
    Ok(())
}

/// Persistent RAII read handle for `\\.\X:` so an entire sequential CD-DA track sweep reuses a single
/// Win32 `HANDLE` instead of triggering `CreateFileW` + `CloseHandle` (`IRP_MJ_CLEANUP`) on every 26-sector burst.
pub struct OpticalDriveReadSession {
    letter: char,
    #[cfg(windows)]
    handle: win32::HandleGuard,
}

// SAFETY: Win32 synchronous file/device handles opened without `FILE_FLAG_OVERLAPPED` are safe to move across threads.
unsafe impl Send for OpticalDriveReadSession {}

impl OpticalDriveReadSession {
    #[cfg(windows)]
    pub fn open(drive_letter: &str) -> AppResult<Self> {
        let letter = normalize_drive_letter(drive_letter)?;
        let handle = open_optical_device_read(letter)
            .map_err(|code| win32_io_error(&format!("打开光驱 {letter}: 失败"), code))?;
        Ok(Self { letter, handle })
    }

    #[cfg(not(windows))]
    pub fn open(drive_letter: &str) -> AppResult<Self> {
        let letter = normalize_drive_letter(drive_letter)?;
        let _ = letter;
        Err(AppError::Io(
            "当前操作系统不支持 Win32 IOCTL_CDROM_RAW_READ".to_string(),
        ))
    }

    pub fn drive_letter_char(&self) -> char {
        self.letter
    }

    #[cfg(windows)]
    pub fn read_sectors_into(
        &self,
        start_lba: u32,
        sector_count: u32,
        out: &mut [u8],
    ) -> AppResult<()> {
        use std::thread;
        use std::time::Duration;

        if sector_count == 0 {
            return Ok(());
        }
        let expected_bytes = (sector_count as usize)
            .checked_mul(CDDA_SECTOR_BYTES)
            .ok_or_else(|| AppError::InvalidInput("请求的 CD-DA 扇区总字节数溢出".to_string()))?;
        if out.len() < expected_bytes {
            return Err(AppError::InvalidInput(
                "CD-DA 输出缓冲区容量小于请求扇区数".to_string(),
            ));
        }
        let _end_lba = start_lba
            .checked_add(sector_count)
            .ok_or_else(|| AppError::InvalidInput("请求的 CD-DA 结束 LBA 溢出".to_string()))?;

        let letter = self.letter;
        let mut read_sectors: u32 = 0;

        while read_sectors < sector_count {
            let burst_sectors =
                (sector_count - read_sectors).min(win32::MAX_CDDA_SECTORS_PER_BURST);
            let burst_lba = start_lba + read_sectors;
            let byte_start = (read_sectors as usize) * CDDA_SECTOR_BYTES;
            let byte_end = byte_start + (burst_sectors as usize) * CDDA_SECTOR_BYTES;

            if ioctl_raw_read_exact(
                self.handle.raw(),
                burst_lba,
                burst_sectors,
                &mut out[byte_start..byte_end],
            )
            .is_ok()
            {
                read_sectors += burst_sectors;
                continue;
            }

            // Transient USB optical jitter / spin-up error: fall back to single-sector reads with up to 3 retries.
            for offset in 0..burst_sectors {
                let single_lba = burst_lba + offset;
                let s_start = byte_start + (offset as usize) * CDDA_SECTOR_BYTES;
                let s_end = s_start + CDDA_SECTOR_BYTES;

                let mut last_err: u32;
                if burst_sectors > 1 {
                    match ioctl_raw_read_exact(
                        self.handle.raw(),
                        single_lba,
                        1,
                        &mut out[s_start..s_end],
                    ) {
                        Ok(()) => continue,
                        Err(code) => last_err = code,
                    }
                } else {
                    last_err = win32::ERROR_READ_FAULT;
                }

                let mut recovered = false;
                for retry in 1..=3u64 {
                    thread::sleep(Duration::from_millis(12 * retry));
                    match ioctl_raw_read_exact(
                        self.handle.raw(),
                        single_lba,
                        1,
                        &mut out[s_start..s_end],
                    ) {
                        Ok(()) => {
                            recovered = true;
                            break;
                        }
                        Err(code) => {
                            last_err = code;
                        }
                    }
                }

                if !recovered {
                    return Err(win32_io_error(
                        &format!("读取光驱 {letter}: CD-DA 扇区 LBA {single_lba} 失败"),
                        last_err,
                    ));
                }
            }

            read_sectors += burst_sectors;
        }

        Ok(())
    }

    #[cfg(not(windows))]
    pub fn read_sectors_into(
        &self,
        _start_lba: u32,
        sector_count: u32,
        _out: &mut [u8],
    ) -> AppResult<()> {
        if sector_count == 0 {
            return Ok(());
        }
        Err(AppError::Io(
            "当前操作系统不支持 Win32 IOCTL_CDROM_RAW_READ".to_string(),
        ))
    }

    pub fn read_sectors(&self, start_lba: u32, sector_count: u32) -> AppResult<Vec<u8>> {
        if sector_count == 0 {
            return Ok(Vec::new());
        }
        let total_bytes = (sector_count as usize)
            .checked_mul(CDDA_SECTOR_BYTES)
            .ok_or_else(|| AppError::InvalidInput("请求的 CD-DA 扇区总字节数溢出".to_string()))?;
        let mut out = vec![0u8; total_bytes];
        self.read_sectors_into(start_lba, sector_count, &mut out)?;
        Ok(out)
    }
}

/// Read raw 2352-byte Red Book CD-DA PCM sectors in bursts of up to 26 sectors (`61,152` bytes), with up to 3 single-sector retries on USB jitter.
#[cfg(windows)]
pub fn read_cdda_sectors_raw(
    drive_letter: &str,
    start_lba: u32,
    sector_count: u32,
) -> AppResult<Vec<u8>> {
    if sector_count == 0 {
        let _ = normalize_drive_letter(drive_letter)?;
        return Ok(Vec::new());
    }
    let session = OpticalDriveReadSession::open(drive_letter)?;
    session.read_sectors(start_lba, sector_count)
}

#[cfg(not(windows))]
pub fn read_cdda_sectors_raw(
    drive_letter: &str,
    start_lba: u32,
    sector_count: u32,
) -> AppResult<Vec<u8>> {
    let _ = normalize_drive_letter(drive_letter)?;
    let _ = start_lba;
    if sector_count == 0 {
        return Ok(Vec::new());
    }
    Err(AppError::Io(
        "当前操作系统不支持 Win32 IOCTL_CDROM_RAW_READ".to_string(),
    ))
}

/// Eject physical optical drive tray (`IOCTL_STORAGE_EJECT_MEDIA`) using non-admin `GENERIC_READ` handle.
#[cfg(windows)]
pub fn eject_media(drive_letter: &str) -> AppResult<()> {
    use std::ptr;

    let letter = normalize_drive_letter(drive_letter)?;
    let handle = open_optical_device_read(letter)
        .map_err(|code| win32_io_error(&format!("打开光驱 {letter}: 失败"), code))?;

    let mut bytes_returned: u32 = 0;
    // SAFETY: `IOCTL_STORAGE_EJECT_MEDIA` takes no input or output buffer.
    let ok = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_EJECT_MEDIA,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok == 0 {
        let code = unsafe { win32::GetLastError() };
        return Err(win32_io_error(&format!("弹出光驱 {letter}: 碟片失败"), code));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn eject_media(drive_letter: &str) -> AppResult<()> {
    let _ = normalize_drive_letter(drive_letter)?;
    Err(AppError::Io(
        "当前操作系统不支持 Win32 IOCTL_STORAGE_EJECT_MEDIA".to_string(),
    ))
}

/// Close/load physical motorized optical drive tray (`IOCTL_STORAGE_LOAD_MEDIA`) using non-admin `GENERIC_READ` handle.
#[cfg(windows)]
pub fn load_media(drive_letter: &str) -> AppResult<()> {
    use std::ptr;

    let letter = normalize_drive_letter(drive_letter)?;
    let handle = open_optical_device_read(letter)
        .map_err(|code| win32_io_error(&format!("打开光驱 {letter}: 失败"), code))?;

    let mut bytes_returned: u32 = 0;
    // SAFETY: `IOCTL_STORAGE_LOAD_MEDIA` takes no input or output buffer.
    let ok = unsafe {
        win32::DeviceIoControl(
            handle.raw(),
            IOCTL_STORAGE_LOAD_MEDIA,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut bytes_returned,
            ptr::null_mut(),
        )
    };

    if ok == 0 {
        let code = unsafe { win32::GetLastError() };
        return Err(win32_io_error(&format!("收回光驱 {letter}: 托盘失败"), code));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn load_media(drive_letter: &str) -> AppResult<()> {
    let _ = normalize_drive_letter(drive_letter)?;
    Err(AppError::Io(
        "当前操作系统不支持 Win32 IOCTL_STORAGE_LOAD_MEDIA".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lba_to_msf(lba: u32) -> (u8, u8, u8) {
        let total_frames = lba + 150;
        let min = (total_frames / (60 * 75)) as u8;
        let rem = total_frames % (60 * 75);
        let sec = (rem / 75) as u8;
        let frame = (rem % 75) as u8;
        (min, sec, frame)
    }

    fn build_toc_bytes(first: u8, last: u8, entries: &[(u8, u8, u32)]) -> Vec<u8> {
        let data_len = (2 + entries.len() * 8) as u16;
        let mut buf = Vec::with_capacity(4 + entries.len() * 8);
        buf.extend_from_slice(&data_len.to_be_bytes());
        buf.push(first);
        buf.push(last);
        for &(track_no, control, lba) in entries {
            let (m, s, f) = lba_to_msf(lba);
            buf.extend_from_slice(&[0, 0x10 | (control & 0x0F), track_no, 0, 0, m, s, f]);
        }
        buf
    }

    fn make_cdtext_pack(
        pack_type: u8,
        track_no: u8,
        seq_no: u8,
        block_char_pos: u8,
        payload: &[u8; 12],
    ) -> [u8; 18] {
        let mut pack = [0u8; 18];
        pack[0] = pack_type;
        pack[1] = track_no;
        pack[2] = seq_no;
        pack[3] = block_char_pos;
        pack[4..16].copy_from_slice(payload);
        pack
    }

    #[test]
    fn normalize_drive_letter_accepts_all_standard_forms() {
        assert_eq!(normalize_drive_letter("G").unwrap(), 'G');
        assert_eq!(normalize_drive_letter("g:").unwrap(), 'G');
        assert_eq!(normalize_drive_letter("g:\\").unwrap(), 'G');
        assert_eq!(normalize_drive_letter(r"\\.\G:").unwrap(), 'G');
        assert_eq!(normalize_drive_letter(r"\\?\d:\").unwrap(), 'D');

        assert!(normalize_drive_letter("").is_err());
        assert!(normalize_drive_letter("1:").is_err());
        assert!(normalize_drive_letter("GG:").is_err());
        assert!(normalize_drive_letter(r"G:\Music").is_err());
    }

    #[test]
    fn msf_to_lba_converts_red_book_addresses_accurately() {
        assert_eq!(msf_to_lba(0, 0, 0), 0);
        assert_eq!(msf_to_lba(0, 2, 0), 0);
        assert_eq!(msf_to_lba(0, 2, 33), 33);
        assert_eq!(msf_to_lba(4, 12, 10), (4 * 60 + 12) * 75 + 10 - 150);
    }

    #[test]
    fn parse_toc_handles_pure_audio_and_enhanced_multisession_cd() {
        // Pure 2-track Audio CD (Track 2 has pre-emphasis + 4ch flags)
        let pure_buf = build_toc_bytes(
            1,
            2,
            &[
                (1, 0x00, 0),
                (2, 0x09, 15_000),
                (0xAA, 0x00, 32_000),
            ],
        );
        let pure_toc = parse_raw_cdrom_toc_bytes(&pure_buf).unwrap();
        assert_eq!(pure_toc.first_track, 1);
        assert_eq!(pure_toc.last_track, 2);
        assert_eq!(pure_toc.leadout_lba, 32_000);
        assert_eq!(pure_toc.audio_leadout_lba, 32_000);
        assert!(pure_toc.has_audio_tracks);
        assert!(!pure_toc.has_data_tracks);
        assert_eq!(pure_toc.tracks[0].sector_count, 15_000);
        assert_eq!(pure_toc.tracks[0].channels, 2);
        assert!(!pure_toc.tracks[0].has_preemphasis);
        assert_eq!(pure_toc.tracks[1].sector_count, 17_000);
        assert_eq!(pure_toc.tracks[1].channels, 4);
        assert!(pure_toc.tracks[1].has_preemphasis);

        // Enhanced / Multisession CD: Audio tracks 1..2 + Data track 3 after 11,400-sector multisession gap
        let enhanced_buf = build_toc_bytes(
            1,
            3,
            &[
                (1, 0x00, 0),
                (2, 0x00, 12_000),
                (3, 0x04, 12_000 + 15_000 + 11_400),
                (0xAA, 0x04, 90_000),
            ],
        );
        let enhanced_toc = parse_raw_cdrom_toc_bytes(&enhanced_buf).unwrap();
        assert!(enhanced_toc.has_audio_tracks);
        assert!(enhanced_toc.has_data_tracks);
        assert_eq!(enhanced_toc.tracks[1].sector_count, 15_000);
        assert_eq!(enhanced_toc.audio_leadout_lba, 27_000);
        assert_eq!(enhanced_toc.leadout_lba, 90_000);
        assert!(!enhanced_toc.tracks[2].is_audio);
    }

    #[test]
    fn decode_cdtext_handles_multipack_tab_repeat_and_shift_jis() {
        let mut raw = Vec::new();
        // Titles (0x80): Album = "Kind of Blue", Track 1 = "So What", Track 2 = "Freddie Freeloader"
        raw.extend_from_slice(&make_cdtext_pack(0x80, 0, 0, 0x00, b"Kind of Blue"));
        raw.extend_from_slice(&make_cdtext_pack(0x80, 0, 1, 0x0C, b"\0So What\0Fre"));
        raw.extend_from_slice(&make_cdtext_pack(0x80, 2, 2, 0x03, b"ddie Freeloa"));
        raw.extend_from_slice(&make_cdtext_pack(0x80, 2, 3, 0x0F, b"der\0\0\0\0\0\0\0\0\0"));

        // Performers (0x81) with Red Book `\t` repeat shorthand on tracks 1 & 2
        raw.extend_from_slice(&make_cdtext_pack(0x81, 0, 4, 0x00, b"Miles Davis\0"));
        raw.extend_from_slice(&make_cdtext_pack(0x81, 1, 5, 0x00, b"\t\0\t\0\0\0\0\0\0\0\0\0"));

        // UPC + ISRC (0x8E)
        raw.extend_from_slice(&make_cdtext_pack(0x8E, 0, 6, 0x00, b"074646493526"));
        raw.extend_from_slice(&make_cdtext_pack(0x8E, 0, 7, 0x0C, b"\0USSM1590011"));
        raw.extend_from_slice(&make_cdtext_pack(0x8E, 1, 8, 0x0B, b"3\0USSM159001"));
        raw.extend_from_slice(&make_cdtext_pack(0x8E, 2, 9, 0x0A, b"14\0\0\0\0\0\0\0\0\0\0"));

        let meta = decode_cdtext_packs(&raw);
        assert_eq!(meta.album_title.as_deref(), Some("Kind of Blue"));
        assert_eq!(meta.track_titles.get(&1).map(String::as_str), Some("So What"));
        assert_eq!(
            meta.track_titles.get(&2).map(String::as_str),
            Some("Freddie Freeloader")
        );
        assert_eq!(meta.album_artist.as_deref(), Some("Miles Davis"));
        assert_eq!(
            meta.track_artists.get(&1).map(String::as_str),
            Some("Miles Davis")
        );
        assert_eq!(
            meta.track_artists.get(&2).map(String::as_str),
            Some("Miles Davis")
        );
        assert_eq!(meta.upc_ean.as_deref(), Some("074646493526"));
        assert_eq!(
            meta.track_isrcs.get(&1).map(String::as_str),
            Some("USSM15900113")
        );
        assert_eq!(
            meta.track_isrcs.get(&2).map(String::as_str),
            Some("USSM15900114")
        );

        // Double-byte Shift-JIS (`block_char_pos & 0x80 != 0`) with 2-byte `0x00, 0x00` terminators
        let (sjis_album, _, _) = encoding_rs::SHIFT_JIS.encode("初音ミク");
        let (sjis_track1, _, _) = encoding_rs::SHIFT_JIS.encode("メルト");
        let mut sjis_stream = Vec::new();
        sjis_stream.extend_from_slice(&sjis_album);
        sjis_stream.extend_from_slice(&[0x00, 0x00]);
        sjis_stream.extend_from_slice(&sjis_track1);
        sjis_stream.extend_from_slice(&[0x00, 0x00]);
        while sjis_stream.len() % 12 != 0 {
            sjis_stream.push(0);
        }

        let mut sjis_packs = Vec::new();
        let mut seq = 0u8;
        let mut trk = 0u8;
        for chunk12 in sjis_stream.chunks_exact(12) {
            let mut arr = [0u8; 12];
            arr.copy_from_slice(chunk12);
            sjis_packs.extend_from_slice(&make_cdtext_pack(0x80, trk, seq, 0x80, &arr));
            seq += 1;
            trk = 1;
        }
        let sjis_meta = decode_cdtext_packs(&sjis_packs);
        assert_eq!(sjis_meta.album_title.as_deref(), Some("初音ミク"));
        assert_eq!(
            sjis_meta.track_titles.get(&1).map(String::as_str),
            Some("メルト")
        );
    }

    #[test]
    fn storage_descriptor_and_friendly_name_format_cleanly() {
        let mut desc = vec![0u8; 128];
        desc[12..16].copy_from_slice(&40u32.to_le_bytes());
        desc[16..20].copy_from_slice(&56u32.to_le_bytes());
        desc[20..24].copy_from_slice(&80u32.to_le_bytes());
        desc[40..50].copy_from_slice(b"MATSHITA \0");
        desc[56..72].copy_from_slice(b"DVD-RAM   UJ8E1\0");
        desc[80..85].copy_from_slice(b"1.00\0");

        let (v, p, r) = parse_storage_device_descriptor(&desc);
        assert_eq!(v, "MATSHITA");
        assert_eq!(p, "DVD-RAM UJ8E1");
        assert_eq!(r, "1.00");
        assert_eq!(
            build_drive_friendly_name("G:", &v, &p),
            "MATSHITA DVD-RAM UJ8E1 (G:)"
        );
        assert_eq!(build_drive_friendly_name("G:", "", ""), "外置光驱 (G:)");
    }
}
