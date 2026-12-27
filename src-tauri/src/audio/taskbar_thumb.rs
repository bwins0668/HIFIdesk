use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Win32 thumbnail toolbar button ID for Previous Track (`Prev`).
pub const THUMB_BTN_PREV_ID: u32 = 1001;
/// Win32 thumbnail toolbar button ID for Play / Pause (`PlayPause`).
pub const THUMB_BTN_PLAY_PAUSE_ID: u32 = 1002;
/// Win32 thumbnail toolbar button ID for Next Track (`Next`).
pub const THUMB_BTN_NEXT_ID: u32 = 1003;

const PROGRESS_PERMILLE_TOTAL: u64 = 1000;
/// Minimum progress delta (`>= 1%` = 10 permille) that bypasses the 1 Hz throttle.
const THROTTLE_MIN_PERMILLE_DELTA: u64 = 10;
/// Minimum interval between sub-1% progress dispatches to the UI thread (1 Hz).
const THROTTLE_MIN_INTERVAL: Duration = Duration::from_secs(1);

#[cfg(any(windows, test))]
const ICON_SIZE: usize = 20;

/// Transport action triggered from the Windows 11 Taskbar Thumbnail Toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarMediaAction {
    Prev,
    PlayPause,
    Next,
}

/// Maps a Win32 `WM_COMMAND` (`THBN_CLICKED`) button identifier to a [`TaskbarMediaAction`].
pub fn map_thumb_button_id(id: u16) -> Option<TaskbarMediaAction> {
    match u32::from(id) {
        THUMB_BTN_PREV_ID => Some(TaskbarMediaAction::Prev),
        THUMB_BTN_PLAY_PAUSE_ID => Some(TaskbarMediaAction::PlayPause),
        THUMB_BTN_NEXT_ID => Some(TaskbarMediaAction::Next),
        _ => None,
    }
}

/// Computes normalized taskbar progress `(completed, total)` in permille (`0..=1000`, `1000`).
///
/// Non-finite or non-positive inputs safely clamp to `(0, 1000)`.
pub fn compute_taskbar_progress_permille(position_secs: f64, duration_secs: f64) -> (u64, u64) {
    if !position_secs.is_finite()
        || !duration_secs.is_finite()
        || duration_secs <= 0.0
        || position_secs <= 0.0
    {
        return (0, PROGRESS_PERMILLE_TOTAL);
    }

    let ratio = (position_secs / duration_secs).clamp(0.0, 1.0);
    let completed = (ratio * PROGRESS_PERMILLE_TOTAL as f64)
        .round()
        .clamp(0.0, PROGRESS_PERMILLE_TOTAL as f64) as u64;
    (completed.min(PROGRESS_PERMILLE_TOTAL), PROGRESS_PERMILLE_TOTAL)
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct PlaybackSnapshot {
    is_playing: bool,
    has_track: bool,
    progress_permille: u64,
    tooltip: String,
}

#[derive(Debug, Clone)]
struct DispatchedSnapshot {
    snapshot: PlaybackSnapshot,
    dispatched_at: Instant,
}

#[derive(Debug, Default)]
struct ThrottleState {
    pending: Option<PlaybackSnapshot>,
    last_dispatched: Option<DispatchedSnapshot>,
}

/// Determines whether a new playback snapshot should be dispatched to the main UI thread.
///
/// Dispatches immediately on:
/// - First update, play/pause state change, active-track change, or tooltip/title change.
/// - Progress change of `>= 1%` (`>= 10` permille) while a track is active.
/// - Any smaller progress change once at least `1s` (1 Hz) has elapsed since the previous dispatch.
///
/// Suppresses identical snapshots completely so the main UI thread is never flooded.
fn should_dispatch_update(
    last: Option<&DispatchedSnapshot>,
    next: &PlaybackSnapshot,
    now: Instant,
) -> bool {
    let Some(prev) = last else {
        return true;
    };

    if prev.snapshot.is_playing != next.is_playing
        || prev.snapshot.has_track != next.has_track
        || prev.snapshot.tooltip != next.tooltip
    {
        return true;
    }

    if !next.has_track || prev.snapshot.progress_permille == next.progress_permille {
        return false;
    }

    let delta = next
        .progress_permille
        .abs_diff(prev.snapshot.progress_permille);
    if delta >= THROTTLE_MIN_PERMILLE_DELTA {
        return true;
    }

    now.saturating_duration_since(prev.dispatched_at) >= THROTTLE_MIN_INTERVAL
}

/// Controller managing the Windows 11 native Taskbar Thumbnail Transport Toolbar
/// (`Prev` / `Play-Pause` / `Next`) and Taskbar Icon Playback Progress Bar.
///
/// Safe no-op until [`Self::attach`] is called, and graceful no-op on non-Windows
/// platforms or headless test environments.
#[derive(Debug, Clone)]
pub struct TaskbarThumbController {
    attached: Arc<AtomicBool>,
    throttle: Arc<Mutex<ThrottleState>>,
}

impl TaskbarThumbController {
    /// Creates a new unattached controller (safe no-op until [`Self::attach`]).
    pub fn new() -> Self {
        Self {
            attached: Arc::new(AtomicBool::new(false)),
            throttle: Arc::new(Mutex::new(ThrottleState::default())),
        }
    }

    /// Attaches the taskbar thumbnail toolbar and window subclass to Tauri's `"main"` window.
    ///
    /// Schedules Win32 COM (`ITaskbarList3`) and `SetWindowSubclass` setup on Tauri's main UI
    /// thread via `app.run_on_main_thread(...)`. Safe if headless or on non-Windows platforms.
    pub fn attach<F>(&self, app: &tauri::AppHandle, on_action: F)
    where
        F: Fn(TaskbarMediaAction) + Send + Sync + 'static,
    {
        self.attached.store(true, Ordering::Release);

        let initial_snapshot = {
            let mut guard = match self.throttle.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let snap = guard.pending.clone();
            if let Some(ref s) = snap {
                guard.last_dispatched = Some(DispatchedSnapshot {
                    snapshot: s.clone(),
                    dispatched_at: Instant::now(),
                });
            }
            snap
        };

        #[cfg(windows)]
        {
            win::install_action_dispatcher(on_action);
            let app_handle = app.clone();
            if let Err(err) = app.run_on_main_thread(move || {
                win::attach_on_main_thread(&app_handle, initial_snapshot);
            }) {
                tracing::debug!(
                    "TaskbarThumbController::attach run_on_main_thread skipped: {err}"
                );
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (app, on_action, initial_snapshot);
        }
    }

    /// Updates the taskbar play/pause button state, progress bar, and thumbnail tooltip.
    ///
    /// Throttles sub-1% progress changes to 1 Hz and drops identical snapshots so the
    /// main UI thread is never flooded.
    pub fn update_playback(
        &self,
        app: &tauri::AppHandle,
        is_playing: bool,
        has_track: bool,
        position_secs: f64,
        duration_secs: f64,
        tooltip: &str,
    ) {
        let progress_permille = if has_track {
            compute_taskbar_progress_permille(position_secs, duration_secs).0
        } else {
            0
        };
        let snapshot = PlaybackSnapshot {
            is_playing,
            has_track,
            progress_permille,
            tooltip: tooltip.trim().to_string(),
        };

        let should_dispatch = {
            let mut guard = match self.throttle.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };

            if !self.attached.load(Ordering::Acquire) {
                guard.pending = Some(snapshot);
                return;
            }

            let now = Instant::now();
            if should_dispatch_update(guard.last_dispatched.as_ref(), &snapshot, now) {
                guard.last_dispatched = Some(DispatchedSnapshot {
                    snapshot: snapshot.clone(),
                    dispatched_at: now,
                });
                guard.pending = Some(snapshot.clone());
                true
            } else {
                false
            }
        };

        if !should_dispatch {
            return;
        }

        #[cfg(windows)]
        {
            if let Err(err) = app.run_on_main_thread(move || {
                win::apply_playback_on_main_thread(&snapshot);
            }) {
                tracing::debug!(
                    "TaskbarThumbController::update_playback run_on_main_thread skipped: {err}"
                );
            }
        }

        #[cfg(not(windows))]
        {
            let _ = (app, snapshot);
        }
    }
}

impl Default for TaskbarThumbController {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Pure In-Memory 20x20 32-bit Premultiplied BGRA Glyph Rasterizer
// ============================================================================

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThumbGlyph {
    Prev,
    Play,
    Pause,
    Next,
}

/// Neutral silver-white (`#ECEEF2`) for Prev / Next transport controls.
#[cfg(any(windows, test))]
const COLOR_SILVER_RGB: (u8, u8, u8) = (0xEC, 0xEE, 0xF2);
/// Reference audiophile gold (`#D4A853`) for Play / Pause transport controls.
#[cfg(any(windows, test))]
const COLOR_GOLD_RGB: (u8, u8, u8) = (0xD4, 0xA8, 0x53);

#[cfg(any(windows, test))]
#[inline]
fn pack_premultiplied_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let a32 = u32::from(a);
    let r_pre = (u32::from(r) * a32 + 127) / 255;
    let g_pre = (u32::from(g) * a32 + 127) / 255;
    let b_pre = (u32::from(b) * a32 + 127) / 255;
    (a32 << 24) | (r_pre << 16) | (g_pre << 8) | b_pre
}

#[cfg(any(windows, test))]
#[inline]
fn point_in_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
    x >= x0 && x <= x1 && y >= y0 && y <= y1
}

#[cfg(any(windows, test))]
#[inline]
fn point_in_right_triangle(
    x: f32,
    y: f32,
    x_base: f32,
    x_apex: f32,
    y_top: f32,
    y_bot: f32,
) -> bool {
    if x < x_base || x > x_apex {
        return false;
    }
    let cy = 0.5 * (y_top + y_bot);
    let half_h = 0.5 * (y_bot - y_top);
    let t = (x - x_base) / (x_apex - x_base);
    (y - cy).abs() <= half_h * (1.0 - t)
}

#[cfg(any(windows, test))]
#[inline]
fn point_in_left_triangle(
    x: f32,
    y: f32,
    x_apex: f32,
    x_base: f32,
    y_top: f32,
    y_bot: f32,
) -> bool {
    if x < x_apex || x > x_base {
        return false;
    }
    let cy = 0.5 * (y_top + y_bot);
    let half_h = 0.5 * (y_bot - y_top);
    let t = (x_base - x) / (x_base - x_apex);
    (y - cy).abs() <= half_h * (1.0 - t)
}

#[cfg(any(windows, test))]
#[inline]
fn sample_glyph(glyph: ThumbGlyph, x: f32, y: f32) -> bool {
    match glyph {
        ThumbGlyph::Prev => {
            point_in_rect(x, y, 4.0, 4.5, 6.0, 15.5)
                || point_in_left_triangle(x, y, 6.5, 16.0, 4.5, 15.5)
        }
        ThumbGlyph::Next => {
            point_in_right_triangle(x, y, 4.0, 13.5, 4.5, 15.5)
                || point_in_rect(x, y, 14.0, 4.5, 16.0, 15.5)
        }
        ThumbGlyph::Play => point_in_right_triangle(x, y, 5.5, 16.0, 3.5, 16.5),
        ThumbGlyph::Pause => {
            point_in_rect(x, y, 5.0, 4.0, 8.2, 16.0)
                || point_in_rect(x, y, 11.8, 4.0, 15.0, 16.0)
        }
    }
}

/// Rasterizes a crisp 4x4-supersampled `20x20` top-down 32-bit premultiplied BGRA glyph.
#[cfg(any(windows, test))]
fn rasterize_glyph_bgra(glyph: ThumbGlyph) -> Vec<u32> {
    let (r, g, b) = match glyph {
        ThumbGlyph::Prev | ThumbGlyph::Next => COLOR_SILVER_RGB,
        ThumbGlyph::Play | ThumbGlyph::Pause => COLOR_GOLD_RGB,
    };

    let mut pixels = vec![0u32; ICON_SIZE * ICON_SIZE];
    for py in 0..ICON_SIZE {
        for px in 0..ICON_SIZE {
            let mut hits: u32 = 0;
            for sy in 0..4 {
                let fy = py as f32 + (sy as f32 + 0.5) * 0.25;
                for sx in 0..4 {
                    let fx = px as f32 + (sx as f32 + 0.5) * 0.25;
                    if sample_glyph(glyph, fx, fy) {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let alpha = ((hits * 255 + 8) / 16) as u8;
                pixels[py * ICON_SIZE + px] = pack_premultiplied_bgra(r, g, b, alpha);
            }
        }
    }
    pixels
}

/// Encodes a UTF-8 string into a fixed-size null-terminated UTF-16 buffer without splitting
/// surrogate pairs.
#[cfg(any(windows, test))]
fn encode_fixed_wide<const N: usize>(text: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    if N <= 1 {
        return buf;
    }
    let mut pos = 0usize;
    let mut scratch = [0u16; 2];
    for ch in text.chars() {
        let units = ch.encode_utf16(&mut scratch);
        if pos + units.len() >= N {
            break;
        }
        buf[pos..pos + units.len()].copy_from_slice(units);
        pos += units.len();
    }
    buf[pos] = 0;
    buf
}

// ============================================================================
// Windows Native ITaskbarList3 COM Vtable + ComCtl32 Subclass + GDI Icons
// ============================================================================

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{mpsc, Mutex};

    use tauri::Manager;
    use windows::core::{GUID, HRESULT, IUnknown, Interface};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
    };

    use super::{
        encode_fixed_wide, map_thumb_button_id, rasterize_glyph_bgra, PlaybackSnapshot,
        TaskbarMediaAction, ThumbGlyph, ICON_SIZE, PROGRESS_PERMILLE_TOTAL,
        THUMB_BTN_NEXT_ID, THUMB_BTN_PLAY_PAUSE_ID, THUMB_BTN_PREV_ID,
    };

    /// `CLSID_TaskbarList` (`56FDF344-FD6D-11D0-958A-006097C9A090`).
    const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
    /// `IID_ITaskbarList3` (`EA1AFB91-9E28-4B86-90E9-9E9F8A5EEFAF`).
    const IID_ITASKBAR_LIST3: GUID = GUID::from_u128(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);

    /// Subclass identifier (`"HRDS"`) registered via `SetWindowSubclass`.
    const SUBCLASS_ID: usize = 0x4852_4453;

    const WM_COMMAND: u32 = 0x0111;
    const WM_NCDESTROY: u32 = 0x0082;
    const THBN_CLICKED: usize = 0x1800;
    const MSGFLT_ALLOW: u32 = 1;

    /// `TBPFLAG` values for `ITaskbarList3::SetProgressState`.
    pub(super) const TBPF_NOPROGRESS: u32 = 0x0000_0000;
    pub(super) const TBPF_NORMAL: u32 = 0x0000_0002;
    pub(super) const TBPF_PAUSED: u32 = 0x0000_0008;

    /// `THUMBBUTTONMASK` bitflags.
    const THB_ICON: u32 = 0x0000_0002;
    const THB_TOOLTIP: u32 = 0x0000_0004;
    const THB_FLAGS: u32 = 0x0000_0008;

    /// `THUMBBUTTONFLAGS` value.
    const THBF_ENABLED: u32 = 0x0000_0000;

    /// GDI `BI_RGB` / `DIB_RGB_COLORS` constants.
    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;

    /// UTF-16 null-terminated `"TaskbarButtonCreated"`.
    pub(super) const TASKBAR_BUTTON_CREATED_UTF16: &[u16] = &[
        b'T' as u16,
        b'a' as u16,
        b's' as u16,
        b'k' as u16,
        b'b' as u16,
        b'a' as u16,
        b'r' as u16,
        b'B' as u16,
        b'u' as u16,
        b't' as u16,
        b't' as u16,
        b'o' as u16,
        b'n' as u16,
        b'C' as u16,
        b'r' as u16,
        b'e' as u16,
        b'a' as u16,
        b't' as u16,
        b'e' as u16,
        b'd' as u16,
        0,
    ];

    /// Manual `#[repr(C)]` `THUMBBUTTON` matching MSVC `ShObjIdl_core.h`.
    ///
    /// On Windows x64, `h_icon` is 8-byte aligned so `#[repr(C)]` naturally inserts 4 bytes of
    /// padding between `i_bitmap` and `h_icon` (and 4 bytes of tail padding after `dw_flags`,
    /// yielding a 552-byte, 8-byte aligned struct).
    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    pub(super) struct ThumbButton {
        pub(super) dw_mask: u32,
        pub(super) i_id: u32,
        pub(super) i_bitmap: u32,
        pub(super) h_icon: *mut c_void,
        pub(super) sz_tip: [u16; 260],
        pub(super) dw_flags: u32,
    }

    /// Manual `#[repr(C)]` COM vtable for `ITaskbarList3` (21 slots: 0..=20).
    #[repr(C)]
    #[allow(dead_code)]
    pub(super) struct ITaskbarList3Vtbl {
        // IUnknown (slots 0..=2)
        query_interface: unsafe extern "system" fn(
            this: *mut c_void,
            riid: *const GUID,
            ppv_object: *mut *mut c_void,
        ) -> HRESULT,
        add_ref: unsafe extern "system" fn(this: *mut c_void) -> u32,
        release: unsafe extern "system" fn(this: *mut c_void) -> u32,

        // ITaskbarList (slots 3..=7)
        hr_init: unsafe extern "system" fn(this: *mut c_void) -> HRESULT,
        add_tab: unsafe extern "system" fn(this: *mut c_void, hwnd: *mut c_void) -> HRESULT,
        delete_tab: unsafe extern "system" fn(this: *mut c_void, hwnd: *mut c_void) -> HRESULT,
        activate_tab: unsafe extern "system" fn(this: *mut c_void, hwnd: *mut c_void) -> HRESULT,
        set_active_alt: unsafe extern "system" fn(this: *mut c_void, hwnd: *mut c_void) -> HRESULT,

        // ITaskbarList2 (slot 8)
        mark_fullscreen_window: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            f_fullscreen: i32,
        ) -> HRESULT,

        // ITaskbarList3 (slots 9..=20)
        set_progress_value: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            ull_completed: u64,
            ull_total: u64,
        ) -> HRESULT,
        set_progress_state: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            tbp_flags: u32,
        ) -> HRESULT,
        register_tab: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd_tab: *mut c_void,
            hwnd_mdi: *mut c_void,
        ) -> HRESULT,
        unregister_tab:
            unsafe extern "system" fn(this: *mut c_void, hwnd_tab: *mut c_void) -> HRESULT,
        set_tab_order: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd_tab: *mut c_void,
            hwnd_insert_before: *mut c_void,
        ) -> HRESULT,
        set_tab_active: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd_tab: *mut c_void,
            hwnd_mdi: *mut c_void,
            dw_reserved: u32,
        ) -> HRESULT,
        thumb_bar_add_buttons: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            c_buttons: u32,
            p_button: *const ThumbButton,
        ) -> HRESULT,
        thumb_bar_update_buttons: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            c_buttons: u32,
            p_button: *const ThumbButton,
        ) -> HRESULT,
        thumb_bar_set_image_list: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            himl: *mut c_void,
        ) -> HRESULT,
        set_overlay_icon: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            h_icon: *mut c_void,
            psz_description: *const u16,
        ) -> HRESULT,
        set_thumbnail_tooltip: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            psz_tip: *const u16,
        ) -> HRESULT,
        set_thumbnail_clip: unsafe extern "system" fn(
            this: *mut c_void,
            hwnd: *mut c_void,
            prc_clip: *const c_void,
        ) -> HRESULT,
    }

    #[repr(C)]
    struct ITaskbarList3Raw {
        vtbl: *const ITaskbarList3Vtbl,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct RgbQuad {
        rgb_blue: u8,
        rgb_green: u8,
        rgb_red: u8,
        rgb_reserved: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [RgbQuad; 1],
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: *mut c_void,
        hbm_color: *mut c_void,
    }

    type SubclassProc = unsafe extern "system" fn(
        hwnd: *mut c_void,
        u_msg: u32,
        w_param: usize,
        l_param: isize,
        u_id_subclass: usize,
        dw_ref_data: usize,
    ) -> isize;

    #[link(name = "user32")]
    extern "system" {
        fn RegisterWindowMessageW(lp_string: *const u16) -> u32;
        fn ChangeWindowMessageFilterEx(
            hwnd: *mut c_void,
            message: u32,
            action: u32,
            p_change_filter_struct: *mut c_void,
        ) -> i32;
        fn CreateIconIndirect(p_icon_info: *const IconInfo) -> *mut c_void;
        fn DestroyIcon(h_icon: *mut c_void) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateDIBSection(
            hdc: *mut c_void,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> *mut c_void;
        fn CreateBitmap(
            n_width: i32,
            n_height: i32,
            n_planes: u32,
            n_bit_count: u32,
            lp_bits: *const c_void,
        ) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }

    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(
            hwnd: *mut c_void,
            pfn_subclass: SubclassProc,
            u_id_subclass: usize,
            dw_ref_data: usize,
        ) -> i32;
        fn DefSubclassProc(
            hwnd: *mut c_void,
            u_msg: u32,
            w_param: usize,
            l_param: isize,
        ) -> isize;
        fn RemoveWindowSubclass(
            hwnd: *mut c_void,
            pfn_subclass: SubclassProc,
            u_id_subclass: usize,
        ) -> i32;
    }

    static ACTION_TX: Mutex<Option<mpsc::Sender<TaskbarMediaAction>>> = Mutex::new(None);
    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        static MAIN_THREAD_STATE: RefCell<Option<MainThreadTaskbarState>> = const { RefCell::new(None) };
    }

    pub(super) const fn progress_state_flag(has_track: bool, is_playing: bool) -> u32 {
        if !has_track {
            TBPF_NOPROGRESS
        } else if is_playing {
            TBPF_NORMAL
        } else {
            TBPF_PAUSED
        }
    }

    /// RAII wrapper around a raw `ITaskbarList3` COM interface pointer.
    struct TaskbarList3 {
        ptr: *mut ITaskbarList3Raw,
    }

    impl TaskbarList3 {
        unsafe fn create() -> Option<Self> {
            let unknown: IUnknown =
                match CoCreateInstance(&CLSID_TASKBAR_LIST, None, CLSCTX_ALL) {
                    Ok(obj) => obj,
                    Err(err) => {
                        tracing::debug!("CoCreateInstance(CLSID_TaskbarList) failed: {err}");
                        return None;
                    }
                };

            let mut raw: *mut c_void = std::ptr::null_mut();
            let qi_hr = unknown.query(&IID_ITASKBAR_LIST3, &mut raw);
            if qi_hr.is_err() || raw.is_null() {
                tracing::debug!(
                    "QueryInterface(IID_ITaskbarList3) failed: 0x{:08X}",
                    qi_hr.0 as u32
                );
                return None;
            }

            let instance = Self {
                ptr: raw.cast::<ITaskbarList3Raw>(),
            };

            // MUST call HrInit() (vtable slot 3) immediately after instantiation.
            let init_hr = instance.hr_init();
            if init_hr.is_err() {
                tracing::debug!(
                    "ITaskbarList3::HrInit failed: 0x{:08X}",
                    init_hr.0 as u32
                );
                return None;
            }

            Some(instance)
        }

        #[inline]
        unsafe fn vtbl(&self) -> &ITaskbarList3Vtbl {
            &*(*self.ptr).vtbl
        }

        unsafe fn hr_init(&self) -> HRESULT {
            (self.vtbl().hr_init)(self.ptr.cast::<c_void>())
        }

        unsafe fn set_progress_value(
            &self,
            hwnd: *mut c_void,
            completed: u64,
            total: u64,
        ) -> HRESULT {
            (self.vtbl().set_progress_value)(self.ptr.cast::<c_void>(), hwnd, completed, total)
        }

        unsafe fn set_progress_state(&self, hwnd: *mut c_void, flags: u32) -> HRESULT {
            (self.vtbl().set_progress_state)(self.ptr.cast::<c_void>(), hwnd, flags)
        }

        unsafe fn thumb_bar_add_buttons(
            &self,
            hwnd: *mut c_void,
            buttons: &[ThumbButton],
        ) -> HRESULT {
            (self.vtbl().thumb_bar_add_buttons)(
                self.ptr.cast::<c_void>(),
                hwnd,
                buttons.len() as u32,
                buttons.as_ptr(),
            )
        }

        unsafe fn thumb_bar_update_buttons(
            &self,
            hwnd: *mut c_void,
            buttons: &[ThumbButton],
        ) -> HRESULT {
            (self.vtbl().thumb_bar_update_buttons)(
                self.ptr.cast::<c_void>(),
                hwnd,
                buttons.len() as u32,
                buttons.as_ptr(),
            )
        }

        unsafe fn set_thumbnail_tooltip(&self, hwnd: *mut c_void, tip: *const u16) -> HRESULT {
            (self.vtbl().set_thumbnail_tooltip)(self.ptr.cast::<c_void>(), hwnd, tip)
        }
    }

    impl Drop for TaskbarList3 {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe {
                    let release_fn = (*(*self.ptr).vtbl).release;
                    release_fn(self.ptr.cast::<c_void>());
                }
                self.ptr = std::ptr::null_mut();
            }
        }
    }

    /// RAII bundle owning the 4 synthesized `20x20` ARGB `HICON` handles.
    pub(super) struct TaskbarIcons {
        pub(super) prev: *mut c_void,
        pub(super) play: *mut c_void,
        pub(super) pause: *mut c_void,
        pub(super) next: *mut c_void,
    }

    impl TaskbarIcons {
        pub(super) fn synthesize() -> Option<Self> {
            let prev = unsafe { create_argb_icon(&rasterize_glyph_bgra(ThumbGlyph::Prev)) };
            let play = unsafe { create_argb_icon(&rasterize_glyph_bgra(ThumbGlyph::Play)) };
            let pause = unsafe { create_argb_icon(&rasterize_glyph_bgra(ThumbGlyph::Pause)) };
            let next = unsafe { create_argb_icon(&rasterize_glyph_bgra(ThumbGlyph::Next)) };

            let icons = Self {
                prev,
                play,
                pause,
                next,
            };

            if icons.prev.is_null()
                || icons.play.is_null()
                || icons.pause.is_null()
                || icons.next.is_null()
            {
                return None;
            }

            Some(icons)
        }
    }

    impl Drop for TaskbarIcons {
        fn drop(&mut self) {
            for handle in [&mut self.prev, &mut self.play, &mut self.pause, &mut self.next] {
                if !handle.is_null() {
                    unsafe {
                        let _ = DestroyIcon(*handle);
                    }
                    *handle = std::ptr::null_mut();
                }
            }
        }
    }

    unsafe fn create_argb_icon(pixels_bgra: &[u32]) -> *mut c_void {
        debug_assert_eq!(pixels_bgra.len(), ICON_SIZE * ICON_SIZE);

        let bmi = BitmapInfo {
            bmi_header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: ICON_SIZE as i32,
                bi_height: -(ICON_SIZE as i32),
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: (ICON_SIZE * ICON_SIZE * 4) as u32,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            bmi_colors: [RgbQuad {
                rgb_blue: 0,
                rgb_green: 0,
                rgb_red: 0,
                rgb_reserved: 0,
            }],
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(
            std::ptr::null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            std::ptr::null_mut(),
            0,
        );
        if hbm_color.is_null() || bits_ptr.is_null() {
            if !hbm_color.is_null() {
                let _ = DeleteObject(hbm_color);
            }
            return std::ptr::null_mut();
        }

        std::ptr::copy_nonoverlapping(
            pixels_bgra.as_ptr(),
            bits_ptr.cast::<u32>(),
            ICON_SIZE * ICON_SIZE,
        );

        // 1-bpp monochrome AND mask, WORD-aligned per scanline:
        // ICON_SIZE.div_ceil(16) * 2 = 4 bytes per row * 20 rows = 80 zero bytes.
        const MASK_ROW_BYTES: usize = ICON_SIZE.div_ceil(16) * 2;
        let mask_bits = [0u8; MASK_ROW_BYTES * ICON_SIZE];
        let hbm_mask = CreateBitmap(
            ICON_SIZE as i32,
            ICON_SIZE as i32,
            1,
            1,
            mask_bits.as_ptr().cast::<c_void>(),
        );
        if hbm_mask.is_null() {
            let _ = DeleteObject(hbm_color);
            return std::ptr::null_mut();
        }

        let icon_info = IconInfo {
            f_icon: 1,
            x_hotspot: 0,
            y_hotspot: 0,
            hbm_mask,
            hbm_color,
        };
        let h_icon = CreateIconIndirect(&icon_info);

        // `CreateIconIndirect` copies both bitmaps; always free the source GDI objects.
        let _ = DeleteObject(hbm_color);
        let _ = DeleteObject(hbm_mask);

        h_icon
    }

    fn build_thumb_button(id: u32, h_icon: *mut c_void, tooltip: &str) -> ThumbButton {
        ThumbButton {
            dw_mask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
            i_id: id,
            i_bitmap: 0,
            h_icon,
            sz_tip: encode_fixed_wide::<260>(tooltip),
            dw_flags: THBF_ENABLED,
        }
    }

    struct MainThreadTaskbarState {
        hwnd: *mut c_void,
        taskbar: Option<TaskbarList3>,
        icons: TaskbarIcons,
        buttons_added: bool,
        last_applied_playing: Option<bool>,
        last_applied_progress_state: Option<u32>,
        last_applied_tooltip: Option<String>,
        latest_snapshot: PlaybackSnapshot,
        com_initialized: bool,
    }

    impl MainThreadTaskbarState {
        fn build_play_pause_button(&self, is_playing: bool) -> ThumbButton {
            if is_playing {
                build_thumb_button(THUMB_BTN_PLAY_PAUSE_ID, self.icons.pause, "暂停")
            } else {
                build_thumb_button(THUMB_BTN_PLAY_PAUSE_ID, self.icons.play, "播放")
            }
        }

        fn ensure_buttons_added(&mut self) -> bool {
            if self.buttons_added {
                return true;
            }
            if self.taskbar.is_none() {
                self.taskbar = unsafe { TaskbarList3::create() };
            }
            let Some(ref tb) = self.taskbar else {
                return false;
            };

            let buttons = [
                build_thumb_button(THUMB_BTN_PREV_ID, self.icons.prev, "上一曲"),
                self.build_play_pause_button(self.latest_snapshot.is_playing),
                build_thumb_button(THUMB_BTN_NEXT_ID, self.icons.next, "下一曲"),
            ];

            let hr = unsafe { tb.thumb_bar_add_buttons(self.hwnd, &buttons) };
            if hr.is_ok() {
                self.buttons_added = true;
                self.last_applied_playing = Some(self.latest_snapshot.is_playing);
                true
            } else {
                tracing::debug!(
                    "ITaskbarList3::ThumbBarAddButtons deferred/failed: 0x{:08X}",
                    hr.0 as u32
                );
                false
            }
        }

        fn apply_playback(&mut self, snapshot: &PlaybackSnapshot, force_all: bool) {
            self.latest_snapshot = snapshot.clone();

            if self.taskbar.is_none() {
                self.taskbar = unsafe { TaskbarList3::create() };
            }
            let _ = self.ensure_buttons_added();

            if self.buttons_added
                && (force_all || self.last_applied_playing != Some(snapshot.is_playing))
            {
                let play_pause_btn = self.build_play_pause_button(snapshot.is_playing);
                if let Some(ref tb) = self.taskbar {
                    let hr = unsafe { tb.thumb_bar_update_buttons(self.hwnd, &[play_pause_btn]) };
                    if hr.is_ok() {
                        self.last_applied_playing = Some(snapshot.is_playing);
                    }
                }
            }

            let Some(ref tb) = self.taskbar else {
                return;
            };

            let desired_state = progress_state_flag(snapshot.has_track, snapshot.is_playing);
            if snapshot.has_track {
                // SetProgressValue MUST precede SetProgressState because Win32 implicitly
                // transitions the bar to TBPF_NORMAL whenever SetProgressValue is called.
                let _ = unsafe {
                    tb.set_progress_value(
                        self.hwnd,
                        snapshot.progress_permille,
                        PROGRESS_PERMILLE_TOTAL,
                    )
                };
                let _ = unsafe { tb.set_progress_state(self.hwnd, desired_state) };
                self.last_applied_progress_state = Some(desired_state);
            } else if force_all || self.last_applied_progress_state != Some(TBPF_NOPROGRESS) {
                let _ = unsafe { tb.set_progress_state(self.hwnd, TBPF_NOPROGRESS) };
                self.last_applied_progress_state = Some(TBPF_NOPROGRESS);
            }

            if force_all || self.last_applied_tooltip.as_deref() != Some(snapshot.tooltip.as_str())
            {
                let hr = if snapshot.tooltip.is_empty() {
                    unsafe { tb.set_thumbnail_tooltip(self.hwnd, std::ptr::null()) }
                } else {
                    let wide = encode_fixed_wide::<260>(&snapshot.tooltip);
                    unsafe { tb.set_thumbnail_tooltip(self.hwnd, wide.as_ptr()) }
                };
                if hr.is_ok() {
                    self.last_applied_tooltip = Some(snapshot.tooltip.clone());
                }
            }
        }

        fn on_taskbar_button_created(&mut self) {
            self.buttons_added = false;
            self.last_applied_playing = None;
            self.last_applied_progress_state = None;
            self.last_applied_tooltip = None;

            if !self.ensure_buttons_added() {
                // Explorer restart can invalidate an older COM proxy; recreate cleanly.
                self.taskbar = unsafe { TaskbarList3::create() };
                let _ = self.ensure_buttons_added();
            }

            let snap = self.latest_snapshot.clone();
            self.apply_playback(&snap, true);
        }
    }

    impl Drop for MainThreadTaskbarState {
        fn drop(&mut self) {
            // Always release COM interfaces before calling CoUninitialize.
            self.taskbar.take();
            if self.com_initialized {
                self.com_initialized = false;
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    pub(super) fn install_action_dispatcher<F>(on_action: F)
    where
        F: Fn(TaskbarMediaAction) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel::<TaskbarMediaAction>();
        {
            let mut slot = match ACTION_TX.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *slot = Some(tx);
        }

        if let Err(err) = std::thread::Builder::new()
            .name("hiresdesk-taskbar-dispatch".into())
            .spawn(move || {
                while let Ok(action) = rx.recv() {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        on_action(action);
                    }));
                    if outcome.is_err() {
                        tracing::error!("Panic in taskbar media action handler for {:?}", action);
                    }
                }
            })
        {
            tracing::warn!("Failed to spawn hiresdesk-taskbar-dispatch thread: {err}");
        }
    }

    pub(super) fn attach_on_main_thread(
        app: &tauri::AppHandle,
        initial_snapshot: Option<PlaybackSnapshot>,
    ) {
        let Some(win) = app.get_webview_window("main") else {
            tracing::debug!("TaskbarThumbController: main window not found; skipping attach");
            return;
        };
        let Some(hwnd_raw) = win.hwnd().ok().map(|h| h.0 as isize).filter(|&h| h != 0) else {
            tracing::debug!("TaskbarThumbController: main window HWND unavailable; skipping");
            return;
        };
        let hwnd = hwnd_raw as *mut c_void;

        // If already attached to this exact HWND, just apply the latest snapshot.
        let already_attached = MAIN_THREAD_STATE.with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return false;
            };
            if let Some(state) = slot.as_mut() {
                if state.hwnd == hwnd {
                    if let Some(ref snap) = initial_snapshot {
                        state.apply_playback(snap, false);
                    }
                    return true;
                }
            }
            false
        });
        if already_attached {
            return;
        }

        let created_msg = unsafe { RegisterWindowMessageW(TASKBAR_BUTTON_CREATED_UTF16.as_ptr()) };
        if created_msg != 0 {
            TASKBAR_CREATED_MSG.store(created_msg, Ordering::Release);
            unsafe {
                let _ = ChangeWindowMessageFilterEx(
                    hwnd,
                    created_msg,
                    MSGFLT_ALLOW,
                    std::ptr::null_mut(),
                );
            }
        }
        unsafe {
            let _ =
                ChangeWindowMessageFilterEx(hwnd, WM_COMMAND, MSGFLT_ALLOW, std::ptr::null_mut());
        }

        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_initialized = if com_hr == S_OK || com_hr == S_FALSE {
            true
        } else if com_hr == RPC_E_CHANGED_MODE {
            // Expected on Tauri's STA main UI thread (already initialized by WebView2/OLE).
            false
        } else {
            tracing::warn!(
                "TaskbarThumbController CoInitializeEx failed: 0x{:08X}",
                com_hr.0 as u32
            );
            return;
        };

        let Some(icons) = TaskbarIcons::synthesize() else {
            tracing::warn!("TaskbarThumbController failed to synthesize 20x20 ARGB icons");
            if com_initialized {
                unsafe {
                    CoUninitialize();
                }
            }
            return;
        };

        let taskbar = unsafe { TaskbarList3::create() };
        if taskbar.is_none() {
            tracing::debug!("ITaskbarList3 unavailable on this system; skipping taskbar toolbar");
            drop(icons);
            if com_initialized {
                unsafe {
                    CoUninitialize();
                }
            }
            return;
        }

        let initial = initial_snapshot.unwrap_or_default();
        let state = MainThreadTaskbarState {
            hwnd,
            taskbar,
            icons,
            buttons_added: false,
            last_applied_playing: None,
            last_applied_progress_state: None,
            last_applied_tooltip: None,
            latest_snapshot: initial.clone(),
            com_initialized,
        };

        let replaced = MAIN_THREAD_STATE.with(|cell| {
            cell.try_borrow_mut()
                .ok()
                .map(|mut slot| slot.replace(state))
        });
        drop(replaced);

        let subclass_ok =
            unsafe { SetWindowSubclass(hwnd, taskbar_subclass_proc, SUBCLASS_ID, 0) != 0 };
        if !subclass_ok {
            tracing::warn!(
                "SetWindowSubclass(0x{:X}) failed: {}",
                SUBCLASS_ID,
                std::io::Error::last_os_error()
            );
        }

        // Attempt to add buttons immediately in case TaskbarButtonCreated already fired before attach.
        MAIN_THREAD_STATE.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some(state) = slot.as_mut() {
                    if state.hwnd == hwnd {
                        state.apply_playback(&initial, true);
                    }
                }
            }
        });

        tracing::info!("Windows Taskbar Thumbnail Transport Toolbar attached");
    }

    pub(super) fn apply_playback_on_main_thread(snapshot: &PlaybackSnapshot) {
        MAIN_THREAD_STATE.with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut() {
                if let Some(state) = slot.as_mut() {
                    state.apply_playback(snapshot, false);
                }
            }
        });
    }

    unsafe extern "system" fn taskbar_subclass_proc(
        hwnd: *mut c_void,
        u_msg: u32,
        w_param: usize,
        l_param: isize,
        _u_id_subclass: usize,
        _dw_ref_data: usize,
    ) -> isize {
        if u_msg == WM_COMMAND && ((w_param >> 16) & 0xFFFF) == THBN_CLICKED {
            let btn_id = (w_param & 0xFFFF) as u16;
            if let Some(action) = map_thumb_button_id(btn_id) {
                if let Ok(guard) = ACTION_TX.try_lock() {
                    if let Some(tx) = guard.as_ref() {
                        let _ = tx.send(action);
                    }
                }
                return 0;
            }
        }

        let created_msg = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
        if created_msg != 0 && u_msg == created_msg {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                MAIN_THREAD_STATE.with(|cell| {
                    if let Ok(mut slot) = cell.try_borrow_mut() {
                        if let Some(state) = slot.as_mut() {
                            if state.hwnd == hwnd {
                                state.on_taskbar_button_created();
                            }
                        }
                    }
                });
            }));
        } else if u_msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, taskbar_subclass_proc, SUBCLASS_ID);
            let dropped = MAIN_THREAD_STATE.with(|cell| {
                cell.try_borrow_mut().ok().and_then(|mut slot| {
                    if slot.as_ref().is_some_and(|s| s.hwnd == hwnd) {
                        slot.take()
                    } else {
                        None
                    }
                })
            });
            drop(dropped);
        }

        DefSubclassProc(hwnd, u_msg, w_param, l_param)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_thumb_button_ids_accurately() {
        assert_eq!(map_thumb_button_id(1001), Some(TaskbarMediaAction::Prev));
        assert_eq!(
            map_thumb_button_id(1002),
            Some(TaskbarMediaAction::PlayPause)
        );
        assert_eq!(map_thumb_button_id(1003), Some(TaskbarMediaAction::Next));
        assert_eq!(map_thumb_button_id(0), None);
        assert_eq!(map_thumb_button_id(1000), None);
        assert_eq!(map_thumb_button_id(1004), None);
        assert_eq!(map_thumb_button_id(u16::MAX), None);
    }

    #[test]
    fn computes_taskbar_progress_permille_across_bounds() {
        assert_eq!(compute_taskbar_progress_permille(0.0, 200.0), (0, 1000));
        assert_eq!(compute_taskbar_progress_permille(50.0, 200.0), (250, 1000));
        assert_eq!(compute_taskbar_progress_permille(100.0, 200.0), (500, 1000));
        assert_eq!(
            compute_taskbar_progress_permille(200.0, 200.0),
            (1000, 1000)
        );
        assert_eq!(
            compute_taskbar_progress_permille(275.0, 200.0),
            (1000, 1000)
        );
        assert_eq!(compute_taskbar_progress_permille(-5.0, 200.0), (0, 1000));
        assert_eq!(compute_taskbar_progress_permille(10.0, 0.0), (0, 1000));
        assert_eq!(compute_taskbar_progress_permille(10.0, -10.0), (0, 1000));
        assert_eq!(
            compute_taskbar_progress_permille(f64::NAN, 120.0),
            (0, 1000)
        );
        assert_eq!(
            compute_taskbar_progress_permille(30.0, f64::INFINITY),
            (0, 1000)
        );
    }

    #[test]
    fn throttles_identical_and_sub_one_percent_updates_cleanly() {
        let t0 = Instant::now();
        let snap1 = PlaybackSnapshot {
            is_playing: true,
            has_track: true,
            progress_permille: 100,
            tooltip: "Artist - Track A".to_string(),
        };

        // Initial snapshot always dispatches.
        assert!(should_dispatch_update(None, &snap1, t0));

        let last = DispatchedSnapshot {
            snapshot: snap1.clone(),
            dispatched_at: t0,
        };

        // Identical snapshot never dispatches, even after >1s.
        assert!(!should_dispatch_update(
            Some(&last),
            &snap1,
            t0 + Duration::from_secs(5)
        ));

        // Sub-1% progress change (<10 permille) within 1s is suppressed.
        let small_step = PlaybackSnapshot {
            progress_permille: 105,
            ..snap1.clone()
        };
        assert!(!should_dispatch_update(
            Some(&last),
            &small_step,
            t0 + Duration::from_millis(500)
        ));

        // Same sub-1% progress change dispatches once 1s elapses (1 Hz).
        assert!(should_dispatch_update(
            Some(&last),
            &small_step,
            t0 + Duration::from_secs(1)
        ));

        // >= 1% progress jump dispatches immediately (e.g. seek).
        let big_jump = PlaybackSnapshot {
            progress_permille: 110,
            ..snap1.clone()
        };
        assert!(should_dispatch_update(
            Some(&last),
            &big_jump,
            t0 + Duration::from_millis(50)
        ));

        // Play-state or tooltip change dispatches immediately.
        let paused = PlaybackSnapshot {
            is_playing: false,
            ..snap1.clone()
        };
        assert!(should_dispatch_update(
            Some(&last),
            &paused,
            t0 + Duration::from_millis(10)
        ));

        let renamed = PlaybackSnapshot {
            tooltip: "Artist - Track B".to_string(),
            ..snap1
        };
        assert!(should_dispatch_update(
            Some(&last),
            &renamed,
            t0 + Duration::from_millis(10)
        ));
    }

    #[test]
    fn controller_is_send_sync_and_constructs_safely() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<TaskbarThumbController>();

        let ctrl = TaskbarThumbController::new();
        let ctrl_default = TaskbarThumbController::default();
        assert!(!ctrl.attached.load(Ordering::Acquire));
        assert!(!ctrl_default.attached.load(Ordering::Acquire));
    }

    #[test]
    fn rasterizes_four_crisp_20x20_glyphs_with_exact_palette_and_symmetry() {
        let prev = rasterize_glyph_bgra(ThumbGlyph::Prev);
        let next = rasterize_glyph_bgra(ThumbGlyph::Next);
        let play = rasterize_glyph_bgra(ThumbGlyph::Play);
        let pause = rasterize_glyph_bgra(ThumbGlyph::Pause);

        for buf in [&prev, &next, &play, &pause] {
            assert_eq!(buf.len(), ICON_SIZE * ICON_SIZE);
            // Corners remain transparent.
            assert_eq!(buf[0], 0);
            assert_eq!(buf[ICON_SIZE - 1], 0);
            assert_eq!(buf[(ICON_SIZE - 1) * ICON_SIZE], 0);
            assert_eq!(buf[ICON_SIZE * ICON_SIZE - 1], 0);
        }

        // Prev & Next use #ECEEF2 opaque pixels and are exact horizontal mirrors.
        let expected_silver = pack_premultiplied_bgra(0xEC, 0xEE, 0xF2, 0xFF);
        assert!(prev.contains(&expected_silver));
        assert!(next.contains(&expected_silver));
        for py in 0..ICON_SIZE {
            for px in 0..ICON_SIZE {
                assert_eq!(
                    prev[py * ICON_SIZE + px],
                    next[py * ICON_SIZE + (ICON_SIZE - 1 - px)]
                );
            }
        }

        // Play & Pause use #D4A853 opaque pixels and are distinct glyphs.
        let expected_gold = pack_premultiplied_bgra(0xD4, 0xA8, 0x53, 0xFF);
        assert!(play.contains(&expected_gold));
        assert!(pause.contains(&expected_gold));
        assert_ne!(play, pause);
    }

    #[test]
    fn fixed_wide_encoder_truncates_safely_and_null_terminates() {
        let short = encode_fixed_wide::<8>("播放");
        assert_eq!(short[2], 0);
        assert_eq!(String::from_utf16(&short[..2]).unwrap(), "播放");

        // Ensure surrogate pair is never split across the buffer boundary.
        let emoji_like = encode_fixed_wide::<3>("A\u{1D11E}");
        assert_eq!(emoji_like[0], b'A' as u16);
        assert_eq!(emoji_like[1], 0);
        assert_eq!(emoji_like[2], 0);
    }

    #[cfg(windows)]
    #[test]
    fn win32_com_vtable_and_thumbbutton_layout_are_exact() {
        assert_eq!(
            std::mem::size_of::<win::ITaskbarList3Vtbl>(),
            21 * std::mem::size_of::<usize>()
        );
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<win::ThumbButton>(), 552);
            assert_eq!(std::mem::align_of::<win::ThumbButton>(), 8);
        }

        assert_eq!(win::progress_state_flag(false, false), win::TBPF_NOPROGRESS);
        assert_eq!(win::progress_state_flag(false, true), win::TBPF_NOPROGRESS);
        assert_eq!(win::progress_state_flag(true, true), win::TBPF_NORMAL);
        assert_eq!(win::progress_state_flag(true, false), win::TBPF_PAUSED);

        assert_eq!(win::TASKBAR_BUTTON_CREATED_UTF16.last(), Some(&0));
        assert_eq!(
            String::from_utf16(
                &win::TASKBAR_BUTTON_CREATED_UTF16[..win::TASKBAR_BUTTON_CREATED_UTF16.len() - 1]
            )
            .expect("valid UTF-16"),
            "TaskbarButtonCreated"
        );

        // Verify in-memory HICON synthesis succeeds and cleans up cleanly via Drop.
        let icons = win::TaskbarIcons::synthesize();
        assert!(icons.is_some());
        drop(icons);
    }
}
