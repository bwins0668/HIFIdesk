use crate::models::{DapDeviceInfo, DapTransport, DapUsbDiagnostic};

/// Pure classifier over currently present Windows `USB\*` PnP device IDs.
pub fn classify_present_usb_ids(
    usb_ids: &[String],
    auto_healed_spacedesk: bool,
) -> Option<DapUsbDiagnostic> {
    let has_aoa_hijack = usb_ids.iter().any(|id| {
        let lower = id.to_ascii_lowercase();
        lower.contains("vid_18d1&pid_2d00") || lower.contains("vid_18d1&pid_2d01")
    });
    if has_aoa_hijack {
        return Some(DapUsbDiagnostic {
            kind: "spacedeskHijacked".to_string(),
            title: "检测到飞傲 M21 被 spacedesk 抢占为投屏配件模式".to_string(),
            detail: "已为您自动关闭 spacedesk 的安卓 USB 抢占开关！请将飞傲 M21 的 USB 数据线拔下并重新插一次（或在 M21 下拉菜单重新切换一次「文件传输」），即可立即恢复正常识别。".to_string(),
            auto_healed_spacedesk,
        });
    }

    let has_fiio_usb_dac = usb_ids.iter().any(|id| {
        let lower = id.to_ascii_lowercase();
        lower.contains("vid_2972&pid_0045")
    });
    if has_fiio_usb_dac {
        return Some(DapUsbDiagnostic {
            kind: "usbDacMode".to_string(),
            title: "检测到飞傲 M21 当前处于 USB DAC 解码声卡模式".to_string(),
            detail: "USB DAC 模式下播放器仅作为外置声卡工作，不开放机身与 TF 卡存储；请在 M21 下拉快捷菜单切换回「USB 存储 / 安卓模式」即可自动读取曲库。".to_string(),
            auto_healed_spacedesk: false,
        });
    }

    None
}

/// Inspect active DAP state and currently present Windows USB PnP devices to surface actionable
/// diagnostics (MTP screen-locked/charging-only, spacedesk AOA hijack, or FiiO USB DAC mode).
pub fn detect_usb_diagnostic(active_device: Option<&DapDeviceInfo>) -> Option<DapUsbDiagnostic> {
    if let Some(dev) = active_device {
        if dev.transport == DapTransport::WpdMtp && dev.storages.is_empty() {
            return Some(DapUsbDiagnostic {
                kind: "mtpLockedOrCharging".to_string(),
                title: "已识别到飞傲 M21，等待开启「文件传输」".to_string(),
                detail: "请解锁飞傲 M21 屏幕，从顶部下拉通知栏点击 USB 连接提示，选择「文件传输 (MTP)」，曲库将自动加载。".to_string(),
                auto_healed_spacedesk: false,
            });
        }
        return None;
    }

    let usb_ids = list_present_usb_ids();
    let has_aoa = usb_ids.iter().any(|id| {
        let lower = id.to_ascii_lowercase();
        lower.contains("vid_18d1&pid_2d00") || lower.contains("vid_18d1&pid_2d01")
    });
    let auto_healed = if has_aoa {
        ensure_spacedesk_android_usb_disabled()
    } else {
        false
    };
    classify_present_usb_ids(&usb_ids, auto_healed)
}

#[cfg(windows)]
pub fn list_present_usb_ids() -> Vec<String> {
    use windows::core::w;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW, CM_GETIDLIST_FILTER_ENUMERATOR,
        CM_GETIDLIST_FILTER_PRESENT, CR_SUCCESS,
    };

    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let mut len: u32 = 0;
    let cr = unsafe { CM_Get_Device_ID_List_SizeW(&mut len, w!("USB"), flags) };
    if cr != CR_SUCCESS || len == 0 {
        return Vec::new();
    }

    let mut buf = vec![0u16; (len as usize).saturating_add(2)];
    let cr2 = unsafe { CM_Get_Device_ID_ListW(w!("USB"), &mut buf, flags) };
    if cr2 != CR_SUCCESS {
        return Vec::new();
    }

    let mut ids = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let end = buf[start..]
            .iter()
            .position(|&c| c == 0)
            .map(|rel| start + rel)
            .unwrap_or(buf.len());
        if end == start {
            break;
        }
        ids.push(String::from_utf16_lossy(&buf[start..end]));
        start = end + 1;
    }
    ids
}

#[cfg(not(windows))]
pub fn list_present_usb_ids() -> Vec<String> {
    Vec::new()
}

/// Disable spacedesk's `AndroidUsbControlEnabled` registry toggle (`HKLM\SOFTWARE\datronicsoft\spacedesk\Service`)
/// so `spacedeskService` no longer hijacks Android MTP players (like FiiO M21) into AOA `VID_18D1&PID_2D00`.
/// Returns `true` if the value was previously enabled and successfully switched to `0`.
#[cfg(windows)]
pub fn ensure_spacedesk_android_usb_disabled() -> bool {
    use tracing::info;
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD,
        REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    let mut hkey = HKEY::default();
    let sam = KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY;
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\datronicsoft\\spacedesk\\Service"),
            Some(0),
            sam,
            &mut hkey,
        )
    };
    if open_err != ERROR_SUCCESS {
        return false;
    }

    let mut reg_type = REG_VALUE_TYPE::default();
    let mut val_buf = [0u8; 4];
    let mut cb_data = val_buf.len() as u32;
    let query_err = unsafe {
        RegQueryValueExW(
            hkey,
            w!("AndroidUsbControlEnabled"),
            None,
            Some(&mut reg_type),
            Some(val_buf.as_mut_ptr()),
            Some(&mut cb_data),
        )
    };

    let mut changed = false;
    if query_err == ERROR_SUCCESS && reg_type == REG_DWORD && cb_data == 4 {
        let current = u32::from_le_bytes(val_buf);
        if current != 0 {
            let zero = 0u32.to_le_bytes();
            let set_err = unsafe {
                RegSetValueExW(
                    hkey,
                    w!("AndroidUsbControlEnabled"),
                    Some(0),
                    REG_DWORD,
                    Some(&zero),
                )
            };
            if set_err == ERROR_SUCCESS {
                info!("Auto-disabled spacedesk AndroidUsbControlEnabled (1 -> 0) to prevent FiiO M21 MTP hijack");
                changed = true;
            }
        }
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    changed
}

#[cfg(not(windows))]
pub fn ensure_spacedesk_android_usb_disabled() -> bool {
    false
}
