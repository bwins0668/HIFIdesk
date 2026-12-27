use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

/// Shared cross-source debounce window (ms) preventing duplicate Play/Pause/Next/Prev toggles
/// when Windows dispatches both `WH_KEYBOARD_LL` and WinRT SMTC events for a single headset press.
pub const MEDIA_ACTION_DEBOUNCE_MS: u64 = 180;

pub const TRAY_ICON_ID: &str = "hiresdesk-tray";
pub const TRAY_MENU_NOW_PLAYING_ID: &str = "tray_now_playing";
pub const TRAY_MENU_TOGGLE_PLAY_ID: &str = "tray_toggle_play";
pub const TRAY_MENU_PREV_ID: &str = "tray_prev";
pub const TRAY_MENU_NEXT_ID: &str = "tray_next";
pub const TRAY_MENU_SHOW_ID: &str = "tray_show";
pub const TRAY_MENU_QUIT_ID: &str = "tray_quit";

const TRAY_NOW_PLAYING_MAX_CHARS: usize = 42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKeyAction {
    PlayPause,
    Next,
    Prev,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtcAction {
    Play,
    Pause,
    Next,
    Prev,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SmtcMetadata {
    pub is_playing: bool,
    pub has_track: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    TogglePlay,
    Prev,
    Next,
    ShowWindow,
    Quit,
}

/// Lock-free atomic debouncer shared between `MediaKeyService` (`WH_KEYBOARD_LL`) and
/// `SmtcController` (WinRT SMTC) so a single Bluetooth headset or keyboard media press
/// never fires both handlers within `180ms`.
#[derive(Debug)]
pub struct MediaActionDebouncer {
    last_action_ms: AtomicU64,
    window_ms: u64,
}

impl Default for MediaActionDebouncer {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaActionDebouncer {
    pub fn new() -> Self {
        Self::with_window_ms(MEDIA_ACTION_DEBOUNCE_MS)
    }

    pub fn with_window_ms(window_ms: u64) -> Self {
        Self {
            last_action_ms: AtomicU64::new(0),
            window_ms,
        }
    }

    pub fn should_allow(&self) -> bool {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1)
            .max(1);
        self.should_allow_at(now_ms)
    }

    pub fn should_allow_at(&self, now_ms: u64) -> bool {
        let timestamp = now_ms.max(1);
        loop {
            let prev = self.last_action_ms.load(Ordering::Acquire);
            if prev != 0 && timestamp.saturating_sub(prev) < self.window_ms {
                return false;
            }
            if self
                .last_action_ms
                .compare_exchange(prev, timestamp, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }
}

/// Restore, unminimize, show, and focus Tauri's `"main"` window safely from tray or IPC wake.
pub fn restore_and_focus_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn truncate_chars_ellipsis(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = input.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

/// Format the read-only tray `"now playing"` menu label (`"未在播放"` or `"<Title> — <Artist>"`, <= 42 chars).
pub fn format_tray_now_playing(title: &str, artist: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        return "未在播放".to_string();
    }
    let a = artist.trim();
    let full = if a.is_empty() {
        t.to_string()
    } else {
        format!("{t} — {a}")
    };
    truncate_chars_ellipsis(&full, TRAY_NOW_PLAYING_MAX_CHARS)
}

/// Format the system tray hover tooltip text.
pub fn format_tray_tooltip(is_playing: bool, title: &str, artist: &str) -> String {
    let t = title.trim();
    if t.is_empty() {
        return "HiResDesk".to_string();
    }
    let status = if is_playing { "正在播放" } else { "已暂停" };
    let label = format_tray_now_playing(t, artist);
    format!("HiResDesk · {status}：{label}")
}

#[derive(Debug)]
pub struct MediaKeyService {
    enabled: Arc<AtomicBool>,
}

impl MediaKeyService {
    /// Starts a global non-consuming hardware media key observer with a dedicated debouncer.
    pub fn start<F: Fn(MediaKeyAction) + Send + Sync + 'static>(
        enabled: bool,
        handler: F,
    ) -> Arc<Self> {
        Self::start_with_debouncer(enabled, Arc::new(MediaActionDebouncer::new()), handler)
    }

    /// Starts a global non-consuming hardware media key observer sharing `debouncer` with SMTC.
    ///
    /// On Windows, this installs a genuine `WH_KEYBOARD_LL` hook on a dedicated
    /// daemon thread (`hiresdesk-media-keys`) that observes media virtual keys
    /// without consuming or blocking them (`CallNextHookEx` is always invoked).
    /// On non-Windows platforms, this is a clean no-op stub that tracks `enabled`.
    pub fn start_with_debouncer<F: Fn(MediaKeyAction) + Send + Sync + 'static>(
        enabled: bool,
        debouncer: Arc<MediaActionDebouncer>,
        handler: F,
    ) -> Arc<Self> {
        let service = Arc::new(Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
        });

        #[cfg(windows)]
        win::start_hook(Arc::clone(&service.enabled), debouncer, handler);

        #[cfg(not(windows))]
        {
            let _ = (debouncer, handler);
        }

        service
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }
}

/// Windows 10/11 System Media Transport Controls (SMTC) controller running on a dedicated
/// WinRT COM MTA thread (`hiresdesk-smtc`). Degrades silently if SMTC is unavailable.
pub struct SmtcController {
    tx: Option<mpsc::Sender<SmtcMetadata>>,
    last_sent: Mutex<Option<SmtcMetadata>>,
}

impl std::fmt::Debug for SmtcController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtcController")
            .field("active", &self.tx.is_some())
            .finish()
    }
}

impl SmtcController {
    /// Create a silent no-op SMTC controller (used in tests or non-Windows targets).
    pub fn noop() -> Arc<Self> {
        Arc::new(Self {
            tx: None,
            last_sent: Mutex::new(None),
        })
    }

    /// Spawn the dedicated `hiresdesk-smtc` WinRT MTA thread and register `ButtonPressed`
    /// dispatching explicit `Play` / `Pause` / `Next` / `Prev` / `Stop` actions through `debouncer`.
    pub fn start<F>(debouncer: Arc<MediaActionDebouncer>, on_action: F) -> Arc<Self>
    where
        F: Fn(SmtcAction) + Send + Sync + 'static,
    {
        #[cfg(windows)]
        {
            let tx = smtc_win::spawn_smtc_thread(debouncer, on_action);
            Arc::new(Self {
                tx,
                last_sent: Mutex::new(None),
            })
        }

        #[cfg(not(windows))]
        {
            let _ = (debouncer, on_action);
            Self::noop()
        }
    }

    /// Non-blocking, deduplicated metadata & playback-status push to the WinRT SMTC thread.
    /// Identical state transitions are skipped immediately with zero channel traffic.
    pub fn update(&self, meta: SmtcMetadata) {
        let Some(ref tx) = self.tx else {
            return;
        };
        {
            let mut guard = match self.last_sent.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if guard.as_ref() == Some(&meta) {
                return;
            }
            *guard = Some(meta.clone());
        }
        let _ = tx.send(meta);
    }
}

struct TrayRuntime {
    tray: TrayIcon<Wry>,
    now_playing_item: MenuItem<Wry>,
    toggle_play_item: MenuItem<Wry>,
    last_now_playing: String,
    last_toggle_label: String,
    last_tooltip: String,
}

/// Native Windows System Tray controller built on Tauri v2 `tauri::tray` + `tauri::menu`.
/// Degrades silently if tray creation fails (never panics or blocks app startup).
pub struct TrayController {
    runtime: Mutex<Option<TrayRuntime>>,
}

impl std::fmt::Debug for TrayController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let attached = self
            .runtime
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        f.debug_struct("TrayController")
            .field("attached", &attached)
            .finish()
    }
}

impl TrayController {
    /// Attach the `"hiresdesk-tray"` system tray icon and right-click context menu.
    pub fn attach<F>(app: &AppHandle, on_action: F) -> Arc<Self>
    where
        F: Fn(TrayAction) + Send + Sync + 'static,
    {
        match Self::try_build_runtime(app, on_action) {
            Ok(rt) => Arc::new(Self {
                runtime: Mutex::new(Some(rt)),
            }),
            Err(err) => {
                tracing::warn!("System tray unavailable (degrading silently): {err}");
                Arc::new(Self {
                    runtime: Mutex::new(None),
                })
            }
        }
    }

    fn try_build_runtime<F>(app: &AppHandle, on_action: F) -> tauri::Result<TrayRuntime>
    where
        F: Fn(TrayAction) + Send + Sync + 'static,
    {
        let initial_now_playing = "未在播放".to_string();
        let initial_toggle_label = "播放".to_string();
        let initial_tooltip = "HiResDesk".to_string();

        let now_playing_item = MenuItem::with_id(
            app,
            TRAY_MENU_NOW_PLAYING_ID,
            &initial_now_playing,
            false,
            None::<&str>,
        )?;
        let sep_top = PredefinedMenuItem::separator(app)?;
        let toggle_play_item = MenuItem::with_id(
            app,
            TRAY_MENU_TOGGLE_PLAY_ID,
            &initial_toggle_label,
            true,
            None::<&str>,
        )?;
        let prev_item =
            MenuItem::with_id(app, TRAY_MENU_PREV_ID, "上一曲", true, None::<&str>)?;
        let next_item =
            MenuItem::with_id(app, TRAY_MENU_NEXT_ID, "下一曲", true, None::<&str>)?;
        let sep_bottom = PredefinedMenuItem::separator(app)?;
        let show_item =
            MenuItem::with_id(app, TRAY_MENU_SHOW_ID, "主界面", true, None::<&str>)?;
        let quit_item = MenuItem::with_id(app, TRAY_MENU_QUIT_ID, "退出", true, None::<&str>)?;

        let menu = Menu::with_items(
            app,
            &[
                &now_playing_item,
                &sep_top,
                &toggle_play_item,
                &prev_item,
                &next_item,
                &sep_bottom,
                &show_item,
                &quit_item,
            ],
        )?;

        let action_cb = Arc::new(on_action);
        let menu_cb = Arc::clone(&action_cb);

        let mut builder = TrayIconBuilder::with_id(TRAY_ICON_ID)
            .menu(&menu)
            .tooltip(&initial_tooltip)
            .show_menu_on_left_click(false)
            .on_menu_event(move |_app, event| {
                let mapped = match event.id().as_ref() {
                    TRAY_MENU_TOGGLE_PLAY_ID => Some(TrayAction::TogglePlay),
                    TRAY_MENU_PREV_ID => Some(TrayAction::Prev),
                    TRAY_MENU_NEXT_ID => Some(TrayAction::Next),
                    TRAY_MENU_SHOW_ID => Some(TrayAction::ShowWindow),
                    TRAY_MENU_QUIT_ID => Some(TrayAction::Quit),
                    _ => None,
                };
                if let Some(action) = mapped {
                    let cb = Arc::clone(&menu_cb);
                    let outcome =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                            cb(action);
                        }));
                    if outcome.is_err() {
                        tracing::error!("Panic inside tray menu handler for {:?}", action);
                    }
                }
            })
            .on_tray_icon_event(|tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    restore_and_focus_main_window(tray.app_handle());
                }
            });

        if let Some(icon) = app.default_window_icon() {
            builder = builder.icon(icon.clone());
        }

        let tray = builder.build(app)?;

        Ok(TrayRuntime {
            tray,
            now_playing_item,
            toggle_play_item,
            last_now_playing: initial_now_playing,
            last_toggle_label: initial_toggle_label,
            last_tooltip: initial_tooltip,
        })
    }

    /// Update tray `"now playing"` label, `"播放"`/`"暂停"` button, and hover tooltip ONLY when changed.
    pub fn update(&self, is_playing: bool, title: &str, artist: &str) {
        let now_playing = format_tray_now_playing(title, artist);
        let toggle_label = if is_playing { "暂停" } else { "播放" };
        let tooltip = format_tray_tooltip(is_playing, title, artist);

        let mut guard = match self.runtime.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(rt) = guard.as_mut() else {
            return;
        };

        if rt.last_now_playing != now_playing {
            let _ = rt.now_playing_item.set_text(&now_playing);
            rt.last_now_playing = now_playing;
        }
        if rt.last_toggle_label != toggle_label {
            let _ = rt.toggle_play_item.set_text(toggle_label);
            rt.last_toggle_label = toggle_label.to_string();
        }
        if rt.last_tooltip != tooltip {
            let _ = rt.tray.set_tooltip(Some(&tooltip));
            rt.last_tooltip = tooltip;
        }
    }
}

#[cfg(windows)]
mod smtc_win {
    use std::path::Path;
    use std::sync::{mpsc, Arc};

    use windows::core::HSTRING;
    use windows::Foundation::TypedEventHandler;
    use windows::Media::Playback::MediaPlayer;
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
    };
    use windows::Storage::Streams::RandomAccessStreamReference;
    use windows::Storage::StorageFile;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    use super::{MediaActionDebouncer, SmtcAction, SmtcMetadata};

    struct ComMtaGuard(bool);

    impl Drop for ComMtaGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Paired with a successful `CoInitializeEx` on this exact OS thread.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    pub(super) fn map_smtc_button(btn: SystemMediaTransportControlsButton) -> Option<SmtcAction> {
        match btn {
            SystemMediaTransportControlsButton::Play => Some(SmtcAction::Play),
            SystemMediaTransportControlsButton::Pause => Some(SmtcAction::Pause),
            SystemMediaTransportControlsButton::Next => Some(SmtcAction::Next),
            SystemMediaTransportControlsButton::Previous => Some(SmtcAction::Prev),
            SystemMediaTransportControlsButton::Stop => Some(SmtcAction::Stop),
            _ => None,
        }
    }

    fn normalize_winrt_local_path(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("data:")
            || trimmed.starts_with("blob:")
        {
            return None;
        }
        let path = Path::new(trimmed);
        if !path.is_file() {
            return None;
        }
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let s = resolved.to_string_lossy();
        let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
        Some(stripped.replace('/', "\\"))
    }

    fn load_cover_thumbnail(win_path: &str) -> Option<RandomAccessStreamReference> {
        let hpath = HSTRING::from(win_path);
        let op = StorageFile::GetFileFromPathAsync(&hpath).ok()?;
        let storage_file = op.join().ok()?;
        RandomAccessStreamReference::CreateFromFile(&storage_file).ok()
    }

    pub(super) fn spawn_smtc_thread<F>(
        debouncer: Arc<MediaActionDebouncer>,
        on_action: F,
    ) -> Option<mpsc::Sender<SmtcMetadata>>
    where
        F: Fn(SmtcAction) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel::<SmtcMetadata>();
        let spawn_res = std::thread::Builder::new()
            .name("hiresdesk-smtc".to_string())
            .spawn(move || {
                if let Err(err) = run_smtc_loop(rx, debouncer, on_action) {
                    tracing::debug!("WinRT SMTC unavailable (degrading silently): {err}");
                }
            });

        match spawn_res {
            Ok(_) => Some(tx),
            Err(err) => {
                tracing::warn!("Failed to spawn hiresdesk-smtc thread: {err}");
                None
            }
        }
    }

    fn run_smtc_loop<F>(
        rx: mpsc::Receiver<SmtcMetadata>,
        debouncer: Arc<MediaActionDebouncer>,
        on_action: F,
    ) -> windows::core::Result<()>
    where
        F: Fn(SmtcAction) + Send + Sync + 'static,
    {
        // SAFETY: Dedicated WinRT worker thread initializes COM in multithreaded apartment mode.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let _com_guard = ComMtaGuard(hr.is_ok());

        let player = MediaPlayer::new()?;
        if let Ok(cmd_mgr) = player.CommandManager() {
            let _ = cmd_mgr.SetIsEnabled(false);
        }

        let smtc = player.SystemMediaTransportControls()?;
        let _ = smtc.SetIsEnabled(true);
        let _ = smtc.SetIsPlayEnabled(true);
        let _ = smtc.SetIsPauseEnabled(true);
        let _ = smtc.SetIsNextEnabled(true);
        let _ = smtc.SetIsPreviousEnabled(true);
        let _ = smtc.SetIsStopEnabled(true);
        let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Stopped);

        let action_cb = Arc::new(on_action);
        let button_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            let Some(args_ref) = args.as_ref() else {
                return Ok(());
            };
            let Ok(button) = args_ref.Button() else {
                return Ok(());
            };
            let Some(action) = map_smtc_button(button) else {
                return Ok(());
            };
            if !debouncer.should_allow() {
                return Ok(());
            }
            let cb = Arc::clone(&action_cb);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                cb(action);
            }));
            if outcome.is_err() {
                tracing::error!("Panic inside SMTC ButtonPressed handler for {:?}", action);
            }
            Ok(())
        });

        let _button_token = smtc.ButtonPressed(&button_handler)?;
        tracing::info!("WinRT SystemMediaTransportControls (SMTC) initialized");

        let mut cached_cover_path: Option<String> = None;
        let mut cached_thumb: Option<RandomAccessStreamReference> = None;

        while let Ok(mut meta) = rx.recv() {
            // Coalesce rapid state transitions so only the newest metadata is pushed to WinRT.
            while let Ok(newer) = rx.try_recv() {
                meta = newer;
            }

            let status = if !meta.has_track {
                MediaPlaybackStatus::Stopped
            } else if meta.is_playing {
                MediaPlaybackStatus::Playing
            } else {
                MediaPlaybackStatus::Paused
            };
            let _ = smtc.SetPlaybackStatus(status);

            if let Ok(updater) = smtc.DisplayUpdater() {
                if !meta.has_track {
                    let _ = updater.ClearAll();
                    let _ = updater.SetType(MediaPlaybackType::Music);
                    let _ = updater.Update();
                    continue;
                }

                let _ = updater.SetType(MediaPlaybackType::Music);
                if let Ok(music) = updater.MusicProperties() {
                    let _ = music.SetTitle(&HSTRING::from(meta.title.as_str()));
                    let _ = music.SetArtist(&HSTRING::from(meta.artist.as_str()));
                    let _ = music.SetAlbumTitle(&HSTRING::from(meta.album.as_str()));
                }

                let next_cover = meta
                    .cover_path
                    .as_deref()
                    .and_then(normalize_winrt_local_path);
                if next_cover != cached_cover_path {
                    cached_cover_path = next_cover.clone();
                    cached_thumb = next_cover.as_deref().and_then(load_cover_thumbnail);
                }
                let _ = updater.SetThumbnail(cached_thumb.as_ref());
                let _ = updater.Update();
            }
        }

        let _ = player.Close();
        Ok(())
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    use super::{MediaActionDebouncer, MediaKeyAction};

    const WH_KEYBOARD_LL: i32 = 13;
    const HC_ACTION: i32 = 0;
    const WM_KEYDOWN: usize = 0x0100;
    const WM_SYSKEYDOWN: usize = 0x0104;

    const VK_MEDIA_NEXT_TRACK: u32 = 0xB0;
    const VK_MEDIA_PREV_TRACK: u32 = 0xB1;
    const VK_MEDIA_STOP: u32 = 0xB2;
    const VK_MEDIA_PLAY_PAUSE: u32 = 0xB3;

    type HookProc = unsafe extern "system" fn(code: i32, wparam: usize, lparam: isize) -> isize;

    #[repr(C)]
    struct Point {
        _x: i32,
        _y: i32,
    }

    #[repr(C)]
    struct Msg {
        _hwnd: *mut c_void,
        _message: u32,
        _wparam: usize,
        _lparam: isize,
        _time: u32,
        _pt: Point,
    }

    impl Msg {
        fn zeroed() -> Self {
            Self {
                _hwnd: std::ptr::null_mut(),
                _message: 0,
                _wparam: 0,
                _lparam: 0,
                _time: 0,
                _pt: Point { _x: 0, _y: 0 },
            }
        }
    }

    #[repr(C)]
    struct KbdLlHookStruct {
        vk_code: u32,
        _scan_code: u32,
        _flags: u32,
        _time: u32,
        _dw_extra_info: usize,
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowsHookExW(
            id_hook: i32,
            lpfn: HookProc,
            hmod: *mut c_void,
            dw_thread_id: u32,
        ) -> *mut c_void;

        fn CallNextHookEx(
            hhk: *mut c_void,
            n_code: i32,
            wparam: usize,
            lparam: isize,
        ) -> isize;

        fn UnhookWindowsHookEx(hhk: *mut c_void) -> i32;

        fn GetMessageW(
            lp_msg: *mut Msg,
            hwnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;

        fn TranslateMessage(lp_msg: *const Msg) -> i32;

        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    struct HookDispatch {
        enabled: Arc<AtomicBool>,
        tx: mpsc::Sender<MediaKeyAction>,
    }

    static HOOK_DISPATCH: Mutex<Option<HookDispatch>> = Mutex::new(None);
    static HOOK_THREAD_STARTED: AtomicBool = AtomicBool::new(false);

    pub(super) fn map_vk_to_action(vk_code: u32) -> Option<MediaKeyAction> {
        match vk_code {
            VK_MEDIA_PLAY_PAUSE => Some(MediaKeyAction::PlayPause),
            VK_MEDIA_NEXT_TRACK => Some(MediaKeyAction::Next),
            VK_MEDIA_PREV_TRACK => Some(MediaKeyAction::Prev),
            VK_MEDIA_STOP => Some(MediaKeyAction::Stop),
            _ => None,
        }
    }

    unsafe extern "system" fn low_level_keyboard_proc(
        code: i32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if code == HC_ACTION
            && (wparam == WM_KEYDOWN || wparam == WM_SYSKEYDOWN)
            && lparam != 0
        {
            let kb = &*(lparam as *const KbdLlHookStruct);
            if let Some(action) = map_vk_to_action(kb.vk_code) {
                if let Ok(guard) = HOOK_DISPATCH.try_lock() {
                    if let Some(dispatch) = guard.as_ref() {
                        if dispatch.enabled.load(Ordering::Acquire) {
                            let _ = dispatch.tx.send(action);
                        }
                    }
                }
            }
        }

        // Non-consuming observer: always pass the event through untouched.
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    pub(super) fn start_hook<F>(
        enabled: Arc<AtomicBool>,
        debouncer: Arc<MediaActionDebouncer>,
        handler: F,
    ) where
        F: Fn(MediaKeyAction) + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel::<MediaKeyAction>();

        {
            let mut slot = match HOOK_DISPATCH.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            *slot = Some(HookDispatch { enabled, tx });
        }

        if let Err(err) = std::thread::Builder::new()
            .name("hiresdesk-media-keys-dispatch".into())
            .spawn(move || {
                while let Ok(action) = rx.recv() {
                    if !debouncer.should_allow() {
                        continue;
                    }
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handler(action);
                    }));
                    if outcome.is_err() {
                        tracing::error!("Panic in media key handler for {:?}", action);
                    }
                }
            })
        {
            tracing::warn!("Failed to spawn hiresdesk-media-keys-dispatch thread: {err}");
            return;
        }

        if HOOK_THREAD_STARTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let spawn_result = std::thread::Builder::new()
            .name("hiresdesk-media-keys".into())
            .spawn(|| unsafe {
                let hmod = GetModuleHandleW(std::ptr::null());
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, low_level_keyboard_proc, hmod, 0);
                if hook.is_null() {
                    tracing::warn!(
                        "SetWindowsHookExW(WH_KEYBOARD_LL) failed: {}",
                        std::io::Error::last_os_error()
                    );
                    HOOK_THREAD_STARTED.store(false, Ordering::Release);
                    return;
                }

                tracing::info!("Global WH_KEYBOARD_LL media key observer started");

                let mut msg = Msg::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                let _ = UnhookWindowsHookEx(hook);
                HOOK_THREAD_STARTED.store(false, Ordering::Release);
            });

        if let Err(err) = spawn_result {
            HOOK_THREAD_STARTED.store(false, Ordering::Release);
            tracing::warn!("Failed to spawn hiresdesk-media-keys thread: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_state_toggles_cleanly() {
        let svc = MediaKeyService {
            enabled: Arc::new(AtomicBool::new(false)),
        };
        assert!(!svc.is_enabled());
        svc.set_enabled(true);
        assert!(svc.is_enabled());
        svc.set_enabled(false);
        assert!(!svc.is_enabled());
    }

    #[test]
    fn shared_media_action_debouncer_suppresses_within_180ms_window() {
        let debouncer = Arc::new(MediaActionDebouncer::new());
        let for_keyboard = Arc::clone(&debouncer);
        let for_smtc = Arc::clone(&debouncer);

        assert!(for_keyboard.should_allow_at(10_000));
        // Duplicate SMTC event arriving 35ms later must be suppressed
        assert!(!for_smtc.should_allow_at(10_035));
        // Duplicate at 179ms boundary still suppressed
        assert!(!for_smtc.should_allow_at(10_179));
        // Exactly 180ms later is allowed
        assert!(for_smtc.should_allow_at(10_180));
        // Immediate keyboard echo suppressed again
        assert!(!for_keyboard.should_allow_at(10_200));
        // Subsequent press well outside window allowed
        assert!(for_keyboard.should_allow_at(10_500));
    }

    #[test]
    fn tray_now_playing_and_tooltip_format_safely_with_cjk_truncation() {
        assert_eq!(format_tray_now_playing("", ""), "未在播放");
        assert_eq!(format_tray_now_playing("   ", "Artist"), "未在播放");
        assert_eq!(format_tray_now_playing("月光奏鸣曲", ""), "月光奏鸣曲");
        assert_eq!(
            format_tray_now_playing("月光奏鸣曲", "贝多芬"),
            "月光奏鸣曲 — 贝多芬"
        );

        let long_title = "第一交响曲降E大调作品编号非常长的中文高解析母带专辑完整版测试曲目标题名称第一乐章";
        let truncated = format_tray_now_playing(long_title, "维也纳爱乐乐团");
        assert_eq!(truncated.chars().count(), TRAY_NOW_PLAYING_MAX_CHARS);
        assert!(truncated.ends_with('…'));

        assert_eq!(format_tray_tooltip(false, "", ""), "HiResDesk");
        assert_eq!(
            format_tray_tooltip(true, "渡口", "蔡琴"),
            "HiResDesk · 正在播放：渡口 — 蔡琴"
        );
        assert_eq!(
            format_tray_tooltip(false, "渡口", "蔡琴"),
            "HiResDesk · 已暂停：渡口 — 蔡琴"
        );
    }

    #[cfg(windows)]
    #[test]
    fn maps_media_virtual_keys_accurately() {
        assert_eq!(win::map_vk_to_action(0xB3), Some(MediaKeyAction::PlayPause));
        assert_eq!(win::map_vk_to_action(0xB0), Some(MediaKeyAction::Next));
        assert_eq!(win::map_vk_to_action(0xB1), Some(MediaKeyAction::Prev));
        assert_eq!(win::map_vk_to_action(0xB2), Some(MediaKeyAction::Stop));
        assert_eq!(win::map_vk_to_action(0x20), None);
        assert_eq!(win::map_vk_to_action(0x41), None);
    }

    #[cfg(windows)]
    #[test]
    fn maps_smtc_buttons_accurately() {
        use windows::Media::SystemMediaTransportControlsButton as Btn;
        assert_eq!(smtc_win::map_smtc_button(Btn::Play), Some(SmtcAction::Play));
        assert_eq!(
            smtc_win::map_smtc_button(Btn::Pause),
            Some(SmtcAction::Pause)
        );
        assert_eq!(smtc_win::map_smtc_button(Btn::Next), Some(SmtcAction::Next));
        assert_eq!(
            smtc_win::map_smtc_button(Btn::Previous),
            Some(SmtcAction::Prev)
        );
        assert_eq!(smtc_win::map_smtc_button(Btn::Stop), Some(SmtcAction::Stop));
        assert_eq!(smtc_win::map_smtc_button(Btn::Record), None);
    }
}
