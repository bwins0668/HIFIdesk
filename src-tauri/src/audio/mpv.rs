use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_double, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use libloading::Library;
use serde::Deserialize;
use tauri::Emitter;
use tracing::{debug, info, warn};

use crate::audio::channel_guard::{
    self, build_fold_down_fallback_disclosure, ChannelGuardDecision, MPV_AUDIO_CHANNELS_AUTO_SAFE,
};
use crate::audio::dac_caps::{self, DacCapabilities};
use crate::audio::dop_stream::{self, DopStreamServer};
use crate::audio::gapless_cue::{self, CueBoundaryDecision, GracefulStopState};
use crate::audio::idle_release::{
    classify_output_device_fallback, unix_now_ms, ClassifiedOutputFallback,
    IdleExclusiveReleaseController, DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS,
};
use crate::audio::os_guard::{self, PlaybackSleepGuard, ProAudioThreadController};
use crate::audio::queue_ops::{
    self, clear_played_before_active, deduplicate_queue_preserving_active,
    group_upcoming_by_clock_domain, promote_indices_play_next, remove_indices_batch,
    QueueBatchRemoveOutcome, QueueInsertOutcome, QueueRemoveOutcome,
};
use crate::audio::ram_buffer::{self, RamTrackCache};
use crate::audio::sacd_iso::{self, SacdLoopbackServer};
use crate::audio::session_store::{self, SavedPlaybackSession};
use crate::audio::taskbar_thumb::TaskbarThumbController;
use crate::audio::waveform::{build_dsd_audio_filter, normalize_dsd_output_mode};
use crate::audio::wireless_lookahead::WirelessLookaheadCache;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AppSettings, AudioDeviceInfo, AudioSignalPath, AuditionTrack, LocalTrack,
    PlaybackProgressEvent, PlaybackState,
};
use crate::system_integration::{SmtcController, SmtcMetadata, TrayController};

// ============================================================================
// libmpv C ABI Definitions (mpv/client.h v2)
// ============================================================================

#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEvent {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

/// Exact `struct mpv_event_end_file` layout in `mpv/client.h` v2 (32 bytes on 64-bit).
#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct MpvEventEndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<MpvEvent>() == 24);
    assert!(std::mem::align_of::<MpvEvent>() == 8);
    assert!(std::mem::size_of::<MpvEventEndFile>() == 32);
    assert!(std::mem::align_of::<MpvEventEndFile>() == 8);
};

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;

pub const MPV_FORMAT_NONE: c_int = 0;
pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_FLAG: c_int = 3;
pub const MPV_FORMAT_INT64: c_int = 4;
pub const MPV_FORMAT_DOUBLE: c_int = 5;

pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_STOP: c_int = 2;
pub const MPV_END_FILE_REASON_QUIT: c_int = 3;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;
pub const MPV_END_FILE_REASON_REDIRECT: c_int = 5;

type FnMpvCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnMpvInitialize = unsafe extern "C" fn(*mut MpvHandle) -> c_int;
type FnMpvTerminateDestroy = unsafe extern "C" fn(*mut MpvHandle);
type FnMpvSetOptionString =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnMpvSetPropertyString =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnMpvGetPropertyString = unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> *mut c_char;
type FnMpvFree = unsafe extern "C" fn(*mut c_void);
type FnMpvCommand = unsafe extern "C" fn(*mut MpvHandle, *const *const c_char) -> c_int;
type FnMpvCommandString = unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> c_int;
type FnMpvWaitEvent = unsafe extern "C" fn(*mut MpvHandle, c_double) -> *const MpvEvent;
type FnMpvRequestEvent = unsafe extern "C" fn(*mut MpvHandle, c_int, c_int) -> c_int;
type FnMpvObserveProperty =
    unsafe extern "C" fn(*mut MpvHandle, u64, *const c_char, c_int) -> c_int;

/// Dynamically loaded `libmpv-2.dll` function table.
/// Keeps the underlying `Library` alive for as long as any `MpvEngine` holds an `Arc<MpvLibrary>`.
pub struct MpvLibrary {
    _lib: Library,
    pub loaded_path: PathBuf,
    pub mpv_create: FnMpvCreate,
    pub mpv_initialize: FnMpvInitialize,
    pub mpv_terminate_destroy: FnMpvTerminateDestroy,
    pub mpv_set_option_string: FnMpvSetOptionString,
    pub mpv_set_property_string: FnMpvSetPropertyString,
    pub mpv_get_property_string: FnMpvGetPropertyString,
    pub mpv_free: FnMpvFree,
    pub mpv_command: FnMpvCommand,
    pub mpv_command_string: FnMpvCommandString,
    pub mpv_wait_event: FnMpvWaitEvent,
    pub mpv_request_event: FnMpvRequestEvent,
    pub mpv_observe_property: FnMpvObserveProperty,
}

unsafe impl Send for MpvLibrary {}
unsafe impl Sync for MpvLibrary {}

impl MpvLibrary {
    /// Discover and dynamically load `libmpv-2.dll` using the search order:
    /// 1. Executable directory (`<exe_dir>/libmpv-2.dll`)
    /// 2. `resources/libmpv-2.dll` (next to exe, `CARGO_MANIFEST_DIR/resources`, or CWD)
    /// 3. `%LOCALAPPDATA%\HiResDesk\runtime\libmpv-2.dll` (and versioned runtime subfolders)
    /// 4. System PATH (`libmpv-2.dll`)
    pub fn load() -> AppResult<Arc<Self>> {
        let mut errors: Vec<String> = Vec::new();
        for candidate in candidate_libmpv_paths() {
            let is_bare_name = candidate.components().count() == 1;
            if !is_bare_name && !candidate.is_file() {
                continue;
            }
            match Self::load_from_path(&candidate) {
                Ok(lib) => {
                    info!("Loaded libmpv-2.dll from {}", lib.loaded_path.display());
                    return Ok(Arc::new(lib));
                }
                Err(err) => {
                    errors.push(format!("{}: {}", candidate.display(), err));
                }
            }
        }

        Err(AppError::AudioEngineUnavailable(format!(
            "Could not load libmpv-2.dll. Details: {}",
            if errors.is_empty() {
                "DLL not found in exe dir, resources/, %LOCALAPPDATA%\\HiResDesk\\runtime\\, or PATH".to_string()
            } else {
                errors.join(" | ")
            }
        )))
    }

    pub fn load_from_path(path: &Path) -> AppResult<Self> {
        unsafe {
            let lib = Library::new(path).map_err(|e| {
                AppError::AudioEngineUnavailable(format!(
                    "Failed to open '{}': {}",
                    path.display(),
                    e
                ))
            })?;

            macro_rules! load_sym {
                ($name:literal, $ty:ty) => {{
                    let sym: libloading::Symbol<$ty> = lib.get($name).map_err(|e| {
                        AppError::AudioEngineUnavailable(format!(
                            "Missing symbol {:?} in '{}': {}",
                            std::str::from_utf8($name).unwrap_or("?"),
                            path.display(),
                            e
                        ))
                    })?;
                    *sym
                }};
            }

            let mpv_create = load_sym!(b"mpv_create\0", FnMpvCreate);
            let mpv_initialize = load_sym!(b"mpv_initialize\0", FnMpvInitialize);
            let mpv_terminate_destroy =
                load_sym!(b"mpv_terminate_destroy\0", FnMpvTerminateDestroy);
            let mpv_set_option_string =
                load_sym!(b"mpv_set_option_string\0", FnMpvSetOptionString);
            let mpv_set_property_string =
                load_sym!(b"mpv_set_property_string\0", FnMpvSetPropertyString);
            let mpv_get_property_string =
                load_sym!(b"mpv_get_property_string\0", FnMpvGetPropertyString);
            let mpv_free = load_sym!(b"mpv_free\0", FnMpvFree);
            let mpv_command = load_sym!(b"mpv_command\0", FnMpvCommand);
            let mpv_command_string = load_sym!(b"mpv_command_string\0", FnMpvCommandString);
            let mpv_wait_event = load_sym!(b"mpv_wait_event\0", FnMpvWaitEvent);
            let mpv_request_event = load_sym!(b"mpv_request_event\0", FnMpvRequestEvent);
            let mpv_observe_property =
                load_sym!(b"mpv_observe_property\0", FnMpvObserveProperty);

            Ok(Self {
                _lib: lib,
                loaded_path: path.to_path_buf(),
                mpv_create,
                mpv_initialize,
                mpv_terminate_destroy,
                mpv_set_option_string,
                mpv_set_property_string,
                mpv_get_property_string,
                mpv_free,
                mpv_command,
                mpv_command_string,
                mpv_wait_event,
                mpv_request_event,
                mpv_observe_property,
            })
        }
    }
}

/// Build the ordered list of `libmpv-2.dll` candidate locations.
pub fn candidate_libmpv_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let dll_name = if cfg!(target_os = "windows") {
        "libmpv-2.dll"
    } else if cfg!(target_os = "macos") {
        "libmpv.2.dylib"
    } else {
        "libmpv.so.2"
    };

    // 1. Executable directory + exe/resources
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            paths.push(exe_dir.join(dll_name));
            paths.push(exe_dir.join("resources").join(dll_name));
            if let Some(parent) = exe_dir.parent() {
                paths.push(parent.join("resources").join(dll_name));
            }
        }
    }

    // 2. Project / CWD resources/libmpv-2.dll (supports dev mode and `cargo test`)
    let manifest_res = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join(dll_name);
    paths.push(manifest_res);

    if let Ok(cwd) = std::env::current_dir() {
        paths.push(cwd.join("resources").join(dll_name));
        paths.push(cwd.join("src-tauri").join("resources").join(dll_name));
    }

    // 3. %LOCALAPPDATA%\HiResDesk\runtime\libmpv-2.dll (plus versioned runtime subdirs)
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let runtime_dir = PathBuf::from(local_app_data)
            .join("HiResDesk")
            .join("runtime");
        paths.push(runtime_dir.join(dll_name));
        paths.push(runtime_dir.join("resources").join(dll_name));
        if let Ok(entries) = std::fs::read_dir(&runtime_dir) {
            let mut subdirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|ent| ent.path()))
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort_by(|a, b| b.cmp(a));
            for sub in subdirs {
                paths.push(sub.join(dll_name));
                paths.push(sub.join("resources").join(dll_name));
            }
        }
    }

    // 4. System PATH fallback
    paths.push(PathBuf::from(dll_name));

    let mut deduped = Vec::with_capacity(paths.len());
    for p in paths {
        if !deduped.contains(&p) {
            deduped.push(p);
        }
    }
    deduped
}

// ============================================================================
// Low-level Safe Wrapper Around `MpvHandle`
// ============================================================================

pub const DEFAULT_BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const DEFAULT_LOCAL_USER_AGENT: &str = "libmpv";

/// Format HTTP headers into mpv's `http-header-fields` string-list syntax.
/// Strips CR/LF/NUL characters and uses mpv's `%<byte_len>%<value>` quoting whenever any
/// header contains a comma so values like cookies or Accept headers never get split.
pub fn format_mpv_http_header_fields(headers: &[(String, String)]) -> String {
    let cleaned: Vec<String> = headers
        .iter()
        .filter_map(|(k, v)| {
            let key = k.replace(['\r', '\n', '\0'], "").trim().to_string();
            let val = v.replace(['\r', '\n', '\0'], "").trim().to_string();
            if key.is_empty() || val.is_empty() {
                None
            } else {
                Some(format!("{key}: {val}"))
            }
        })
        .collect();

    if cleaned.is_empty() {
        return String::new();
    }

    let has_special = cleaned
        .iter()
        .any(|item| item.contains(',') || item.contains('%'));
    if !has_special {
        return cleaned.join(",");
    }

    cleaned
        .iter()
        .map(|item| format!("%{}%{}", item.len(), item))
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug, Clone)]
pub enum MpvEventKind {
    Shutdown,
    StartFile,
    FileLoaded,
    PlaybackRestart,
    EndFile { reason: c_int, error: c_int },
    PropertyChange { userdata: u64 },
}

#[derive(Debug, Deserialize)]
struct MpvRawAudioDevice {
    name: String,
    #[serde(default)]
    description: String,
}

pub struct MpvEngine {
    lib: Arc<MpvLibrary>,
    handle: *mut MpvHandle,
}

unsafe impl Send for MpvEngine {}

impl MpvEngine {
    pub fn new(wasapi_exclusive: bool, audio_device: Option<&str>) -> AppResult<Self> {
        Self::new_audiophile(wasapi_exclusive, false, audio_device, 150)
    }

    pub fn new_audiophile(
        wasapi_exclusive: bool,
        bit_perfect_mode: bool,
        audio_device: Option<&str>,
        dac_lock_delay_ms: u32,
    ) -> AppResult<Self> {
        let lib = MpvLibrary::load()?;
        Self::with_library_audiophile(
            lib,
            wasapi_exclusive,
            bit_perfect_mode,
            audio_device,
            dac_lock_delay_ms,
        )
    }

    pub fn with_library(
        lib: Arc<MpvLibrary>,
        wasapi_exclusive: bool,
        audio_device: Option<&str>,
    ) -> AppResult<Self> {
        Self::with_library_audiophile(lib, wasapi_exclusive, false, audio_device, 150)
    }

    pub fn with_library_audiophile(
        lib: Arc<MpvLibrary>,
        wasapi_exclusive: bool,
        bit_perfect_mode: bool,
        audio_device: Option<&str>,
        dac_lock_delay_ms: u32,
    ) -> AppResult<Self> {
        let handle = unsafe { (lib.mpv_create)() };
        if handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "mpv_create() returned null handle".to_string(),
            ));
        }

        let engine = Self { lib, handle };

        // Purest reference-grade audiophile playback options (must be set before mpv_initialize)
        let _ = engine.set_option_string("vid", "no");
        let _ = engine.set_option_string("video", "no");
        let _ = engine.set_option_string("audio-display", "no");
        let _ = engine.set_option_string("replaygain", "no");
        let _ = engine.set_option_string("audio-normalize-downmix", "no");
        let _ = engine.set_option_string("ad-lavc-downmix", "no");
        let _ = engine.set_option_string("audio-pitch-correction", "no");
        let _ = engine.set_option_string("audio-samplerate", "0");
        let _ = engine.set_option_string("audio-format", "no");
        let _ = engine.set_option_string("audio-channels", "auto-safe");
        let _ = engine.set_option_string(
            "gapless-audio",
            if wasapi_exclusive || bit_perfect_mode {
                "weak"
            } else {
                "yes"
            },
        );
        let wait_open = format!(
            "{:.3}",
            clamp_dac_lock_delay_ms(dac_lock_delay_ms) as f64 / 1000.0
        );
        let _ = engine.set_option_string("audio-wait-open", &wait_open);
        let _ = engine.set_option_string("keep-open", "no");
        let _ = engine.set_option_string("idle", "yes");
        let _ = engine.set_option_string("terminal", "no");
        let _ = engine.set_option_string("msg-level", "all=warn");
        let _ = engine.set_option_string("demuxer-max-bytes", "64MiB");
        let _ = engine.set_option_string("network-timeout", "15");
        let _ = engine.set_option_string("volume-max", "100");

        #[cfg(target_os = "windows")]
        {
            let _ = engine.set_option_string("ao", "wasapi");
            let _ = engine.set_option_string(
                "audio-exclusive",
                if wasapi_exclusive { "yes" } else { "no" },
            );
            let dev = audio_device
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .unwrap_or("auto");
            let _ = engine.set_option_string("audio-device", dev);
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = wasapi_exclusive;
            if let Some(dev) = audio_device.map(str::trim).filter(|d| !d.is_empty()) {
                let _ = engine.set_option_string("audio-device", dev);
            }
        }

        let rc = unsafe { (engine.lib.mpv_initialize)(engine.handle) };
        if rc < 0 {
            return Err(AppError::AudioEngineUnavailable(format!(
                "mpv_initialize() failed with error code {}",
                rc
            )));
        }

        let _ = engine.request_event(MPV_EVENT_START_FILE, true);
        let _ = engine.request_event(MPV_EVENT_END_FILE, true);
        let _ = engine.request_event(MPV_EVENT_FILE_LOADED, true);
        let _ = engine.request_event(MPV_EVENT_PLAYBACK_RESTART, true);
        let _ = engine.observe_property(1, "pause", MPV_FORMAT_FLAG);
        let _ = engine.observe_property(2, "audio-params/samplerate", MPV_FORMAT_INT64);
        let _ = engine.observe_property(3, "audio-codec-name", MPV_FORMAT_STRING);
        let _ = engine.observe_property(4, "audio-out-params/samplerate", MPV_FORMAT_INT64);
        let _ = engine.observe_property(5, "audio-out-params/format", MPV_FORMAT_STRING);

        Ok(engine)
    }

    pub fn loaded_dll_path(&self) -> &Path {
        &self.lib.loaded_path
    }

    pub fn set_option_string(&self, name: &str, value: &str) -> AppResult<()> {
        if self.handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "MpvHandle is null".to_string(),
            ));
        }
        let c_name = sanitize_cstring(name);
        let c_val = sanitize_cstring(value);
        let rc = unsafe {
            (self.lib.mpv_set_option_string)(self.handle, c_name.as_ptr(), c_val.as_ptr())
        };
        check_mpv_rc(rc, &format!("mpv_set_option_string({}={})", name, value))
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> AppResult<()> {
        if self.handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "MpvHandle is null".to_string(),
            ));
        }
        let c_name = sanitize_cstring(name);
        let c_val = sanitize_cstring(value);
        let rc = unsafe {
            (self.lib.mpv_set_property_string)(self.handle, c_name.as_ptr(), c_val.as_ptr())
        };
        check_mpv_rc(rc, &format!("mpv_set_property_string({}={})", name, value))
    }

    pub fn get_property_string(&self, name: &str) -> Option<String> {
        if self.handle.is_null() {
            return None;
        }
        let c_name = sanitize_cstring(name);
        let raw = unsafe { (self.lib.mpv_get_property_string)(self.handle, c_name.as_ptr()) };
        if raw.is_null() {
            return None;
        }
        // RAII guard ensures `mpv_free` runs on every return or unwind path.
        let guard = MpvStringGuard {
            lib: &self.lib,
            ptr: raw,
        };
        let s = unsafe { CStr::from_ptr(guard.ptr).to_string_lossy().into_owned() };
        Some(s)
    }

    pub fn get_property_f64(&self, name: &str) -> Option<f64> {
        self.get_property_string(name)?.trim().parse::<f64>().ok()
    }

    pub fn get_property_u32(&self, name: &str) -> Option<u32> {
        self.get_property_string(name)?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v.max(0.0).round() as u32)
    }

    pub fn get_property_u16(&self, name: &str) -> Option<u16> {
        self.get_property_u32(name).map(|v| v.min(u16::MAX as u32) as u16)
    }

    pub fn get_property_bool(&self, name: &str) -> Option<bool> {
        match self.get_property_string(name)?.trim() {
            "yes" | "true" | "1" => Some(true),
            "no" | "false" | "0" => Some(false),
            _ => None,
        }
    }

    pub fn command(&self, args: &[&str]) -> AppResult<()> {
        if self.handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "MpvHandle is null".to_string(),
            ));
        }
        let cstrings: Vec<CString> = args.iter().map(|s| sanitize_cstring(s)).collect();
        let mut ptrs: Vec<*const c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        let rc = unsafe { (self.lib.mpv_command)(self.handle, ptrs.as_ptr()) };
        check_mpv_rc(rc, &format!("mpv_command({:?})", args))
    }

    pub fn command_string(&self, cmd: &str) -> AppResult<()> {
        if self.handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "MpvHandle is null".to_string(),
            ));
        }
        let c_cmd = sanitize_cstring(cmd);
        let rc = unsafe { (self.lib.mpv_command_string)(self.handle, c_cmd.as_ptr()) };
        check_mpv_rc(rc, &format!("mpv_command_string({})", cmd))
    }

    pub fn request_event(&self, event_id: c_int, enable: bool) -> AppResult<()> {
        if self.handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "MpvHandle is null".to_string(),
            ));
        }
        let rc = unsafe {
            (self.lib.mpv_request_event)(self.handle, event_id, if enable { 1 } else { 0 })
        };
        check_mpv_rc(rc, &format!("mpv_request_event({})", event_id))
    }

    pub fn observe_property(&self, userdata: u64, name: &str, format: c_int) -> AppResult<()> {
        if self.handle.is_null() {
            return Err(AppError::AudioEngineUnavailable(
                "MpvHandle is null".to_string(),
            ));
        }
        let c_name = sanitize_cstring(name);
        let rc = unsafe {
            (self.lib.mpv_observe_property)(self.handle, userdata, c_name.as_ptr(), format)
        };
        check_mpv_rc(rc, &format!("mpv_observe_property({})", name))
    }

    /// Non-blocking drain of all pending mpv events.
    pub fn drain_events(&self) -> Vec<MpvEventKind> {
        let mut out = Vec::new();
        if self.handle.is_null() {
            return out;
        }
        for _ in 0..256 {
            let ev_ptr = unsafe { (self.lib.mpv_wait_event)(self.handle, 0.0) };
            if ev_ptr.is_null() {
                break;
            }
            let ev = unsafe { std::ptr::read_unaligned(ev_ptr) };
            match ev.event_id {
                MPV_EVENT_NONE => break,
                MPV_EVENT_SHUTDOWN => {
                    out.push(MpvEventKind::Shutdown);
                    break;
                }
                MPV_EVENT_START_FILE => out.push(MpvEventKind::StartFile),
                MPV_EVENT_FILE_LOADED => out.push(MpvEventKind::FileLoaded),
                MPV_EVENT_PLAYBACK_RESTART => out.push(MpvEventKind::PlaybackRestart),
                MPV_EVENT_END_FILE => {
                    let (reason, error) = if !ev.data.is_null() {
                        let end = unsafe {
                            std::ptr::read_unaligned(ev.data as *const MpvEventEndFile)
                        };
                        (end.reason, end.error)
                    } else {
                        (MPV_END_FILE_REASON_STOP, ev.error)
                    };
                    out.push(MpvEventKind::EndFile { reason, error });
                }
                MPV_EVENT_PROPERTY_CHANGE => {
                    out.push(MpvEventKind::PropertyChange {
                        userdata: ev.reply_userdata,
                    });
                }
                _ => {}
            }
        }
        out
    }

    /// Enumerate available Windows/WASAPI audio output devices via mpv's `audio-device-list` JSON property.
    pub fn list_audio_devices(&self) -> AppResult<Vec<AudioDeviceInfo>> {
        let raw_json = self
            .get_property_string("audio-device-list")
            .unwrap_or_else(|| "[]".to_string());
        let parsed: Vec<MpvRawAudioDevice> = serde_json::from_str(&raw_json).map_err(|e| {
            AppError::Parse(format!(
                "Failed to parse mpv audio-device-list JSON: {} (raw={})",
                e, raw_json
            ))
        })?;

        let has_wasapi = parsed.iter().any(|d| d.name.starts_with("wasapi/"));
        let mut devices: Vec<AudioDeviceInfo> = parsed
            .into_iter()
            .filter(|d| {
                #[cfg(target_os = "windows")]
                {
                    if has_wasapi {
                        d.name == "auto" || d.name.starts_with("wasapi/")
                    } else {
                        true
                    }
                }
                #[cfg(not(target_os = "windows"))]
                {
                    let _ = (d, has_wasapi);
                    true
                }
            })
            .map(|d| {
                let display = if d.description.trim().is_empty() {
                    d.name.clone()
                } else {
                    d.description
                };
                let is_usb_dac = is_likely_usb_dac(&d.name, &display);
                AudioDeviceInfo {
                    is_default: d.name == "auto",
                    id: d.name,
                    name: display,
                    is_usb_dac,
                }
            })
            .collect();

        if devices.is_empty() {
            devices.push(AudioDeviceInfo {
                id: "auto".to_string(),
                name: "Autoselect device".to_string(),
                is_default: true,
                is_usb_dac: false,
            });
        }

        Ok(devices)
    }

    /// Load a local audio file, resetting any network-stream headers/UA left over from online playback.
    pub fn load_target(&self, target: &str, start_secs: Option<f64>) -> AppResult<()> {
        self.load_target_with_pause(target, start_secs, false)
    }

    /// Load a local audio file or localhost lossless loopback stream with explicit initial pause state.
    pub fn load_target_with_pause(
        &self,
        target: &str,
        start_secs: Option<f64>,
        start_paused: bool,
    ) -> AppResult<()> {
        let _ = self.set_property_string("http-header-fields", "");
        let _ = self.set_property_string("referrer", "");
        let _ = self.set_property_string("user-agent", DEFAULT_LOCAL_USER_AGENT);

        let is_http = is_http_media_url(target);
        if is_http {
            // Enable deep lock-free demuxer readahead for localhost loopback (optical CD-DA /
            // RAM / DoP / SACD) and LAN wireless DAP HTTP 206 Range streams so drive spin-up,
            // Wi-Fi jitter, or seek latency never underruns WASAPI Exclusive output.
            let _ = self.set_property_string("cache", "yes");
            let _ = self.set_property_string("cache-secs", "120");
            let _ = self.set_property_string("demuxer-readahead-secs", "60");
            let _ = self.set_property_string("demuxer-max-bytes", "128MiB");
            let _ = self.set_property_string("demuxer-max-back-bytes", "32MiB");
            let _ = self.set_property_string("force-seekable", "yes");
        } else {
            let _ = self.set_property_string("cache", "auto");
            let _ = self.set_property_string("demuxer-readahead-secs", "5");
            let _ = self.set_property_string("force-seekable", "no");
            let _ = self.set_property_string("demuxer-max-bytes", "64MiB");
            let _ = self.set_property_string("demuxer-max-back-bytes", "16MiB");
        }

        if let Some(start) = start_secs.filter(|&s| s.is_finite() && s > 0.000_5) {
            let start_str = format!("{:.6}", start);
            let _ = self.set_property_string("start", &start_str);
        } else {
            let _ = self.set_property_string("start", "none");
        }
        self.set_property_string("pause", if start_paused { "yes" } else { "no" })?;
        self.command(&["loadfile", target, "replace"])
    }

    /// Stage the next track inside libmpv's internal playlist for 0-sample-gap continuous playback
    /// without releasing or re-locking the WASAPI Exclusive DAC clock.
    pub fn append_target(&self, target: &str) -> AppResult<()> {
        let _ = self.set_property_string("start", "none");
        self.command(&["loadfile", target, "append"])
    }

    /// Remove all queued lookahead entries from libmpv's internal playlist without interrupting the
    /// currently playing track.
    pub fn clear_appended_playlist(&self) -> AppResult<()> {
        self.command(&["playlist-clear"])
    }

    /// Load an HTTP/HTTPS audio stream (Baidu cloud lossless direct link or site audition stream)
    /// with custom User-Agent, HTTP headers (`Referer`, `Cookie`, etc.), and Hi-Res streaming cache.
    pub fn load_stream(
        &self,
        url: &str,
        user_agent: Option<&str>,
        headers: &[(String, String)],
        start_secs: Option<f64>,
    ) -> AppResult<()> {
        let ua = user_agent
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_BROWSER_USER_AGENT);
        let _ = self.set_property_string("user-agent", ua);

        // Clear standalone `referrer` so `http-header-fields` is the single source of truth.
        let _ = self.set_property_string("referrer", "");
        let _ = self.set_property_string("http-header-fields", "");

        let clean_headers: Vec<(String, String)> = headers
            .iter()
            .filter_map(|(k, v)| {
                let key = k.replace(['\r', '\n', '\0'], "").trim().to_string();
                let val = v.replace(['\r', '\n', '\0'], "").trim().to_string();
                if key.is_empty() || val.is_empty() {
                    None
                } else {
                    Some((key, val))
                }
            })
            .collect();

        if !clean_headers.is_empty() {
            // Prefer `change-list http-header-fields append` (exact item semantics, zero comma issues);
            // fall back to formatted string-list property if unavailable.
            let mut appended_all = self
                .command(&["change-list", "http-header-fields", "clr", ""])
                .is_ok();
            if appended_all {
                for (k, v) in &clean_headers {
                    let field = format!("{k}: {v}");
                    if self
                        .command(&["change-list", "http-header-fields", "append", &field])
                        .is_err()
                    {
                        appended_all = false;
                        break;
                    }
                }
            }
            if !appended_all {
                let formatted = format_mpv_http_header_fields(&clean_headers);
                let _ = self.set_property_string("http-header-fields", &formatted);
            }
        }

        // Enable large lossless streaming cache & seekability for FLAC/WAV/DSF over HTTP.
        let _ = self.set_property_string("cache", "yes");
        let _ = self.set_property_string("demuxer-max-bytes", "128MiB");
        let _ = self.set_property_string("demuxer-max-back-bytes", "32MiB");
        let _ = self.set_property_string("force-seekable", "yes");
        let _ = self.set_property_string("network-timeout", "30");

        if let Some(start) = start_secs.filter(|&s| s.is_finite() && s > 0.000_5) {
            let start_str = format!("{:.6}", start);
            let _ = self.set_property_string("start", &start_str);
        } else {
            let _ = self.set_property_string("start", "none");
        }
        self.set_property_string("pause", "no")?;
        self.command(&["loadfile", url, "replace"])
    }

    pub fn seek_absolute(&self, target_secs: f64) -> AppResult<()> {
        let safe_target = if target_secs.is_finite() {
            target_secs.max(0.0)
        } else {
            0.0
        };
        let pos = format!("{:.6}", safe_target);
        self.command(&["seek", &pos, "absolute+exact"])
            .or_else(|_| self.command(&["seek", &pos, "absolute"]))
    }

    pub fn set_paused(&self, paused: bool) -> AppResult<()> {
        self.set_property_string("pause", if paused { "yes" } else { "no" })
    }

    pub fn stop(&self) -> AppResult<()> {
        self.command(&["stop"])
    }

    pub fn set_volume(&self, volume: f64) -> AppResult<()> {
        let clamped = volume.clamp(0.0, 100.0);
        self.set_property_string("volume", &format!("{:.1}", clamped))
    }

    pub fn set_muted(&self, muted: bool) -> AppResult<()> {
        self.set_property_string("mute", if muted { "yes" } else { "no" })
    }

    pub fn set_wasapi_exclusive(&self, enabled: bool) -> AppResult<()> {
        let val = if enabled { "yes" } else { "no" };
        self.set_property_string("audio-exclusive", val)?;
        let _ = self.command(&["ao-reload"]);
        Ok(())
    }

    pub fn set_audio_device(&self, device_id: &str) -> AppResult<()> {
        let dev = if device_id.trim().is_empty() {
            "auto"
        } else {
            device_id.trim()
        };
        self.set_property_string("audio-device", dev)?;
        let _ = self.command(&["ao-reload"]);
        Ok(())
    }

    pub fn set_gapless_mode(&self, weak: bool) -> AppResult<()> {
        self.set_property_string("gapless-audio", if weak { "weak" } else { "yes" })
    }

    pub fn set_dac_lock_delay_ms(&self, delay_ms: u32) -> AppResult<()> {
        let wait_open = format!("{:.3}", clamp_dac_lock_delay_ms(delay_ms) as f64 / 1000.0);
        self.set_property_string("audio-wait-open", &wait_open)
    }

    /// Configure the `af` audio filter graph:
    /// - PCM tracks: explicitly clear `af` so ZERO DSP/resampling filters touch PCM samples.
    /// - 1-bit DSD tracks (`.dsf`/`.dff`): respects `dsd_output_mode` (`"native"` clears `af`
    ///   for direct DSD / DoP passthrough; `"pcm"` prefers SoX 28-bit linear-phase resampler
    ///   to `88.2 / 176.4 / 352.8 kHz`, falling back to standard `aresample` or empty `af`).
    pub fn configure_audio_filters(
        &self,
        is_dsd: bool,
        dsd_output_mode: &str,
        dsd_target_sample_rate: u32,
        dsd_fallback_tier: u8,
    ) -> (String, u8) {
        if !is_dsd {
            let _ = self.set_property_string("af", "");
            return ("0.0 dB 源码直通".to_string(), 0);
        }

        let mode = normalize_dsd_output_mode(dsd_output_mode);
        if mode == "native" {
            let filter = build_dsd_audio_filter(mode, dsd_target_sample_rate, false);
            let _ = self.set_property_string("af", &filter);
            return ("DSD 源码直通".to_string(), 2);
        }

        let target_sr = normalize_dsd_target_sample_rate(dsd_target_sample_rate);
        let khz = format_sample_rate_khz(target_sr);

        if dsd_fallback_tier == 0 {
            let soxr = build_dsd_audio_filter(mode, target_sr, true);
            if self.set_property_string("af", &soxr).is_ok() {
                return (format!("DSD 转 PCM {khz} (28-bit 线性相位)"), 0);
            }
        }

        if dsd_fallback_tier <= 1 {
            let swr = build_dsd_audio_filter(mode, target_sr, false);
            if self.set_property_string("af", &swr).is_ok() {
                return (format!("DSD 转 PCM {khz}"), 1);
            }
        }

        let _ = self.set_property_string("af", "");
        ("DSD 转 PCM".to_string(), 2)
    }
}

impl Drop for MpvEngine {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.lib.mpv_terminate_destroy)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

/// RAII guard guaranteeing `mpv_free` runs on every return or unwind path for strings
/// allocated by `mpv_get_property_string`.
struct MpvStringGuard<'a> {
    lib: &'a MpvLibrary,
    ptr: *mut c_char,
}

impl<'a> Drop for MpvStringGuard<'a> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let raw = self.ptr;
            self.ptr = std::ptr::null_mut();
            // SAFETY: `raw` was returned by `mpv_get_property_string` from `self.lib`.
            unsafe {
                (self.lib.mpv_free)(raw.cast::<c_void>());
            }
        }
    }
}

/// Sanitize any Rust `&str` into a valid `CString` for `libmpv` FFI without `.unwrap()` or panics.
/// Fast-paths `CString::new(s)` and strips interior NUL (`\0`) bytes cleanly on fallback.
pub(crate) fn sanitize_cstring(s: &str) -> CString {
    if let Ok(cs) = CString::new(s) {
        return cs;
    }
    let mut cleaned: Vec<u8> = s.as_bytes().iter().copied().filter(|&b| b != 0).collect();
    cleaned.push(0);
    CString::from_vec_with_nul(cleaned).unwrap_or_default()
}

fn check_mpv_rc(rc: c_int, context: &str) -> AppResult<()> {
    if rc >= 0 {
        Ok(())
    } else {
        Err(AppError::Internal(format!(
            "{} failed with mpv error code {}",
            context, rc
        )))
    }
}

// ============================================================================
// High-level `AudioService` (Playback Queue, CUE Offset Math, Polling & Events)
// ============================================================================

type StateEmitter = Arc<dyn Fn(PlaybackState) + Send + Sync>;
type ProgressEmitter = Arc<dyn Fn(PlaybackProgressEvent) + Send + Sync>;
type ErrorEmitter = Arc<dyn Fn(String) + Send + Sync>;

/// Lazy file materializer invoked when playing or prefetching a non-local track
/// (e.g. a `dap::*` track stored on a portable DAP via WPD/MTP).
pub type TrackMaterializer = Arc<dyn Fn(&LocalTrack) -> AppResult<PathBuf> + Send + Sync>;

/// Priority-aware background next-track prefetcher receiving `(next_track, current_pos_secs, current_dur_secs)`.
/// Returns `Ok(None)` when deferred by the DAP I/O scheduler (e.g. foreground waiter active or `>80 MiB` DSD < 55%).
pub type TrackPrefetcher =
    Arc<dyn Fn(&LocalTrack, f64, f64) -> AppResult<Option<PathBuf>> + Send + Sync>;

pub fn clamp_dac_lock_delay_ms(delay_ms: u32) -> u32 {
    delay_ms.min(2000)
}

pub fn normalize_dsd_target_sample_rate(rate: u32) -> u32 {
    match rate {
        r if r >= 300_000 => 352_800,
        r if r >= 120_000 => 176_400,
        r if r > 0 => 88_200,
        _ => 176_400,
    }
}

/// Classify whether a WASAPI/audio output endpoint is likely an external Hi-Fi USB DAC,
/// while excluding onboard codecs, GPU HDMI/DisplayPort audio, and virtual audio cables.
pub fn is_likely_usb_dac(device_id: &str, description: &str) -> bool {
    let id_trim = device_id.trim();
    if id_trim.is_empty() || id_trim.eq_ignore_ascii_case("auto") {
        return false;
    }
    let haystack = format!("{} {}", id_trim, description).to_ascii_lowercase();

    const EXCLUDE_MARKERS: &[&str] = &[
        "realtek",
        "steam streaming",
        "nvidia",
        "amd high definition",
        "vb-audio",
        "virtual",
        "intel(r) display",
    ];
    if EXCLUDE_MARKERS.iter().any(|m| haystack.contains(m)) {
        return false;
    }

    const SUBSTRING_DAC_MARKERS: &[&str] = &[
        "usb",
        "fiio",
        "xmos",
        "amanero",
        "chord",
        "topping",
        "smsl",
        "s.m.s.l",
        "shanling",
        "hiby",
        "walkman",
        "astell",
        "questyle",
        "cayin",
        "moondrop",
        "lotoo",
        "benchmark",
        "schiit",
        "denafrips",
        "holo",
        "ifiaudio",
    ];
    if SUBSTRING_DAC_MARKERS.iter().any(|m| haystack.contains(m)) {
        return true;
    }

    const TOKEN_DAC_MARKERS: &[&str] = &["dac", "ifi", "rme"];
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| TOKEN_DAC_MARKERS.contains(&tok))
}

fn looks_like_raw_device_guid(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("wasapi/{") || (t.contains('{') && t.contains('}') && t.contains('-'))
}

/// Resolve a user-friendly output device label from live devices -> saved device name -> `"系统默认"`.
/// Never returns raw WASAPI GUID strings like `wasapi/{0895ce88-...}`.
pub fn resolve_friendly_device_name(
    device_id: &str,
    live_devices: &[AudioDeviceInfo],
    saved_name: Option<&str>,
) -> String {
    let trimmed = device_id.trim();
    if trimmed.is_empty() || trimmed == "auto" {
        return "系统默认".to_string();
    }
    if let Some(dev) = live_devices.iter().find(|d| d.id == trimmed) {
        let candidate = dev.name.trim();
        if !candidate.is_empty() && !looks_like_raw_device_guid(candidate) {
            return candidate.to_string();
        }
    }
    if let Some(saved) = saved_name.map(str::trim).filter(|s| !s.is_empty()) {
        if !looks_like_raw_device_guid(saved) {
            return saved.to_string();
        }
    }
    if !looks_like_raw_device_guid(trimmed) && !trimmed.starts_with("wasapi/") {
        return trimmed.to_string();
    }
    "系统默认".to_string()
}

fn is_dsd_format_or_path(format: &str, path: &str) -> bool {
    let upper = format.trim().to_ascii_uppercase();
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" || upper.starts_with("SACD") {
        return true;
    }
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
        .unwrap_or(false)
}

fn is_sacd_iso_track(track: &LocalTrack) -> bool {
    sacd_iso::parse_sacd_track_uri(track.cue_path.as_deref()).is_some()
}

fn is_real_cue_track(track: &LocalTrack) -> bool {
    track.cue_path.is_some() && !is_sacd_iso_track(track)
}

fn is_in_memory_queue_track_id(track_id: &str) -> bool {
    track_id.starts_with("dap::") || track_id.starts_with("optical::")
}

fn is_http_media_url(path: &str) -> bool {
    let trimmed = path.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

fn is_wireless_dap_stream_track(track: &LocalTrack) -> bool {
    track.id.starts_with("dap::") && is_http_media_url(&track.file_path)
}

fn is_optical_cdda_track(track: &LocalTrack) -> bool {
    track.id.starts_with("optical::") && track.format.eq_ignore_ascii_case("CD-DA")
}

fn is_optical_loopback_url(path: &str) -> bool {
    let trimmed = path.trim();
    (trimmed.starts_with("http://127.0.0.1:") || trimmed.starts_with("http://localhost:"))
        && trimmed.contains("/optical/")
}

fn is_local_loopback_url(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://127.0.0.1/")
        || lower.starts_with("http://localhost:")
        || lower.starts_with("http://localhost/")
        || lower.starts_with("http://[::1]:")
        || lower.starts_with("http://[::1]/")
}

fn is_wireless_remote_http_url(path: &str) -> bool {
    is_http_media_url(path) && !is_local_loopback_url(path) && !is_optical_loopback_url(path)
}

fn format_sample_rate_khz(sr: u32) -> String {
    if sr % 1000 == 0 {
        format!("{}kHz", sr / 1000)
    } else {
        format!("{:.1}kHz", sr as f64 / 1000.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SignalPathInput<'a> {
    pub active: bool,
    pub is_dsd: bool,
    pub source_codec: &'a str,
    pub source_sample_rate: u32,
    pub source_bit_depth: u16,
    pub source_channels: u16,
    pub source_bitrate_kbps: u32,
    pub decoder_name: &'a str,
    pub dsp_state: &'a str,
    pub bit_perfect_active: bool,
    pub exclusive_active: bool,
    pub output_device_id: &'a str,
    pub output_device_name: &'a str,
    pub output_sample_rate: u32,
    pub output_format_raw: &'a str,
    pub output_channels: u16,
}

fn is_zero_dsp_bypass(is_dsd: bool, dsp_state: &str) -> bool {
    let trimmed = dsp_state.trim();
    let has_processing_marker = trimmed.contains("折算")
        || trimmed.contains("折混")
        || trimmed.contains("软件音量")
        || trimmed.contains("静音")
        || trimmed.contains("时钟适配")
        || trimmed.contains("适配")
        || trimmed.contains("重采样")
        || trimmed.contains("转 PCM")
        || trimmed.contains("DSD -> PCM")
        || trimmed.contains("aresample")
        || trimmed.contains("lavfi");
    if has_processing_marker {
        return false;
    }
    if is_dsd {
        trimmed.contains("DoP v1.1")
    } else {
        trimmed.is_empty()
            || trimmed.contains("0.0 dB")
            || trimmed.contains("源码直通")
            || trimmed.contains("Bypass")
    }
}

/// Pure audiophile signal-path telemetry builder separating true Source specs from real
/// WASAPI/DAC output parameters while enforcing Redline #1 (Bit-Perfect Honesty).
pub fn build_audio_signal_path(input: &SignalPathInput<'_>) -> AudioSignalPath {
    if !input.active {
        let dsp_state = if !input.dsp_state.trim().is_empty() {
            input.dsp_state.trim().to_string()
        } else if input.bit_perfect_active {
            "0.0 dB 待命".to_string()
        } else {
            "软件音量".to_string()
        };
        return AudioSignalPath {
            quality: "idle".to_string(),
            summary_label: "等待播放".to_string(),
            source_codec: String::new(),
            source_sample_rate: 0,
            source_bit_depth: 0,
            source_channels: 0,
            source_bitrate_kbps: 0,
            decoder_name: String::new(),
            dsp_state,
            bit_perfect_active: false,
            exclusive_active: input.exclusive_active,
            output_device_id: input.output_device_id.to_string(),
            output_device_name: input.output_device_name.to_string(),
            output_sample_rate: 0,
            output_format: String::new(),
            output_channels: 0,
        };
    }

    let src_sr = input.source_sample_rate;
    let out_sr = input.output_sample_rate;
    let pcm_rate_matches = src_sr > 0 && (out_sr == 0 || out_sr == src_sr);
    let channels_match = input.source_channels == 0
        || input.output_channels == 0
        || input.output_channels == input.source_channels;
    let has_fold_down =
        !channels_match || input.dsp_state.contains("折算") || input.dsp_state.contains("折混");
    let zero_dsp = is_zero_dsp_bypass(input.is_dsd, input.dsp_state);
    let out_fmt_trim = input.output_format_raw.trim();
    let out_fmt_lower = out_fmt_trim.to_ascii_lowercase();

    let output_format = if !input.is_dsd
        && input.exclusive_active
        && input.source_bit_depth == 24
        && out_fmt_lower.starts_with("s32")
        && pcm_rate_matches
        && !has_fold_down
    {
        "s32 (24-bit MSB Zero-Padded)".to_string()
    } else if !out_fmt_trim.is_empty() {
        out_fmt_trim.to_string()
    } else if input.source_bit_depth > 0 && !input.is_dsd {
        format!("s{}", input.source_bit_depth)
    } else {
        String::new()
    };

    let dop_rate_matches = if src_sr == 0 {
        out_sr == 0
    } else if let Ok(expected_dop_hz) = dop_stream::dop_pcm_sample_rate(src_sr) {
        out_sr == 0 || out_sr == expected_dop_hz
    } else {
        false
    };

    let dop_native_bit_perfect = input.is_dsd
        && input.exclusive_active
        && input.bit_perfect_active
        && !has_fold_down
        && zero_dsp
        && dop_rate_matches;

    let (quality, summary_label) = if dop_native_bit_perfect {
        ("bitPerfect", "DoP v1.1 原生源码直通")
    } else if input.is_dsd && input.exclusive_active {
        ("highQualityLossless", "DSD 无损高精度输出")
    } else if input.exclusive_active
        && input.bit_perfect_active
        && !input.is_dsd
        && pcm_rate_matches
        && !has_fold_down
        && zero_dsp
    {
        ("bitPerfect", "源码直通 · Bit-Perfect")
    } else if input.exclusive_active {
        if !input.bit_perfect_active {
            ("highQualityLossless", "WASAPI 独占 · 软件音量")
        } else if has_fold_down {
            ("highQualityLossless", "WASAPI 独占 · 多声道折算")
        } else if !pcm_rate_matches {
            ("highQualityLossless", "WASAPI 独占 · 适配采样率")
        } else {
            ("highQualityLossless", "WASAPI 独占 · 高精度输出")
        }
    } else {
        ("osMixerResampled", "系统混音输出")
    };

    let effective_bit_perfect = quality == "bitPerfect";
    let decoder_name = if !input.decoder_name.trim().is_empty() {
        input.decoder_name.trim().to_string()
    } else if !input.source_codec.trim().is_empty() {
        format!("FFmpeg / {}", input.source_codec.trim().to_ascii_uppercase())
    } else {
        "libmpv".to_string()
    };
    let dsp_state = if !input.dsp_state.trim().is_empty() {
        input.dsp_state.trim().to_string()
    } else if input.is_dsd {
        "DSD 转 PCM".to_string()
    } else if input.bit_perfect_active {
        "0.0 dB 源码直通".to_string()
    } else {
        "软件音量".to_string()
    };
    let output_channels = if input.output_channels > 0 {
        input.output_channels
    } else {
        input.source_channels
    };

    AudioSignalPath {
        quality: quality.to_string(),
        summary_label: summary_label.to_string(),
        source_codec: input.source_codec.trim().to_ascii_uppercase(),
        source_sample_rate: src_sr,
        source_bit_depth: input.source_bit_depth,
        source_channels: input.source_channels,
        source_bitrate_kbps: input.source_bitrate_kbps,
        decoder_name,
        dsp_state,
        bit_perfect_active: effective_bit_perfect,
        exclusive_active: input.exclusive_active,
        output_device_id: input.output_device_id.to_string(),
        output_device_name: input.output_device_name.to_string(),
        output_sample_rate: out_sr,
        output_format,
        output_channels,
    }
}

fn audio_signal_path_eq(a: &AudioSignalPath, b: &AudioSignalPath) -> bool {
    a.quality == b.quality
        && a.summary_label == b.summary_label
        && a.source_codec == b.source_codec
        && a.source_sample_rate == b.source_sample_rate
        && a.source_bit_depth == b.source_bit_depth
        && a.source_channels == b.source_channels
        && a.source_bitrate_kbps == b.source_bitrate_kbps
        && a.decoder_name == b.decoder_name
        && a.dsp_state == b.dsp_state
        && a.bit_perfect_active == b.bit_perfect_active
        && a.exclusive_active == b.exclusive_active
        && a.output_device_id == b.output_device_id
        && a.output_device_name == b.output_device_name
        && a.output_sample_rate == b.output_sample_rate
        && a.output_format == b.output_format
        && a.output_channels == b.output_channels
}

/// Resolve the active libmpv `audio-device` from a saved preference against the live device list.
/// If the saved device is not `"auto"` and is currently offline, falls back to `"auto"` while
/// leaving the saved DB preference untouched so playback resumes when the DAC is reconnected.
pub fn resolve_effective_audio_device(
    saved_device: &str,
    live_devices: &[AudioDeviceInfo],
) -> (String, Option<String>) {
    let trimmed = saved_device.trim();
    if trimmed.is_empty() || trimmed == "auto" {
        return ("auto".to_string(), None);
    }
    if live_devices.iter().any(|d| d.id == trimmed) {
        (trimmed.to_string(), None)
    } else {
        (
            "auto".to_string(),
            Some("已配置的输出设备未连接，已切换至系统默认输出".to_string()),
        )
    }
}

/// Classify configured vs. live output device routing into `None`, calm `StandbyOffline`
/// (`standby_device_name` populated, `runtime_fallback_reason = None`), or genuine `RuntimeFallback`.
fn refresh_output_device_routing(
    configured_device_id: &str,
    saved_friendly_name: Option<&str>,
    active_device_id: &str,
    live_devices: &[AudioDeviceInfo],
    had_mid_playback_drop: bool,
    exclusive_init_failed: bool,
    raw_fallback_reason: Option<&str>,
) -> ClassifiedOutputFallback {
    let cfg_trim = configured_device_id.trim();
    let is_online = cfg_trim.is_empty()
        || cfg_trim.eq_ignore_ascii_case("auto")
        || live_devices
            .iter()
            .any(|d| d.id.eq_ignore_ascii_case(cfg_trim));
    let live_name = live_devices
        .iter()
        .find(|d| d.id.eq_ignore_ascii_case(cfg_trim))
        .map(|d| d.name.as_str());
    let friendly_hint = saved_friendly_name.or(live_name);
    classify_output_device_fallback(
        cfg_trim,
        friendly_hint,
        active_device_id,
        is_online,
        had_mid_playback_drop,
        exclusive_init_failed,
        raw_fallback_reason,
    )
}

/// Deterministic recovery step on `MPV_END_FILE_REASON_ERROR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorRecoveryStep {
    FallbackToAutoDevice { reason: String },
    FallbackToSharedMode { reason: String },
    Fail { message: String },
}

/// Compute the next recovery stage (`0 -> 1 -> 2 -> 3`) when libmpv emits `MPV_END_FILE_REASON_ERROR`.
pub fn decide_error_recovery(
    retry_stage: u8,
    active_audio_device: &str,
    effective_wasapi_exclusive: bool,
    mpv_error: c_int,
    track_title: Option<&str>,
) -> (u8, ErrorRecoveryStep) {
    if retry_stage < 1 && active_audio_device != "auto" {
        return (
            1,
            ErrorRecoveryStep::FallbackToAutoDevice {
                reason: "输出设备无法打开或被占用，已回退至系统默认输出".to_string(),
            },
        );
    }
    if retry_stage < 2 && effective_wasapi_exclusive {
        return (
            2,
            ErrorRecoveryStep::FallbackToSharedMode {
                reason: "独占模式不可用或被占用，已回退至共享模式".to_string(),
            },
        );
    }
    let title_part = track_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|t| format!("《{t}》"))
        .unwrap_or_default();
    let message = format!(
        "播放{title_part}失败（错误码 {mpv_error}），请检查输出设备或音频文件"
    );
    (3, ErrorRecoveryStep::Fail { message })
}

pub const MAX_LAN_STREAM_RETRIES: u8 = 3;

/// Deterministic wireless LAN transient disconnect reconnect plan preserving WASAPI Exclusive
/// and exact playback timestamp across Wi-Fi roaming hiccups.
#[derive(Debug, Clone, PartialEq)]
pub struct LanStreamReconnectPlan {
    pub next_retry_count: u8,
    pub backoff_ms: u64,
    pub resume_secs: f64,
    pub target_device: String,
    pub target_exclusive: bool,
}

/// Decide whether a mid-playback `MPV_END_FILE_REASON_ERROR` should trigger a transparent wireless
/// LAN HTTP reconnect (preserving WASAPI Exclusive + exact `position_secs`) instead of falling back
/// to shared mode or blaming the USB DAC.
#[allow(clippy::too_many_arguments)]
pub fn decide_lan_stream_reconnect(
    active_device_unplugged: bool,
    is_audition: bool,
    raw_track_url: Option<&str>,
    current_retry_count: u8,
    live_time_pos: Option<f64>,
    last_known_position_secs: f64,
    active_audio_device: &str,
    effective_wasapi_exclusive: bool,
) -> Option<LanStreamReconnectPlan> {
    if active_device_unplugged || is_audition {
        return None;
    }
    let url = raw_track_url?;
    if !is_wireless_remote_http_url(url) {
        return None;
    }
    if current_retry_count >= MAX_LAN_STREAM_RETRIES {
        return None;
    }
    let next_retry = current_retry_count.saturating_add(1);
    let fallback_pos = if last_known_position_secs.is_finite() {
        last_known_position_secs
    } else {
        0.0
    };
    let resume_secs = live_time_pos
        .filter(|p| p.is_finite() && *p > 0.0)
        .unwrap_or(fallback_pos)
        .max(0.0);
    let backoff_ms = match next_retry {
        1 => 400,
        2 => 900,
        _ => 1600,
    };
    Some(LanStreamReconnectPlan {
        next_retry_count: next_retry,
        backoff_ms,
        resume_secs,
        target_device: active_audio_device.to_string(),
        target_exclusive: effective_wasapi_exclusive,
    })
}

#[derive(Debug, Clone)]
struct OnlineQueueEntry {
    track: AuditionTrack,
    user_agent: Option<String>,
    headers: Vec<(String, String)>,
}

struct AudioStateInner {
    playback: PlaybackState,
    loaded_source: Option<String>,
    loaded_disk_source: Option<String>,
    file_loaded: bool,
    is_network_stream: bool,
    stream_started_at: Option<Instant>,
    online_queue: Vec<OnlineQueueEntry>,
    online_queue_index: usize,
    last_boundary_advance_at: Option<Instant>,
    rng_state: u64,
    effective_wasapi_exclusive: bool,
    retry_stage: u8,
    saved_device_name: Option<String>,
    auto_switch_usb_dac: bool,
    dac_lock_delay_ms: u32,
    dsd_target_sample_rate: u32,
    dsd_filter_tier: u8,
    dsp_state: String,
    decoder_name: String,
    out_sample_rate: u32,
    out_format_raw: String,
    out_channels: u16,
    known_device_ids: HashSet<String>,
    cached_live_devices: Vec<AudioDeviceInfo>,
    pending_restore_position_secs: Option<f64>,
    pending_seek_on_load_secs: Option<f64>,
    last_session_saved_at: Instant,
    last_deferred_prefetch_check: Option<Instant>,
    graceful_stop: GracefulStopState,
    anti_pop_drain_enabled: bool,
    gapless_appended_index: Option<usize>,
    gapless_target_playlist_pos: Option<u32>,
    prev_loaded_sample_rate: u32,
    prev_loaded_channels: u16,
    prev_loaded_is_dsd: bool,
    prev_loaded_dop_active: bool,
    dop_fallback_forced_for_track: Option<String>,
    channel_guard_forced_for_track: Option<String>,
    lan_stream_retry_count: u8,
    last_lan_retry_track_id: Option<String>,
    lan_stream_resume_anchor_secs: f64,
}

/// Poller sleep interval when completely idle (no loaded source, no pending hotplug watch).
pub const IDLE_POLL_INTERVAL_MS: u64 = 4_000;
/// Poller sleep interval when idle while watching for USB DAC auto-switch or standby reconnect.
pub const IDLE_HOTPLUG_POLL_INTERVAL_MS: u64 = 2_000;
/// Poller sleep interval while paused with a loaded source (steady state).
pub const PAUSED_POLL_INTERVAL_MS: u64 = 800;
/// Minimum sleep floor during an active 3.0s WASAPI Exclusive pause-release countdown to prevent
/// busy-spinning if wall-clock ms lags monotonic `Instant` by a few milliseconds.
const PAUSED_RELEASE_MIN_SLEEP_MS: u64 = 25;

/// 6-tuple fingerprint for deduplicating Windows SMTC and System Tray updates:
/// `(is_playing, has_track, title, artist, album, cover_path)`.
pub type SmtcTrayFingerprint = (bool, bool, String, String, String, Option<String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollerMode {
    /// No loaded source in `libmpv`: zero FFI property reads (at most one post-stop drain).
    Idle,
    /// Loaded and settled source in paused state: 1 FFI property read (`pause`) + `drain_events()`.
    Paused,
    /// Active playback or source still loading (`!file_loaded`): full telemetry read.
    ActiveOrLoading,
}

#[inline]
pub fn classify_poller_mode(
    has_loaded_source: bool,
    is_playing: bool,
    file_loaded: bool,
) -> PollerMode {
    if !has_loaded_source {
        PollerMode::Idle
    } else if file_loaded && !is_playing {
        PollerMode::Paused
    } else {
        PollerMode::ActiveOrLoading
    }
}

/// Number of synchronous `libmpv` property FFI reads performed per tick in each poller mode.
#[inline]
pub fn poller_mode_property_ffi_reads(mode: PollerMode) -> usize {
    match mode {
        PollerMode::Idle => 0,
        PollerMode::Paused => 1,
        PollerMode::ActiveOrLoading => 11,
    }
}

#[inline]
pub fn has_pending_hotplug_watch_fields(
    auto_switch_usb_dac: bool,
    configured_audio_device: &str,
    active_audio_device: &str,
    has_standby_device: bool,
    has_fallback_reason: bool,
) -> bool {
    auto_switch_usb_dac
        || (configured_audio_device != "auto"
            && (active_audio_device != configured_audio_device
                || has_standby_device
                || has_fallback_reason))
}

#[inline]
fn has_pending_hotplug_watch(st: &AudioStateInner) -> bool {
    has_pending_hotplug_watch_fields(
        st.auto_switch_usb_dac,
        &st.playback.audio_device,
        &st.playback.active_audio_device,
        st.playback.standby_device_name.is_some(),
        st.playback.device_fallback_reason.is_some(),
    )
}

/// Compute the sleep duration for `PollerMode::Idle` or `PollerMode::Paused`.
/// Returns `None` for `PollerMode::ActiveOrLoading` (caller delegates to
/// `gapless_cue::compute_adaptive_poll_sleep`).
pub fn compute_idle_or_paused_sleep(
    mode: PollerMode,
    pending_hotplug_watch: bool,
    exclusive_release_countdown_active: bool,
    remaining_to_release_deadline: Option<Duration>,
) -> Option<Duration> {
    match mode {
        PollerMode::Idle => {
            if pending_hotplug_watch {
                Some(Duration::from_millis(IDLE_HOTPLUG_POLL_INTERVAL_MS))
            } else {
                Some(Duration::from_millis(IDLE_POLL_INTERVAL_MS))
            }
        }
        PollerMode::Paused => {
            let max_paused = Duration::from_millis(PAUSED_POLL_INTERVAL_MS);
            if exclusive_release_countdown_active {
                if let Some(remaining) = remaining_to_release_deadline {
                    if remaining.is_zero() {
                        Some(Duration::from_millis(PAUSED_RELEASE_MIN_SLEEP_MS))
                    } else {
                        Some(max_paused.min(remaining))
                    }
                } else {
                    Some(max_paused)
                }
            } else {
                Some(max_paused)
            }
        }
        PollerMode::ActiveOrLoading => None,
    }
}

/// Pure lookup against the 1-entry `(album_id, resolved_title)` SMTC album cache.
/// - Returns `Some(String::new())` when `album_id` is empty or virtual (`ext::` / in-memory queue).
/// - Returns `Some(cached_title)` on cache hit (skipping SQLite).
/// - Returns `None` on cache miss (caller queries SQLite outside the lock and updates cache).
pub fn smtc_album_cache_lookup(
    cache: &Option<(String, String)>,
    album_id: &str,
) -> Option<String> {
    if album_id.is_empty()
        || is_in_memory_queue_track_id(album_id)
        || album_id.starts_with("ext::")
    {
        return Some(String::new());
    }
    if let Some((ref cached_id, ref cached_title)) = *cache {
        if cached_id == album_id {
            return Some(cached_title.clone());
        }
    }
    None
}

/// Pure dedup check for the 6-tuple SMTC/Tray fingerprint: updates `last_fingerprint` in-place
/// and returns `true` ONLY when metadata or playback status actually changed.
pub fn smtc_fingerprint_changed(
    last_fingerprint: &mut Option<SmtcTrayFingerprint>,
    candidate: &SmtcTrayFingerprint,
) -> bool {
    if last_fingerprint.as_ref() == Some(candidate) {
        false
    } else {
        *last_fingerprint = Some(candidate.clone());
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PollTickOutcome {
    next_sleep: Duration,
    should_check_hotplug: bool,
}

/// Shared playback runtime state.
///
/// # Lock Acquisition Hierarchy (Deadlock-Free Invariant)
/// 1. `engine` and `state` are **NEVER** nested in either direction: callers lock `engine` via
///    `with_engine`, drop it, then lock `state` (or copy fields out of `state`, drop it, then
///    lock `engine`).
/// 2. `idle_release`, `sacd_server`, `unavailable_reason`, `prefetching_ids`, `taskbar_meta`,
///    `cached_smtc_album_title`, `last_smtc_tray_fingerprint`, and `poller_thread` are pure leaf
///    locks that never acquire any other mutex.
/// 3. All IPC callbacks (`emitter`, `progress_emitter`, `error_emitter`, `taskbar_thumb`) run
///    strictly after both `engine` and `state` guards have been dropped.
struct AudioShared {
    db: Database,
    engine: Mutex<Option<MpvEngine>>,
    unavailable_reason: Mutex<Option<String>>,
    state: Mutex<AudioStateInner>,
    app_handle: Mutex<Option<tauri::AppHandle>>,
    emitter: Mutex<Option<StateEmitter>>,
    progress_emitter: Mutex<Option<ProgressEmitter>>,
    error_emitter: Mutex<Option<ErrorEmitter>>,
    materializer: Mutex<Option<TrackMaterializer>>,
    prefetcher: Mutex<Option<TrackPrefetcher>>,
    prefetching_ids: Mutex<HashSet<String>>,
    dop_server: Option<DopStreamServer>,
    sacd_server: Mutex<Option<SacdLoopbackServer>>,
    ram_cache: Option<RamTrackCache>,
    wireless_lookahead: Arc<WirelessLookaheadCache>,
    idle_release: Arc<IdleExclusiveReleaseController>,
    taskbar_thumb: Mutex<Option<Arc<TaskbarThumbController>>>,
    taskbar_meta: Mutex<(bool, String)>,
    smtc: Mutex<Option<Arc<SmtcController>>>,
    tray: Mutex<Option<Arc<TrayController>>>,
    cached_smtc_album_title: Mutex<Option<(String, String)>>,
    last_smtc_tray_fingerprint: Mutex<Option<SmtcTrayFingerprint>>,
    poller_thread: Mutex<Option<thread::Thread>>,
    sleep_guard: PlaybackSleepGuard,
    pro_audio_elevated: AtomicBool,
    running: AtomicBool,
    needs_post_stop_drain: AtomicBool,
    state_gen: AtomicU64,
    load_seq: AtomicU64,
    soxr_unsupported: AtomicBool,
    next_queue_revision: AtomicU64,
    last_emitted_queue_revision: AtomicU64,
    last_emitted_queue_len: AtomicUsize,
}

fn wake_poller(shared: &AudioShared) {
    if let Ok(guard) = shared.poller_thread.lock() {
        if let Some(ref th) = *guard {
            th.unpark();
        }
    }
}

fn bump_playback_queue_revision(shared: &AudioShared, st: &mut AudioStateInner) {
    st.playback.queue_revision = shared.next_queue_revision.fetch_add(1, Ordering::AcqRel);
    st.playback.queue_total = st.playback.queue.len();
    st.playback.queue_omitted = false;
}

fn snapshot_playback_for_update(shared: &AudioShared, playback: &PlaybackState) -> PlaybackState {
    let len = playback.queue.len();
    let rev = playback.queue_revision;
    if len > 0
        && rev > 0
        && shared.last_emitted_queue_revision.load(Ordering::Acquire) == rev
        && shared.last_emitted_queue_len.load(Ordering::Acquire) == len
    {
        return playback.slim_without_queue();
    }
    let mut full = playback.clone();
    full.queue_total = len;
    full.queue_omitted = false;
    full
}

fn compute_signal_path(st: &AudioStateInner) -> AudioSignalPath {
    let active = st.loaded_source.is_some()
        || (st.playback.idle_exclusive_released
            && (st.playback.current_track.is_some() || st.playback.audition_track.is_some()));
    let is_dsd = if !st.playback.is_audition {
        st.playback
            .current_track
            .as_ref()
            .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
            .unwrap_or(false)
    } else {
        false
    };
    let is_optical_cdda = !st.playback.is_audition
        && st
            .playback
            .current_track
            .as_ref()
            .is_some_and(is_optical_cdda_track);
    let is_wireless_dap = !st.playback.is_audition
        && st
            .playback
            .current_track
            .as_ref()
            .is_some_and(is_wireless_dap_stream_track);

    let source_codec = if st.playback.is_audition {
        if !st.decoder_name.is_empty() {
            st.decoder_name.to_ascii_uppercase()
        } else {
            "STREAM".to_string()
        }
    } else if is_optical_cdda {
        "CD-DA".to_string()
    } else {
        st.playback
            .current_track
            .as_ref()
            .map(|t| t.format.clone())
            .filter(|f| !f.trim().is_empty())
            .unwrap_or_else(|| st.decoder_name.to_ascii_uppercase())
    };

    // Keep `source_bitrate_kbps` stable so VBR jitter updates only on 80-byte `player:progress`
    // and never causes 4Hz full `player:state` queue serialization.
    let source_bitrate_kbps = if st.playback.is_audition {
        if st.playback.signal_path.source_bitrate_kbps > 0 {
            st.playback.signal_path.source_bitrate_kbps
        } else {
            st.playback.bitrate_kbps
        }
    } else {
        st.playback
            .current_track
            .as_ref()
            .map(|t| t.bitrate_kbps)
            .filter(|&b| b > 0)
            .unwrap_or_else(|| {
                if st.playback.signal_path.source_bitrate_kbps > 0 {
                    st.playback.signal_path.source_bitrate_kbps
                } else {
                    st.playback.bitrate_kbps
                }
            })
    };

    let fold_down_note = if st.playback.channel_guard_active {
        st.playback.channel_guard_note.as_deref()
    } else {
        None
    };

    let dsp_state_owned: String = if !active {
        if st.playback.bit_perfect_mode {
            "0.0 dB 待命".to_string()
        } else {
            "软件音量".to_string()
        }
    } else if st.playback.muted {
        "已静音".to_string()
    } else if let Some(note) = fold_down_note {
        note.to_string()
    } else if is_dsd {
        if st.playback.dop_active {
            if !st.dsp_state.is_empty() && st.dsp_state.contains("DoP v1.1") {
                st.dsp_state.clone()
            } else {
                "DoP v1.1 源码直通".to_string()
            }
        } else if !st.dsp_state.is_empty() && !st.dsp_state.contains("DoP v1.1") {
            st.dsp_state.clone()
        } else {
            format!(
                "DSD 转 PCM {}",
                format_sample_rate_khz(st.dsd_target_sample_rate)
            )
        }
    } else if !st.dsp_state.is_empty()
        && (st.dsp_state.contains("时钟适配")
            || st.dsp_state.contains("适配")
            || st.dsp_state.contains("折算")
            || st.dsp_state.contains("折混")
            || st.dsp_state.contains("重采样")
            || st.dsp_state.contains("转 PCM"))
    {
        st.dsp_state.clone()
    } else if st.playback.bit_perfect_mode {
        "0.0 dB 源码直通".to_string()
    } else {
        format!("软件音量 ({}%)", st.playback.volume)
    };

    let effective_bp_flag = st.playback.bit_perfect_mode && !st.playback.muted;
    let effective_out_channels = if st.out_channels > 0 {
        st.out_channels
    } else if st.playback.channel_guard_active {
        2
    } else {
        0
    };
    let decoder_label = if is_wireless_dap {
        let codec_part = if !st.decoder_name.trim().is_empty() {
            st.decoder_name.trim().to_ascii_uppercase()
        } else if !source_codec.trim().is_empty() {
            source_codec.trim().to_ascii_uppercase()
        } else {
            "STREAM".to_string()
        };
        format!("无线直拉 · {}", codec_part)
    } else {
        st.decoder_name.clone()
    };

    build_audio_signal_path(&SignalPathInput {
        active,
        is_dsd,
        source_codec: &source_codec,
        source_sample_rate: st.playback.sample_rate,
        source_bit_depth: st.playback.bit_depth,
        source_channels: st.playback.channels,
        source_bitrate_kbps,
        decoder_name: &decoder_label,
        dsp_state: &dsp_state_owned,
        bit_perfect_active: effective_bp_flag,
        exclusive_active: st.effective_wasapi_exclusive,
        output_device_id: &st.playback.active_audio_device,
        output_device_name: &st.playback.active_device_name,
        output_sample_rate: st.out_sample_rate,
        output_format_raw: &st.out_format_raw,
        output_channels: effective_out_channels,
    })
}

fn refresh_signal_path(st: &mut AudioStateInner) -> bool {
    let next = compute_signal_path(st);
    if audio_signal_path_eq(&st.playback.signal_path, &next) {
        false
    } else {
        st.playback.signal_path = next;
        true
    }
}

fn make_progress_event(playback: &PlaybackState) -> PlaybackProgressEvent {
    PlaybackProgressEvent {
        position_secs: playback.position_secs,
        duration_secs: playback.duration_secs,
        bitrate_kbps: playback.bitrate_kbps,
        is_playing: playback.is_playing,
    }
}

pub struct AudioService {
    shared: Arc<AudioShared>,
    idle_release: Arc<IdleExclusiveReleaseController>,
    poller: Mutex<Option<JoinHandle<()>>>,
}

impl AudioService {
    /// Construct `AudioService`. Never panics if `libmpv-2.dll` is missing —
    /// gracefully degrades so library scanning/browsing remain 100% functional.
    pub fn new(db: Database) -> Self {
        let _ = os_guard::disable_process_eco_qos();

        let mut settings = db.get_settings().unwrap_or_default();
        let wasapi_exclusive = settings.wasapi_exclusive;
        let bit_perfect_mode = settings.bit_perfect_mode;
        let auto_switch_usb_dac = settings.auto_switch_usb_dac;
        let dac_lock_delay_ms = clamp_dac_lock_delay_ms(settings.dac_lock_delay_ms);
        let dsd_target_sample_rate =
            normalize_dsd_target_sample_rate(settings.dsd_target_sample_rate);
        let dsd_output_mode = normalize_dsd_output_mode(&settings.dsd_output_mode).to_string();
        let ram_preload_max_mb =
            ram_buffer::normalize_ram_preload_max_mb(settings.ram_preload_max_mb);
        let anti_pop_drain_enabled = settings.anti_pop_drain_enabled;
        let channel_guard_enabled = settings.channel_guard_enabled;
        let release_exclusive_on_pause = settings.release_exclusive_on_pause;
        let audio_device = if settings.audio_device_id.trim().is_empty() {
            "auto".to_string()
        } else {
            settings.audio_device_id.clone()
        };
        let mut saved_device_name = settings.audio_device_name.clone();

        let (engine, unavailable_reason) = match MpvEngine::new_audiophile(
            wasapi_exclusive,
            bit_perfect_mode,
            Some(&audio_device),
            dac_lock_delay_ms,
        ) {
            Ok(eng) => (Some(eng), None),
            Err(err) => {
                warn!("Audio engine unavailable (graceful degradation): {}", err);
                (None, Some(err.to_string()))
            }
        };

        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;

        let mut initial_playback = PlaybackState::default();
        initial_playback.wasapi_exclusive = wasapi_exclusive;
        initial_playback.bit_perfect_mode = bit_perfect_mode;
        initial_playback.dsd_output_mode = dsd_output_mode;
        initial_playback.channel_guard_enabled = channel_guard_enabled;
        initial_playback.audio_device = audio_device.clone();

        let mut live_devices: Vec<AudioDeviceInfo> = Vec::new();
        if let Some(eng) = engine.as_ref() {
            live_devices = eng.list_audio_devices().unwrap_or_default();
            let (effective_device, fallback_reason) =
                resolve_effective_audio_device(&audio_device, &live_devices);
            if effective_device != audio_device {
                let _ = eng.set_property_string("audio-device", &effective_device);
            }
            if audio_device != "auto" && saved_device_name.is_none() {
                if let Some(found) = live_devices.iter().find(|d| d.id == audio_device) {
                    if !looks_like_raw_device_guid(&found.name) && !found.name.trim().is_empty() {
                        saved_device_name = Some(found.name.trim().to_string());
                        settings.audio_device_name = saved_device_name.clone();
                        let _ = db.save_settings(&settings);
                    }
                }
            }
            let classified = refresh_output_device_routing(
                &audio_device,
                saved_device_name.as_deref(),
                &effective_device,
                &live_devices,
                false,
                false,
                fallback_reason.as_deref(),
            );
            initial_playback.active_audio_device = effective_device;
            initial_playback.standby_device_name = classified.standby_device_name;
            initial_playback.device_fallback_reason = classified.runtime_fallback_reason;
            let engine_vol = if bit_perfect_mode {
                100.0
            } else {
                initial_playback.volume as f64
            };
            let _ = eng.set_volume(engine_vol);
            let _ = eng.set_muted(false);
        } else {
            initial_playback.active_audio_device = "auto".to_string();
            let classified = refresh_output_device_routing(
                &audio_device,
                saved_device_name.as_deref(),
                "auto",
                &live_devices,
                false,
                false,
                None,
            );
            initial_playback.standby_device_name = classified.standby_device_name;
            initial_playback.device_fallback_reason = classified.runtime_fallback_reason;
        }

        initial_playback.configured_device_name = resolve_friendly_device_name(
            &initial_playback.audio_device,
            &live_devices,
            saved_device_name.as_deref(),
        );
        let active_saved_hint = if initial_playback.active_audio_device == initial_playback.audio_device {
            saved_device_name.as_deref()
        } else {
            None
        };
        initial_playback.active_device_name = resolve_friendly_device_name(
            &initial_playback.active_audio_device,
            &live_devices,
            active_saved_hint,
        );

        let known_device_ids: HashSet<String> =
            live_devices.iter().map(|d| d.id.clone()).collect();

        let mut inner = AudioStateInner {
            playback: initial_playback,
            loaded_source: None,
            loaded_disk_source: None,
            file_loaded: false,
            is_network_stream: false,
            stream_started_at: None,
            online_queue: Vec::new(),
            online_queue_index: 0,
            last_boundary_advance_at: None,
            rng_state: seed,
            effective_wasapi_exclusive: wasapi_exclusive,
            retry_stage: 0,
            saved_device_name,
            auto_switch_usb_dac,
            dac_lock_delay_ms,
            dsd_target_sample_rate,
            dsd_filter_tier: 0,
            dsp_state: String::new(),
            decoder_name: String::new(),
            out_sample_rate: 0,
            out_format_raw: String::new(),
            out_channels: 0,
            known_device_ids,
            cached_live_devices: live_devices,
            pending_restore_position_secs: None,
            pending_seek_on_load_secs: None,
            last_session_saved_at: Instant::now()
                .checked_sub(Duration::from_secs(60))
                .unwrap_or_else(Instant::now),
            last_deferred_prefetch_check: None,
            graceful_stop: GracefulStopState::new(),
            anti_pop_drain_enabled,
            gapless_appended_index: None,
            gapless_target_playlist_pos: None,
            prev_loaded_sample_rate: 0,
            prev_loaded_channels: 0,
            prev_loaded_is_dsd: false,
            prev_loaded_dop_active: false,
            dop_fallback_forced_for_track: None,
            channel_guard_forced_for_track: None,
            lan_stream_retry_count: 0,
            last_lan_retry_track_id: None,
            lan_stream_resume_anchor_secs: 0.0,
        };
        refresh_signal_path(&mut inner);

        let dop_server = DopStreamServer::new().ok();
        let ram_cache = RamTrackCache::new(ram_preload_max_mb).ok();
        let wireless_lookahead = Arc::new(WirelessLookaheadCache::new());
        let idle_release = Arc::new(IdleExclusiveReleaseController::new(
            release_exclusive_on_pause,
            DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS,
        ));

        let shared = Arc::new(AudioShared {
            db,
            engine: Mutex::new(engine),
            unavailable_reason: Mutex::new(unavailable_reason),
            state: Mutex::new(inner),
            app_handle: Mutex::new(None),
            emitter: Mutex::new(None),
            progress_emitter: Mutex::new(None),
            error_emitter: Mutex::new(None),
            materializer: Mutex::new(None),
            prefetcher: Mutex::new(None),
            prefetching_ids: Mutex::new(HashSet::new()),
            dop_server,
            sacd_server: Mutex::new(None),
            ram_cache,
            wireless_lookahead,
            idle_release: Arc::clone(&idle_release),
            taskbar_thumb: Mutex::new(None),
            taskbar_meta: Mutex::new((false, String::new())),
            smtc: Mutex::new(None),
            tray: Mutex::new(None),
            cached_smtc_album_title: Mutex::new(None),
            last_smtc_tray_fingerprint: Mutex::new(None),
            poller_thread: Mutex::new(None),
            sleep_guard: PlaybackSleepGuard::new(),
            pro_audio_elevated: AtomicBool::new(false),
            running: AtomicBool::new(true),
            needs_post_stop_drain: AtomicBool::new(false),
            state_gen: AtomicU64::new(0),
            load_seq: AtomicU64::new(0),
            soxr_unsupported: AtomicBool::new(false),
            next_queue_revision: AtomicU64::new(1),
            last_emitted_queue_revision: AtomicU64::new(0),
            last_emitted_queue_len: AtomicUsize::new(0),
        });

        let poller_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("hiresdesk-mpv-poller".to_string())
            .spawn(move || poll_loop(poller_shared))
            .ok();

        Self {
            shared,
            idle_release,
            poller: Mutex::new(handle),
        }
    }

    pub fn is_engine_available(&self) -> bool {
        self.shared
            .engine
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    /// Attach a Tauri `AppHandle` so structural state changes emit `player:state`,
    /// lightweight 80-byte ticks emit `player:progress`, and unrecoverable playback
    /// errors emit `player:error`.
    pub fn attach_app_handle(&self, app_handle: tauri::AppHandle) {
        if let Ok(mut slot) = self.shared.app_handle.lock() {
            *slot = Some(app_handle.clone());
        }
        let state_handle = app_handle.clone();
        self.set_state_emitter(Arc::new(move |state| {
            let _ = state_handle.emit("player:state", &state);
        }));
        let progress_handle = app_handle.clone();
        self.set_progress_emitter(Arc::new(move |progress| {
            let _ = progress_handle.emit("player:progress", &progress);
        }));
        self.set_error_emitter(Arc::new(move |msg| {
            let _ = app_handle.emit("player:error", &msg);
        }));
        let snapshot = self.current_metadata_snapshot();
        sync_taskbar_thumb_from_state(&self.shared, &snapshot);
    }

    /// Attach the Windows 11 native Taskbar Thumbnail Transport Toolbar controller so
    /// playback state and progress ticks keep the taskbar buttons and progress bar synchronized.
    pub fn attach_taskbar_thumb(&self, ctrl: Arc<TaskbarThumbController>) {
        if let Ok(mut guard) = self.shared.taskbar_thumb.lock() {
            *guard = Some(ctrl);
        }
        let snapshot = self.current_metadata_snapshot();
        sync_taskbar_thumb_from_state(&self.shared, &snapshot);
    }

    /// Attach the Windows 10/11 SMTC controller (updated ONLY on state/track transitions).
    pub fn attach_smtc(&self, ctrl: Arc<SmtcController>) {
        if let Ok(mut guard) = self.shared.smtc.lock() {
            *guard = Some(ctrl);
        }
        if let Ok(mut fp) = self.shared.last_smtc_tray_fingerprint.lock() {
            *fp = None;
        }
        let snapshot = self.current_metadata_snapshot();
        sync_smtc_and_tray_from_state(&self.shared, &snapshot);
    }

    /// Attach the Windows System Tray controller (updated ONLY on state/track transitions).
    pub fn attach_tray(&self, ctrl: Arc<TrayController>) {
        if let Ok(mut guard) = self.shared.tray.lock() {
            *guard = Some(ctrl);
        }
        if let Ok(mut fp) = self.shared.last_smtc_tray_fingerprint.lock() {
            *fp = None;
        }
        let snapshot = self.current_metadata_snapshot();
        sync_smtc_and_tray_from_state(&self.shared, &snapshot);
    }

    fn current_metadata_snapshot(&self) -> PlaybackState {
        self.shared
            .state
            .lock()
            .map(|g| g.playback.slim_without_queue())
            .unwrap_or_default()
    }

    fn snapshot_current_for_update(&self) -> PlaybackState {
        self.shared
            .state
            .lock()
            .map(|g| snapshot_playback_for_update(&self.shared, &g.playback))
            .unwrap_or_default()
    }

    /// Probe hardware WASAPI Exclusive clock, bit-depth, channel, and DoP capabilities for
    /// either an explicit `device_id` or the currently active/configured output device.
    pub fn probe_dac_capabilities(&self, device_id: Option<&str>) -> DacCapabilities {
        let (target_device, friendly_hint) = {
            let st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let requested = device_id.map(str::trim).filter(|s| !s.is_empty());
            let dev_id = match requested {
                Some(id) => id.to_string(),
                None => {
                    if !st.playback.active_audio_device.trim().is_empty()
                        && st.playback.active_audio_device != "auto"
                    {
                        st.playback.active_audio_device.clone()
                    } else {
                        st.playback.audio_device.clone()
                    }
                }
            };
            let saved_hint = if dev_id == st.playback.audio_device {
                st.saved_device_name.as_deref()
            } else {
                None
            };
            let friendly =
                resolve_friendly_device_name(&dev_id, &st.cached_live_devices, saved_hint);
            (dev_id, friendly)
        };
        dac_caps::probe_dac_capabilities(&target_device, &friendly_hint)
    }

    /// Toggle the multichannel-to-stereo WASAPI Exclusive anti-mute guard (`<= 2ch` stereo
    /// sources are unconditionally bypassed with `audio-channels = "auto-safe"` and zero `af`).
    pub fn set_channel_guard(&self, enabled: bool) -> AppResult<PlaybackState> {
        let (
            has_active_pcm_or_dsd,
            wasapi_exclusive,
            source_channels,
            active_device,
            friendly_hint,
            prev_fold_down,
        ) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.channel_guard_enabled = enabled;
            let active = st.loaded_source.is_some()
                && !st.playback.is_audition
                && !st.playback.dop_active;
            let src_ch = if active {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| t.channels)
                    .filter(|&c| c > 0)
                    .unwrap_or(st.playback.channels)
            } else {
                0
            };
            (
                active,
                st.effective_wasapi_exclusive,
                src_ch,
                st.playback.active_audio_device.clone(),
                st.playback.active_device_name.clone(),
                st.playback.channel_guard_active,
            )
        };

        let dac_max_channels = if has_active_pcm_or_dsd
            && enabled
            && wasapi_exclusive
            && source_channels > 2
        {
            dac_caps::probe_dac_capabilities(&active_device, &friendly_hint).max_channels
        } else {
            0
        };

        let decision = if has_active_pcm_or_dsd {
            channel_guard::evaluate_channel_guard(
                enabled,
                wasapi_exclusive,
                source_channels,
                dac_max_channels,
            )
        } else {
            ChannelGuardDecision::BypassStereo
        };

        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        if let Ok(guard) = self.shared.engine.lock() {
            if let Some(eng) = guard.as_ref() {
                let _ = eng.set_property_string(
                    "audio-channels",
                    decision.mpv_audio_channels_value(),
                );
                if has_active_pcm_or_dsd && decision.is_fold_down() != prev_fold_down {
                    let _ = eng.command(&["ao-reload"]);
                }
            }
        }

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.channel_guard_enabled = enabled;
            st.channel_guard_forced_for_track = None;
            st.playback.channel_guard_active = decision.is_fold_down();
            st.playback.channel_guard_note = decision.summary_note();
            if decision.is_fold_down() {
                st.out_channels = 2;
                if st.playback.bit_perfect_mode && st.playback.device_fallback_reason.is_none() {
                    st.playback.device_fallback_reason = build_fold_down_fallback_disclosure(
                        source_channels,
                        2,
                        &st.playback.active_device_name,
                    );
                }
            } else if prev_fold_down {
                st.out_channels = 0;
            }
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };

        if let Ok(mut settings) = self.shared.db.get_settings() {
            settings.channel_guard_enabled = enabled;
            let _ = self.shared.db.save_settings(&settings);
        }

        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    /// Pre-warm a local audio file into `RamTrackCache` for `<25ms` zero-disk-I/O A/B switching.
    /// Returns `true` when the track fits within the RAM cache budget and is resident in memory.
    pub fn preload_track_into_ram(&self, file_path: &str) -> bool {
        let trimmed = file_path.trim();
        if trimmed.is_empty() || trimmed.starts_with("dap-pending://") || is_http_media_url(trimmed)
        {
            return false;
        }
        let path = Path::new(trimmed);
        if !path.is_file() {
            return false;
        }
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
        {
            return false;
        }
        let Some(ref rc) = self.shared.ram_cache else {
            return false;
        };
        if rc.max_mb() == 0 {
            return false;
        }
        matches!(rc.preload_file(path), Ok(Some(_)))
    }

    /// Read live playback position (seconds, relative to track start) and playing state directly
    /// from `libmpv` when active, falling back to cached state when idle/paused.
    pub fn current_live_position_and_playing(&self) -> (f64, bool) {
        let (fallback_pos, fallback_playing, start_offset, duration_secs, has_loaded) = {
            let st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let start_off = if !st.playback.is_audition {
                st.playback
                    .current_track
                    .as_ref()
                    .filter(|t| !is_sacd_iso_track(t))
                    .map(|t| t.start_secs.max(0.0))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            (
                st.playback.position_secs,
                st.playback.is_playing,
                start_off,
                st.playback.duration_secs,
                st.loaded_source.is_some(),
            )
        };

        if !has_loaded {
            return (fallback_pos.max(0.0), fallback_playing);
        }

        let (live_time_pos, live_paused) = match self.shared.engine.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(eng) => (
                    eng.get_property_f64("time-pos"),
                    eng.get_property_bool("pause"),
                ),
                None => (None, None),
            },
            Err(_) => (None, None),
        };

        let pos = match live_time_pos.filter(|p| p.is_finite()) {
            Some(abs_pos) => {
                let rel = (abs_pos - start_offset).max(0.0);
                if duration_secs > 0.0 {
                    rel.min(duration_secs)
                } else {
                    rel
                }
            }
            None => fallback_pos.max(0.0),
        };
        let playing = live_paused.map(|p| !p).unwrap_or(fallback_playing);
        (pos, playing)
    }

    /// Load `track` cleanly via RAM cache / DoP / SACD ISO paths and seek directly to
    /// `position_secs`, preserving play/pause state (`keep_playing`) for instant A/B master comparison.
    pub fn play_track_at_position(
        &self,
        track: LocalTrack,
        position_secs: f64,
        keep_playing: bool,
    ) -> AppResult<PlaybackState> {
        let idx = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let target_idx = if let Some(existing_idx) =
                st.playback.queue.iter().position(|t| t.id == track.id)
            {
                if let Some(slot) = st.playback.queue.get_mut(existing_idx) {
                    *slot = track;
                }
                existing_idx
            } else {
                st.playback.queue.push(track);
                st.playback.queue.len().saturating_sub(1)
            };
            st.playback.queue_index = target_idx;
            st.playback.is_audition = false;
            st.playback.audition_track = None;
            bump_playback_queue_revision(&self.shared, &mut st);
            target_idx
        };

        load_queue_index_internal(&self.shared, idx, true, Some(position_secs), !keep_playing)
    }

    /// Attach a custom state listener (useful for tests or non-Tauri hosts).
    pub fn set_state_emitter(&self, emitter: StateEmitter) {
        if let Ok(mut guard) = self.shared.emitter.lock() {
            *guard = Some(emitter);
        }
    }

    /// Attach a custom lightweight progress listener (useful for tests or non-Tauri hosts).
    pub fn set_progress_emitter(&self, emitter: ProgressEmitter) {
        if let Ok(mut guard) = self.shared.progress_emitter.lock() {
            *guard = Some(emitter);
        }
    }

    /// Attach a custom error listener (useful for tests or non-Tauri hosts).
    pub fn set_error_emitter(&self, emitter: ErrorEmitter) {
        if let Ok(mut guard) = self.shared.error_emitter.lock() {
            *guard = Some(emitter);
        }
    }

    /// Register a lazy track materializer (used by `DapService` to pull MTP tracks on demand
    /// and prefetch the next track in the playback queue).
    pub fn set_track_materializer(&self, materializer: TrackMaterializer) {
        if let Ok(mut guard) = self.shared.materializer.lock() {
            *guard = Some(materializer);
        }
    }

    /// Register a priority-aware background next-track prefetcher (used by `DapService`
    /// to yield to foreground playback and defer `>80 MiB` DSD prefetch until `>=55%` progress).
    pub fn set_track_prefetcher(&self, prefetcher: TrackPrefetcher) {
        if let Ok(mut guard) = self.shared.prefetcher.lock() {
            *guard = Some(prefetcher);
        }
    }

    /// Persist the current local playback queue, active index, position, and loop mode
    /// atomically via `session_store`. Safe to call on window close or state transitions.
    pub fn save_current_session(&self) {
        save_session_from_shared(&self.shared);
    }

    /// Restore the last saved local playback session in **PAUSED** state (never auto-plays on startup).
    pub fn restore_saved_session(&self) -> AppResult<()> {
        let Some(saved) = session_store::load_playback_session() else {
            return Ok(());
        };
        if saved.queue_track_ids.is_empty() {
            return Ok(());
        }

        let mut restored_queue = Vec::with_capacity(saved.queue_track_ids.len());
        let mut mapped_index: usize = 0;

        for (orig_idx, track_id) in saved.queue_track_ids.iter().enumerate() {
            if is_in_memory_queue_track_id(track_id) {
                continue;
            }
            if let Ok(Some(track)) = self.shared.db.get_local_track(track_id) {
                if !Path::new(&track.file_path).is_file() {
                    continue;
                }
                if orig_idx <= saved.queue_index {
                    mapped_index = restored_queue.len();
                }
                restored_queue.push(track);
            }
        }

        if restored_queue.is_empty() {
            return Ok(());
        }

        let queue_index = mapped_index.min(restored_queue.len().saturating_sub(1));
        let Some(current) = restored_queue.get(queue_index).cloned() else {
            return Ok(());
        };
        let clamped_pos = if saved.position_secs.is_finite() && saved.position_secs >= 0.0 {
            if current.duration_secs > 0.0 {
                saved.position_secs.min(current.duration_secs)
            } else {
                saved.position_secs
            }
        } else {
            0.0
        };
        let loop_mode = match saved.loop_mode.trim().to_ascii_lowercase().as_str() {
            "one" => "one",
            "shuffle" => "shuffle",
            _ => "list",
        };

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            // Never overwrite an already active playback session.
            if st.loaded_source.is_some() || !st.playback.queue.is_empty() {
                return Ok(());
            }
            st.loaded_source = None;
            st.loaded_disk_source = None;
            st.file_loaded = false;
            st.is_network_stream = false;
            st.gapless_appended_index = None;
            st.gapless_target_playlist_pos = None;
            st.pending_seek_on_load_secs = None;
            st.pending_restore_position_secs = if clamped_pos > 0.0 {
                Some(clamped_pos)
            } else {
                None
            };
            st.playback.is_playing = false;
            st.playback.is_audition = false;
            st.playback.audition_track = None;
            st.playback.queue = restored_queue;
            st.playback.queue_index = queue_index;
            st.playback.position_secs = clamped_pos;
            st.playback.duration_secs = current.duration_secs;
            st.playback.loop_mode = loop_mode.to_string();
            st.playback.sample_rate = current.sample_rate;
            st.playback.bit_depth = current.bit_depth;
            st.playback.channels = current.channels;
            st.playback.bitrate_kbps = current.bitrate_kbps;
            st.playback.codec_info = format_codec_badge(
                &current.format,
                current.sample_rate,
                current.bit_depth,
                current.channels,
            );
            st.playback.current_track = Some(current);
            bump_playback_queue_revision(&self.shared, &mut st);
            refresh_signal_path(&mut st);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };

        emit_state(&self.shared, &snapshot);
        emit_progress(&self.shared, &make_progress_event(&snapshot));
        Ok(())
    }

    /// Return the local file path currently loaded/playing (if not a network stream), so
    /// `dap_cache` LRU pruning can avoid evicting the active track.
    pub fn current_playing_file_path(&self) -> Option<PathBuf> {
        let st = self.shared.state.lock().ok()?;
        if st.is_network_stream {
            return None;
        }
        st.loaded_disk_source
            .as_deref()
            .filter(|s| !s.is_empty() && !s.starts_with("dap-pending://") && !is_http_media_url(s))
            .map(PathBuf::from)
            .or_else(|| {
                st.loaded_source
                    .as_deref()
                    .filter(|s| {
                        !s.is_empty()
                            && !s.starts_with("dap-pending://")
                            && !s.starts_with("http://")
                            && !s.starts_with("https://")
                    })
                    .map(PathBuf::from)
            })
            .or_else(|| {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| t.file_path.as_str())
                    .filter(|s| {
                        !s.is_empty() && !s.starts_with("dap-pending://") && !is_http_media_url(s)
                    })
                    .map(PathBuf::from)
            })
    }

    /// Update `cover_path` and `cover_thumb_path` in-place for any tracks belonging to `album_id`
    /// in the active queue and current track, emitting `player:state` if anything changed.
    pub fn update_album_cover_in_queue(&self, album_id: &str, cover_path: Option<String>) {
        let cover_thumb_path =
            crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(cover_path.as_deref());
        let updated = {
            let Ok(mut st) = self.shared.state.lock() else {
                return;
            };
            let mut changed = false;
            for tr in &mut st.playback.queue {
                if tr.album_id == album_id
                    && (tr.cover_path != cover_path || tr.cover_thumb_path != cover_thumb_path)
                {
                    tr.cover_path = cover_path.clone();
                    tr.cover_thumb_path = cover_thumb_path.clone();
                    changed = true;
                }
            }
            if let Some(ref mut cur) = st.playback.current_track {
                if cur.album_id == album_id
                    && (cur.cover_path != cover_path || cur.cover_thumb_path != cover_thumb_path)
                {
                    cur.cover_path = cover_path.clone();
                    cur.cover_thumb_path = cover_thumb_path.clone();
                    changed = true;
                }
            }
            if changed {
                bump_playback_queue_revision(&self.shared, &mut st);
                Some(snapshot_playback_for_update(&self.shared, &st.playback))
            } else {
                None
            }
        };
        if let Some(snapshot) = updated {
            emit_state(&self.shared, &snapshot);
        }
    }

    pub fn get_state(&self) -> PlaybackState {
        self.shared
            .state
            .lock()
            .map(|g| {
                let mut full = g.playback.clone();
                let len = full.queue.len();
                full.queue_total = len;
                full.queue_omitted = false;
                if full.queue_revision > 0 {
                    self.shared
                        .last_emitted_queue_len
                        .store(len, Ordering::Release);
                    self.shared
                        .last_emitted_queue_revision
                        .store(full.queue_revision, Ordering::Release);
                }
                full
            })
            .unwrap_or_default()
    }

    pub fn list_devices(&self) -> AppResult<Vec<AudioDeviceInfo>> {
        let guard = self
            .shared
            .engine
            .lock()
            .map_err(|_| AppError::Internal("Audio engine lock poisoned".to_string()))?;
        match guard.as_ref() {
            Some(eng) => eng.list_audio_devices(),
            None => Ok(vec![AudioDeviceInfo {
                id: "auto".to_string(),
                name: "System Default (libmpv unavailable)".to_string(),
                is_default: true,
                is_usb_dac: false,
            }]),
        }
    }

    /// Play a single local or active-queue DAP track by ID; loads its parent album as the active queue.
    pub fn play_track(&self, track_id: &str) -> AppResult<PlaybackState> {
        self.play_track_with_queue(track_id, None)
    }

    /// Alias for `play_track`, handling both SQLite local tracks and in-queue `dap::*` tracks.
    pub fn play_track_by_id(&self, track_id: &str) -> AppResult<PlaybackState> {
        self.play_track_with_queue(track_id, None)
    }

    /// Play a local (or active-queue `dap::*`) track by ID, optionally using an explicit list
    /// of track IDs as the playback queue; falls back to the track's parent album if `queue_track_ids` is empty/None.
    pub fn play_track_with_queue(
        &self,
        track_id: &str,
        queue_track_ids: Option<&[String]>,
    ) -> AppResult<PlaybackState> {
        if is_in_memory_queue_track_id(track_id) {
            if let Some(ids) = queue_track_ids.filter(|list| !list.is_empty()) {
                let existing_queue = {
                    let st = self
                        .shared
                        .state
                        .lock()
                        .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
                    st.playback.queue.clone()
                };
                let mut reordered = Vec::with_capacity(ids.len());
                for id in ids {
                    if let Some(tr) = existing_queue.iter().find(|t| t.id == *id) {
                        reordered.push(tr.clone());
                    } else if !is_in_memory_queue_track_id(id) {
                        if let Some(tr) = self.shared.db.get_local_track(id)? {
                            reordered.push(tr);
                        }
                    }
                }
                if let Some(start_index) = reordered.iter().position(|t| t.id == track_id) {
                    return self.play_queue(reordered, start_index);
                }
            }

            let found_index = {
                let mut st = self
                    .shared
                    .state
                    .lock()
                    .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
                if let Some(idx) = st.playback.queue.iter().position(|t| t.id == track_id) {
                    st.playback.queue_index = idx;
                    st.playback.is_audition = false;
                    st.playback.audition_track = None;
                    Some(idx)
                } else {
                    None
                }
            };

            if let Some(start_index) = found_index {
                return load_queue_index(&self.shared, start_index, false);
            }

            return Err(AppError::NotFound(format!(
                "In-queue virtual track '{}' not found in active playback queue",
                track_id
            )));
        }

        let target = self
            .shared
            .db
            .get_local_track(track_id)?
            .ok_or_else(|| AppError::NotFound(format!("Local track '{}' not found", track_id)))?;

        if let Some(ids) = queue_track_ids.filter(|list| !list.is_empty()) {
            let existing_queue = self
                .shared
                .state
                .lock()
                .ok()
                .map(|st| st.playback.queue.clone())
                .unwrap_or_default();
            let mut queue = Vec::with_capacity(ids.len());
            for id in ids {
                if is_in_memory_queue_track_id(id) {
                    if let Some(tr) = existing_queue.iter().find(|t| t.id == *id) {
                        queue.push(tr.clone());
                    }
                } else if let Some(tr) = self.shared.db.get_local_track(id)? {
                    queue.push(tr);
                }
            }
            if !queue.is_empty() {
                let start_index = queue.iter().position(|t| t.id == track_id).unwrap_or(0);
                return self.play_queue(queue, start_index);
            }
        }

        let album_tracks = self.shared.db.get_album_tracks(&target.album_id)?;
        if album_tracks.is_empty() {
            return self.play_queue(vec![target], 0);
        }
        let start_index = album_tracks
            .iter()
            .position(|t| t.id == track_id)
            .unwrap_or(0);
        self.play_queue(album_tracks, start_index)
    }

    /// Play all tracks of a local album, optionally starting from a specific track ID.
    pub fn play_album(
        &self,
        album_id: &str,
        start_track_id: Option<&str>,
    ) -> AppResult<PlaybackState> {
        let tracks = self.shared.db.get_album_tracks(album_id)?;
        if tracks.is_empty() {
            return Err(AppError::NotFound(format!(
                "No playable tracks found for album '{}'",
                album_id
            )));
        }
        let start_index = start_track_id
            .and_then(|id| tracks.iter().position(|t| t.id == id))
            .unwrap_or(0);
        self.play_queue(tracks, start_index)
    }

    /// Replace the playback queue with an explicit track slice and begin playing at `start_index`.
    pub fn play_direct_tracks(
        &self,
        tracks: Vec<LocalTrack>,
        start_index: usize,
    ) -> AppResult<PlaybackState> {
        self.play_queue(tracks, start_index)
    }

    /// Replace the playback queue and start playing from `start_index`.
    pub fn play_queue(
        &self,
        tracks: Vec<LocalTrack>,
        start_index: usize,
    ) -> AppResult<PlaybackState> {
        if tracks.is_empty() {
            return Err(AppError::InvalidInput(
                "Playback queue cannot be empty".to_string(),
            ));
        }
        let idx = start_index.min(tracks.len() - 1);
        {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.queue = tracks;
            st.playback.queue_index = idx;
            st.playback.is_audition = false;
            st.playback.audition_track = None;
            bump_playback_queue_revision(&self.shared, &mut st);
        }
        load_queue_index(&self.shared, idx, false)
    }

    /// Jump to and play a specific 0-based index in the existing playback queue.
    pub fn play_queue_index(&self, index: usize) -> AppResult<PlaybackState> {
        let len = self
            .shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?
            .playback
            .queue
            .len();
        if index >= len {
            return Err(AppError::InvalidInput(format!(
                "Queue index {} out of range (len={})",
                index, len
            )));
        }
        load_queue_index(&self.shared, index, false)
    }

    /// Stream an online audition track (e.g. from `hr.cnhifi.net`) directly via `libmpv`.
    pub fn play_audition(&self, track: AuditionTrack) -> AppResult<PlaybackState> {
        let headers = vec![("Referer".to_string(), "https://hr.cnhifi.net/".to_string())];
        self.play_audition_with_headers(track, Some(DEFAULT_BROWSER_USER_AGENT), &headers)
    }

    /// Stream an online audition track or Baidu cloud lossless track via `libmpv`
    /// with explicit User-Agent and HTTP headers (`Referer`, `Cookie`, etc.).
    pub fn play_audition_with_headers(
        &self,
        track: AuditionTrack,
        user_agent: Option<&str>,
        headers: &[(String, String)],
    ) -> AppResult<PlaybackState> {
        if track.url.trim().is_empty() {
            return Err(AppError::InvalidInput(
                "Audition track URL is empty".to_string(),
            ));
        }

        let entry = OnlineQueueEntry {
            track: track.clone(),
            user_agent: user_agent.map(|s| s.to_string()),
            headers: headers.to_vec(),
        };

        {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if let Some(existing_idx) = st
                .online_queue
                .iter()
                .position(|item| item.track.url == track.url)
            {
                if let Some(slot) = st.online_queue.get_mut(existing_idx) {
                    *slot = entry;
                }
                st.online_queue_index = existing_idx;
            } else {
                st.online_queue = vec![entry];
                st.online_queue_index = 0;
            }
        }

        let idx = self
            .shared
            .state
            .lock()
            .map(|st| st.online_queue_index)
            .unwrap_or(0);
        load_online_queue_index(&self.shared, idx, false)
    }

    /// Load a multi-track online audition queue and start playing from `start_index`.
    pub fn play_audition_queue_with_headers(
        &self,
        tracks: Vec<AuditionTrack>,
        start_index: usize,
        user_agent: Option<&str>,
        headers: &[(String, String)],
    ) -> AppResult<PlaybackState> {
        if tracks.is_empty() {
            return Err(AppError::InvalidInput(
                "Online audition queue cannot be empty".to_string(),
            ));
        }
        let idx = start_index.min(tracks.len() - 1);
        let ua = user_agent.map(|s| s.to_string());
        let hdrs = headers.to_vec();
        let entries: Vec<OnlineQueueEntry> = tracks
            .into_iter()
            .map(|track| OnlineQueueEntry {
                track,
                user_agent: ua.clone(),
                headers: hdrs.clone(),
            })
            .collect();
        {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.online_queue = entries;
            st.online_queue_index = idx;
        }
        load_online_queue_index(&self.shared, idx, false)
    }

    pub fn toggle_play(&self) -> AppResult<PlaybackState> {
        let is_playing = self
            .shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?
            .playback
            .is_playing;
        if is_playing {
            self.pause()
        } else {
            self.resume()
        }
    }

    /// Idempotent resume for explicit SMTC `Play` buttons (no-op if already playing).
    pub fn resume_if_paused(&self) -> AppResult<PlaybackState> {
        let already_playing = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if st.playback.is_playing {
                Some(snapshot_playback_for_update(&self.shared, &st.playback))
            } else {
                None
            }
        };
        if let Some(snapshot) = already_playing {
            Ok(snapshot)
        } else {
            self.resume()
        }
    }

    /// Idempotent pause for explicit SMTC `Pause` buttons (no-op if already paused/stopped).
    pub fn pause_if_playing(&self) -> AppResult<PlaybackState> {
        let already_paused = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if !st.playback.is_playing {
                Some(snapshot_playback_for_update(&self.shared, &st.playback))
            } else {
                None
            }
        };
        if let Some(snapshot) = already_paused {
            Ok(snapshot)
        } else {
            self.pause()
        }
    }

    pub fn pause(&self) -> AppResult<PlaybackState> {
        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        let live_time_pos = if self.idle_release.is_released() {
            None
        } else {
            with_engine(&self.shared, |eng| {
                eng.set_paused(true)?;
                Ok(eng.get_property_f64("time-pos"))
            })?
        };
        let (snapshot, pause_bookmark_info) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.is_playing = false;
            let bm_info = if st.loaded_source.is_some() {
                if st.playback.is_audition {
                    let pos = live_time_pos
                        .filter(|p| p.is_finite() && *p >= 0.0)
                        .map(|p| {
                            if st.playback.duration_secs > 0.0 {
                                p.min(st.playback.duration_secs)
                            } else {
                                p
                            }
                        })
                        .unwrap_or_else(|| st.playback.position_secs.max(0.0));
                    st.playback.position_secs = pos;
                    st.loaded_source
                        .as_ref()
                        .map(|src| (src.clone(), pos, 0.0, None))
                } else if let Some(ref cur) = st.playback.current_track {
                    let base_start = if is_sacd_iso_track(cur) {
                        0.0
                    } else {
                        cur.start_secs.max(0.0)
                    };
                    let end_secs = cur.end_secs;
                    let src_path = if !cur.file_path.trim().is_empty() {
                        cur.file_path.clone()
                    } else {
                        st.loaded_disk_source
                            .clone()
                            .or_else(|| st.loaded_source.clone())
                            .unwrap_or_default()
                    };
                    let pos = live_time_pos
                        .filter(|p| p.is_finite())
                        .map(|abs_pos| (abs_pos - base_start).max(0.0))
                        .map(|rel| {
                            if st.playback.duration_secs > 0.0 {
                                rel.min(st.playback.duration_secs)
                            } else {
                                rel
                            }
                        })
                        .unwrap_or_else(|| st.playback.position_secs.max(0.0));
                    st.playback.position_secs = pos;
                    Some((src_path, pos, base_start, end_secs))
                } else {
                    None
                }
            } else {
                None
            };
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            (snapshot_playback_for_update(&self.shared, &st.playback), bm_info)
        };
        if let Some((file_path, pos, start_secs, end_secs)) = pause_bookmark_info {
            self.idle_release
                .notify_paused(unix_now_ms(), &file_path, pos, start_secs, end_secs);
        }
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        emit_progress(&self.shared, &make_progress_event(&snapshot));
        save_session_from_shared(&self.shared);
        Ok(snapshot)
    }

    pub fn resume(&self) -> AppResult<PlaybackState> {
        let resume_bookmark = if self.idle_release.is_released() {
            self.idle_release.take_resume_bookmark()
        } else {
            None
        };

        let (
            has_source,
            is_audition,
            online_non_empty,
            online_idx,
            queue_non_empty,
            q_idx,
            pending_restore_pos,
        ) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if resume_bookmark.is_some() {
                st.playback.idle_exclusive_released = false;
                st.loaded_source = None;
                st.file_loaded = false;
            }
            let pending_pos = if st.loaded_source.is_none() {
                resume_bookmark
                    .as_ref()
                    .map(|bm| bm.position_secs)
                    .or_else(|| st.pending_restore_position_secs.take())
                    .or_else(|| {
                        (st.playback.position_secs.is_finite() && st.playback.position_secs > 0.0)
                            .then_some(st.playback.position_secs)
                    })
            } else {
                None
            };
            (
                st.loaded_source.is_some(),
                st.playback.is_audition,
                !st.online_queue.is_empty(),
                st.online_queue_index,
                !st.playback.queue.is_empty(),
                st.playback.queue_index,
                pending_pos,
            )
        };

        if !has_source {
            let reload_res = if is_audition && online_non_empty {
                Some(load_online_queue_index_with_offset(
                    &self.shared,
                    online_idx,
                    false,
                    pending_restore_pos,
                ))
            } else if queue_non_empty {
                Some(load_queue_index_with_offset(
                    &self.shared,
                    q_idx,
                    false,
                    pending_restore_pos,
                ))
            } else {
                None
            };

            if let Some(res) = reload_res {
                if res.is_err() {
                    // Never lose the paused timestamp if re-acquiring the DAC failed!
                    if let Some(bm) = resume_bookmark {
                        let saved_pos = bm.position_secs;
                        self.idle_release.restore_bookmark(bm);
                        if let Ok(mut st) = self.shared.state.lock() {
                            st.playback.idle_exclusive_released = true;
                            st.playback.position_secs = saved_pos;
                            st.pending_restore_position_secs =
                                if saved_pos > 0.0 { Some(saved_pos) } else { None };
                        }
                    } else if let Some(saved_pos) = pending_restore_pos {
                        if let Ok(mut st) = self.shared.state.lock() {
                            st.playback.position_secs = saved_pos;
                            st.pending_restore_position_secs =
                                if saved_pos > 0.0 { Some(saved_pos) } else { None };
                        }
                    }
                }
                return res;
            }
        }

        self.idle_release.notify_playback_started();
        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        with_engine(&self.shared, |eng| eng.set_paused(false))?;
        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.idle_exclusive_released = false;
            if st.loaded_source.is_some() {
                st.playback.is_playing = true;
            }
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        emit_progress(&self.shared, &make_progress_event(&snapshot));
        save_session_from_shared(&self.shared);
        Ok(snapshot)
    }

    pub fn stop(&self) -> AppResult<PlaybackState> {
        self.shared.load_seq.fetch_add(1, Ordering::SeqCst);
        self.shared.wireless_lookahead.clear();
        self.idle_release.notify_stopped_or_track_changed();
        let should_anti_pop_drain = self
            .shared
            .state
            .lock()
            .map(|mut st| {
                st.pending_restore_position_secs = None;
                st.pending_seek_on_load_secs = None;
                let loaded = st.loaded_source.is_some();
                loaded
                    && st.playback.is_playing
                    && (gapless_cue::should_drain_before_switch(
                        st.prev_loaded_sample_rate,
                        0,
                        st.prev_loaded_is_dsd,
                        false,
                        st.anti_pop_drain_enabled,
                    ) || (st.anti_pop_drain_enabled && st.effective_wasapi_exclusive))
            })
            .unwrap_or(false);

        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        self.shared
            .needs_post_stop_drain
            .store(true, Ordering::Release);
        if self.is_engine_available() {
            stop_and_drain_engine_with_anti_pop(&self.shared, should_anti_pop_drain)?;
        }
        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.loaded_source = None;
            st.loaded_disk_source = None;
            st.file_loaded = false;
            st.pending_restore_position_secs = None;
            st.pending_seek_on_load_secs = None;
            st.last_deferred_prefetch_check = None;
            st.gapless_appended_index = None;
            st.gapless_target_playlist_pos = None;
            st.prev_loaded_sample_rate = 0;
            st.prev_loaded_channels = 0;
            st.prev_loaded_is_dsd = false;
            st.prev_loaded_dop_active = false;
            st.dop_fallback_forced_for_track = None;
            st.channel_guard_forced_for_track = None;
            st.lan_stream_retry_count = 0;
            st.last_lan_retry_track_id = None;
            st.lan_stream_resume_anchor_secs = 0.0;
            st.retry_stage = 0;
            st.dsd_filter_tier = 0;
            st.dsp_state.clear();
            st.decoder_name.clear();
            st.out_sample_rate = 0;
            st.out_format_raw.clear();
            st.out_channels = 0;
            st.playback.is_playing = false;
            st.playback.idle_exclusive_released = false;
            st.playback.position_secs = 0.0;
            st.playback.bitrate_kbps = 0;
            st.playback.buffering = false;
            st.playback.buffering_text = None;
            st.playback.playback_error = None;
            st.playback.ram_preload_active = false;
            st.playback.ram_preload_bytes = 0;
            st.playback.dop_active = false;
            st.playback.channel_guard_active = false;
            st.playback.channel_guard_note = None;
            st.playback.signal_path = AudioSignalPath::default();
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        emit_progress(&self.shared, &make_progress_event(&snapshot));
        Ok(snapshot)
    }

    /// Release any `libmpv` file handle and purge queue/playback references matching
    /// an album, track, or target file/directory paths before deleting from disk.
    pub fn release_for_library_delete(
        &self,
        album_id: Option<&str>,
        track_id: Option<&str>,
        target_paths: &[PathBuf],
    ) -> PlaybackState {
        let normalized_targets: Vec<String> = target_paths
            .iter()
            .map(|p| normalize_match_path(p))
            .filter(|s| !s.is_empty())
            .collect();

        let track_matches = |t: &LocalTrack| -> bool {
            album_id.is_some_and(|aid| t.album_id == aid)
                || track_id.is_some_and(|tid| t.id == tid)
                || path_matches_targets(&t.file_path, &normalized_targets)
                || t.cue_path
                    .as_deref()
                    .is_some_and(|cp| path_matches_targets(cp, &normalized_targets))
        };

        let should_stop = {
            let st = match self.shared.state.lock() {
                Ok(g) => g,
                Err(_) => return PlaybackState::default(),
            };
            if st.playback.is_audition {
                false
            } else {
                let loaded_matches = st
                    .loaded_source
                    .as_deref()
                    .is_some_and(|src| path_matches_targets(src, &normalized_targets))
                    || st
                        .loaded_disk_source
                        .as_deref()
                        .is_some_and(|src| path_matches_targets(src, &normalized_targets));
                let current_matches = st
                    .playback
                    .current_track
                    .as_ref()
                    .is_some_and(|t| track_matches(t));
                loaded_matches || current_matches
            }
        };

        if should_stop {
            self.shared.load_seq.fetch_add(1, Ordering::SeqCst);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            let _ = stop_and_drain_engine(&self.shared);
        }

        let (late_stop, clear_appended, snapshot) = {
            let mut st = match self.shared.state.lock() {
                Ok(g) => g,
                Err(_) => return PlaybackState::default(),
            };

            let prev_current_id = if !st.playback.is_audition {
                st.playback.current_track.as_ref().map(|t| t.id.clone())
            } else {
                None
            };

            let current_matched = !st.playback.is_audition
                && (st
                    .playback
                    .current_track
                    .as_ref()
                    .is_some_and(|t| track_matches(t))
                    || st
                        .loaded_source
                        .as_deref()
                        .is_some_and(|src| path_matches_targets(src, &normalized_targets))
                    || st
                        .loaded_disk_source
                        .as_deref()
                        .is_some_and(|src| path_matches_targets(src, &normalized_targets)));

            let had_appended = st.gapless_appended_index.is_some();
            let prev_len = st.playback.queue.len();
            st.playback.queue.retain(|t| !track_matches(t));
            let queue_changed = st.playback.queue.len() != prev_len;
            if queue_changed {
                bump_playback_queue_revision(&self.shared, &mut st);
            }

            if queue_changed || current_matched {
                st.gapless_appended_index = None;
                st.gapless_target_playlist_pos = None;
            }

            if current_matched {
                self.shared.load_seq.fetch_add(1, Ordering::SeqCst);
                self.idle_release.notify_stopped_or_track_changed();
                st.loaded_source = None;
                st.loaded_disk_source = None;
                st.file_loaded = false;
                st.is_network_stream = false;
                st.stream_started_at = None;
                st.last_boundary_advance_at = None;
                st.pending_restore_position_secs = None;
                st.pending_seek_on_load_secs = None;
                st.last_deferred_prefetch_check = None;
                st.prev_loaded_sample_rate = 0;
                st.prev_loaded_channels = 0;
                st.prev_loaded_is_dsd = false;
                st.prev_loaded_dop_active = false;
                st.dop_fallback_forced_for_track = None;
                st.channel_guard_forced_for_track = None;
                st.retry_stage = 0;
                st.dsd_filter_tier = 0;
                st.dsp_state.clear();
                st.decoder_name.clear();
                st.out_sample_rate = 0;
                st.out_format_raw.clear();
                st.out_channels = 0;
                st.playback.is_playing = false;
                st.playback.idle_exclusive_released = false;
                st.playback.position_secs = 0.0;
                st.playback.duration_secs = 0.0;
                st.playback.current_track = None;
                st.playback.codec_info.clear();
                st.playback.sample_rate = 0;
                st.playback.bit_depth = 0;
                st.playback.bitrate_kbps = 0;
                st.playback.queue_index = 0;
                st.playback.buffering = false;
                st.playback.buffering_text = None;
                st.playback.playback_error = None;
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
                st.playback.dop_active = false;
                st.playback.channel_guard_active = false;
                st.playback.channel_guard_note = None;
                st.playback.signal_path = AudioSignalPath::default();
                refresh_signal_path(&mut st);
            } else if st.playback.queue.is_empty() {
                st.playback.queue_index = 0;
            } else if let Some(cur_id) = prev_current_id {
                if let Some(new_idx) = st.playback.queue.iter().position(|t| t.id == cur_id) {
                    st.playback.queue_index = new_idx;
                } else {
                    st.playback.queue_index =
                        st.playback.queue_index.min(st.playback.queue.len() - 1);
                }
            } else {
                st.playback.queue_index = st.playback.queue_index.min(st.playback.queue.len() - 1);
            }

            if current_matched || should_stop {
                self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            }

            (
                !should_stop && current_matched,
                !should_stop && !current_matched && had_appended && queue_changed,
                snapshot_playback_for_update(&self.shared, &st.playback),
            )
        };

        if late_stop {
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            let _ = stop_and_drain_engine(&self.shared);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        } else if clear_appended {
            let _ = with_engine(&self.shared, |eng| eng.clear_appended_playlist());
        }

        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        snapshot
    }

    pub fn next_track(&self) -> AppResult<PlaybackState> {
        enum NextTarget {
            None(PlaybackState),
            Online(usize),
            Local(usize),
        }

        let target = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if st.playback.is_audition {
                if st.online_queue.len() > 1 {
                    let len = st.online_queue.len();
                    let cur = st.online_queue_index.min(len - 1);
                    let next = if st.playback.loop_mode == "shuffle" {
                        pick_shuffle_index(&mut st.rng_state, len, cur)
                    } else {
                        (cur + 1) % len
                    };
                    NextTarget::Online(next)
                } else {
                    NextTarget::None(snapshot_playback_for_update(&self.shared, &st.playback))
                }
            } else if st.playback.queue.is_empty() {
                NextTarget::None(snapshot_playback_for_update(&self.shared, &st.playback))
            } else {
                let len = st.playback.queue.len();
                let cur_idx = st.playback.queue_index;
                let next_idx = if st.playback.loop_mode == "shuffle" && len > 1 {
                    pick_shuffle_index(&mut st.rng_state, len, cur_idx)
                } else {
                    (cur_idx + 1) % len
                };
                NextTarget::Local(next_idx)
            }
        };

        match target {
            NextTarget::None(state) => Ok(state),
            NextTarget::Online(idx) => load_online_queue_index(&self.shared, idx, true),
            NextTarget::Local(idx) => load_queue_index(&self.shared, idx, true),
        }
    }

    pub fn prev_track(&self) -> AppResult<PlaybackState> {
        enum PrevTarget {
            None(PlaybackState),
            Restart,
            Online(usize),
            Local(usize),
        }

        let target = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if st.playback.is_audition {
                if st.playback.position_secs > 3.0 && st.online_queue.len() <= 1 {
                    PrevTarget::Restart
                } else if st.online_queue.len() > 1 {
                    let len = st.online_queue.len();
                    let cur = st.online_queue_index.min(len - 1);
                    let prev = if cur == 0 { len - 1 } else { cur - 1 };
                    if st.playback.position_secs > 3.0 {
                        PrevTarget::Restart
                    } else {
                        PrevTarget::Online(prev)
                    }
                } else {
                    PrevTarget::None(snapshot_playback_for_update(&self.shared, &st.playback))
                }
            } else if st.playback.queue.is_empty() {
                PrevTarget::None(snapshot_playback_for_update(&self.shared, &st.playback))
            } else {
                let len = st.playback.queue.len();
                let prev = if st.playback.queue_index == 0 {
                    len - 1
                } else {
                    st.playback.queue_index - 1
                };
                if st.playback.position_secs > 3.0 {
                    PrevTarget::Restart
                } else {
                    PrevTarget::Local(prev)
                }
            }
        };

        match target {
            PrevTarget::None(state) => Ok(state),
            PrevTarget::Restart => self.seek(0.0),
            PrevTarget::Online(idx) => load_online_queue_index(&self.shared, idx, true),
            PrevTarget::Local(idx) => load_queue_index(&self.shared, idx, true),
        }
    }

    /// Seek within the active track. Automatically translates virtual `.cue` track offsets:
    /// actual mpv timestamp = `track.start_secs + clamped_position_secs`.
    pub fn seek(&self, position_secs: f64) -> AppResult<PlaybackState> {
        if !position_secs.is_finite() {
            return Err(AppError::InvalidInput(
                "Seek position must be a finite timestamp".to_string(),
            ));
        }

        let (has_loaded_source, mpv_target, clamped_relative) = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let max_dur = if st.playback.duration_secs.is_finite() {
                st.playback.duration_secs.max(0.0)
            } else {
                0.0
            };
            let rel = if max_dur > 0.0 {
                position_secs.clamp(0.0, max_dur)
            } else {
                position_secs.max(0.0)
            };
            let base_offset = if !st.playback.is_audition {
                st.playback
                    .current_track
                    .as_ref()
                    .filter(|t| !is_sacd_iso_track(t))
                    .map(|t| t.start_secs.max(0.0))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            (st.loaded_source.is_some(), base_offset + rel, rel)
        };

        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        if has_loaded_source {
            with_engine(&self.shared, |eng| eng.seek_absolute(mpv_target))?;
        }
        self.idle_release.update_suspended_seek(clamped_relative);

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.position_secs = clamped_relative;
            st.last_boundary_advance_at = None;
            if has_loaded_source && !st.file_loaded {
                st.pending_seek_on_load_secs = Some(mpv_target);
            } else if !has_loaded_source
                && (st.playback.current_track.is_some() || st.playback.audition_track.is_some())
            {
                st.pending_restore_position_secs =
                    if clamped_relative > 0.0 { Some(clamped_relative) } else { None };
            }
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        emit_progress(&self.shared, &make_progress_event(&snapshot));
        Ok(snapshot)
    }

    pub fn set_volume(&self, volume: u8) -> AppResult<PlaybackState> {
        let clamped = volume.min(100);
        let lock_unity_gain = self
            .shared
            .state
            .lock()
            .map(|st| st.playback.bit_perfect_mode || st.playback.dop_active)
            .unwrap_or(false);
        let engine_vol = if lock_unity_gain { 100.0 } else { clamped as f64 };
        with_engine(&self.shared, |eng| eng.set_volume(engine_vol))?;
        let (should_unmute, snapshot) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.volume = clamped;
            let unmute = clamped > 0 && st.playback.muted;
            if unmute {
                st.playback.muted = false;
            }
            refresh_signal_path(&mut st);
            (unmute, snapshot_playback_for_update(&self.shared, &st.playback))
        };
        if should_unmute {
            let _ = with_engine(&self.shared, |eng| eng.set_muted(false));
        }
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    pub fn set_muted(&self, muted: bool) -> AppResult<PlaybackState> {
        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        with_engine(&self.shared, |eng| eng.set_muted(muted))?;
        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.muted = muted;
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    pub fn set_loop_mode(&self, mode: &str) -> AppResult<PlaybackState> {
        let normalized = match mode.trim().to_ascii_lowercase().as_str() {
            "list" => "list",
            "one" => "one",
            "shuffle" => "shuffle",
            other => {
                return Err(AppError::InvalidInput(format!(
                    "Invalid loop mode '{}': expected 'list', 'one', or 'shuffle'",
                    other
                )));
            }
        };

        clear_gapless_lookahead(&self.shared);

        let (snapshot, current_gen) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.loop_mode = normalized.to_string();
            (
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
            )
        };
        emit_state(&self.shared, &snapshot);
        save_session_from_shared(&self.shared);
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    fn resolve_incoming_tracks(
        &self,
        track_ids: Vec<String>,
        inline_tracks: Option<Vec<LocalTrack>>,
    ) -> AppResult<Vec<LocalTrack>> {
        let mut resolved = Vec::new();
        let mut seen = HashSet::new();

        if let Some(inline) = inline_tracks {
            if !inline.is_empty() {
                if track_ids.is_empty() {
                    for tr in inline {
                        if seen.insert(tr.id.clone()) {
                            resolved.push(tr);
                        }
                    }
                    return Ok(resolved);
                }
                let by_id: HashMap<String, LocalTrack> = inline
                    .into_iter()
                    .map(|t| (t.id.clone(), t))
                    .collect();
                for id in &track_ids {
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    if let Some(tr) = by_id.get(id) {
                        resolved.push(tr.clone());
                    } else if !is_in_memory_queue_track_id(id) {
                        if let Some(tr) = self.shared.db.get_local_track(id)? {
                            resolved.push(tr);
                        }
                    }
                }
                return Ok(resolved);
            }
        }

        for id in track_ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            if is_in_memory_queue_track_id(&id) {
                if let Ok(st) = self.shared.state.lock() {
                    if let Some(existing) = st.playback.queue.iter().find(|t| t.id == id) {
                        resolved.push(existing.clone());
                    }
                }
            } else if let Some(tr) = self.shared.db.get_local_track(&id)? {
                resolved.push(tr);
            }
        }

        Ok(resolved)
    }

    pub fn play_next(
        &self,
        track_ids: Vec<String>,
        inline_tracks: Option<Vec<LocalTrack>>,
    ) -> AppResult<PlaybackState> {
        let incoming = self.resolve_incoming_tracks(track_ids, inline_tracks)?;
        clear_gapless_lookahead(&self.shared);

        let (start_index_opt, snapshot_opt, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let outcome = {
                let pb = &mut st.playback;
                queue_ops::insert_play_next(
                    &mut pb.queue,
                    &mut pb.queue_index,
                    incoming,
                )
            };
            match outcome {
                QueueInsertOutcome::ShouldStartAt(start_idx) => {
                    st.playback.is_audition = false;
                    st.playback.audition_track = None;
                    bump_playback_queue_revision(&self.shared, &mut st);
                    (
                        Some(start_idx),
                        None,
                        self.shared.state_gen.load(Ordering::SeqCst),
                        start_idx,
                    )
                }
                QueueInsertOutcome::UpdatedInPlace { inserted_count } => {
                    if inserted_count > 0 {
                        bump_playback_queue_revision(&self.shared, &mut st);
                    }
                    (
                        None,
                        Some(snapshot_playback_for_update(&self.shared, &st.playback)),
                        self.shared.state_gen.load(Ordering::SeqCst),
                        st.playback.queue_index,
                    )
                }
            }
        };

        if let Some(start_idx) = start_index_opt {
            return load_queue_index(&self.shared, start_idx, false);
        }

        let snapshot = snapshot_opt.unwrap_or_else(|| self.snapshot_current_for_update());
        emit_state(&self.shared, &snapshot);
        save_session_from_shared(&self.shared);
        warm_ram_lookahead_for_next(&self.shared, cur_index);
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn append_queue(
        &self,
        track_ids: Vec<String>,
        inline_tracks: Option<Vec<LocalTrack>>,
    ) -> AppResult<PlaybackState> {
        let incoming = self.resolve_incoming_tracks(track_ids, inline_tracks)?;
        clear_gapless_lookahead(&self.shared);

        let (start_index_opt, snapshot_opt, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let outcome = {
                let pb = &mut st.playback;
                queue_ops::append_to_queue(
                    &mut pb.queue,
                    &mut pb.queue_index,
                    incoming,
                )
            };
            match outcome {
                QueueInsertOutcome::ShouldStartAt(start_idx) => {
                    st.playback.is_audition = false;
                    st.playback.audition_track = None;
                    bump_playback_queue_revision(&self.shared, &mut st);
                    (
                        Some(start_idx),
                        None,
                        self.shared.state_gen.load(Ordering::SeqCst),
                        start_idx,
                    )
                }
                QueueInsertOutcome::UpdatedInPlace { inserted_count } => {
                    if inserted_count > 0 {
                        bump_playback_queue_revision(&self.shared, &mut st);
                    }
                    (
                        None,
                        Some(snapshot_playback_for_update(&self.shared, &st.playback)),
                        self.shared.state_gen.load(Ordering::SeqCst),
                        st.playback.queue_index,
                    )
                }
            }
        };

        if let Some(start_idx) = start_index_opt {
            return load_queue_index(&self.shared, start_idx, false);
        }

        let snapshot = snapshot_opt.unwrap_or_else(|| self.snapshot_current_for_update());
        emit_state(&self.shared, &snapshot);
        save_session_from_shared(&self.shared);
        warm_ram_lookahead_for_next(&self.shared, cur_index);
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn remove_queue_index(&self, index: usize) -> AppResult<PlaybackState> {
        clear_gapless_lookahead(&self.shared);

        enum RemoveFollowup {
            Noop(PlaybackState),
            Emptied,
            PlayIndex(usize),
            StoppedSwap(PlaybackState, bool),
            UpdatedOther(PlaybackState, u64, usize),
        }

        let followup = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let outcome = {
                let pb = &mut st.playback;
                queue_ops::remove_at_index(
                    &mut pb.queue,
                    &mut pb.queue_index,
                    index,
                )
            };
            match outcome {
                QueueRemoveOutcome::OutOfBounds => RemoveFollowup::Noop(
                    snapshot_playback_for_update(&self.shared, &st.playback),
                ),
                QueueRemoveOutcome::QueueEmptied => {
                    bump_playback_queue_revision(&self.shared, &mut st);
                    RemoveFollowup::Emptied
                }
                QueueRemoveOutcome::RemovedActivePlayIndex(next_idx) => {
                    bump_playback_queue_revision(&self.shared, &mut st);
                    if !st.playback.is_audition && st.loaded_source.is_some() && st.playback.is_playing
                    {
                        RemoveFollowup::PlayIndex(next_idx)
                    } else if !st.playback.is_audition {
                        self.idle_release.notify_stopped_or_track_changed();
                        let had_loaded = st.loaded_source.is_some();
                        st.loaded_source = None;
                        st.loaded_disk_source = None;
                        st.file_loaded = false;
                        st.pending_restore_position_secs = None;
                        st.pending_seek_on_load_secs = None;
                        st.prev_loaded_sample_rate = 0;
                        st.prev_loaded_channels = 0;
                        st.prev_loaded_is_dsd = false;
                        st.prev_loaded_dop_active = false;
                        st.dop_fallback_forced_for_track = None;
                        st.channel_guard_forced_for_track = None;
                        st.playback.is_playing = false;
                        st.playback.idle_exclusive_released = false;
                        st.playback.position_secs = 0.0;
                        st.playback.ram_preload_active = false;
                        st.playback.ram_preload_bytes = 0;
                        st.playback.dop_active = false;
                        st.playback.channel_guard_active = false;
                        st.playback.channel_guard_note = None;
                        if let Some(next_track) = st.playback.queue.get(next_idx).cloned() {
                            st.playback.duration_secs = next_track.duration_secs;
                            st.playback.sample_rate = next_track.sample_rate;
                            st.playback.bit_depth = next_track.bit_depth;
                            st.playback.channels = next_track.channels;
                            st.playback.bitrate_kbps = next_track.bitrate_kbps;
                            st.playback.codec_info = format_codec_badge(
                                &next_track.format,
                                next_track.sample_rate,
                                next_track.bit_depth,
                                next_track.channels,
                            );
                            st.playback.current_track = Some(next_track);
                        } else {
                            st.playback.current_track = None;
                        }
                        st.playback.signal_path = AudioSignalPath::default();
                        refresh_signal_path(&mut st);
                        RemoveFollowup::StoppedSwap(
                            snapshot_playback_for_update(&self.shared, &st.playback),
                            had_loaded,
                        )
                    } else {
                        RemoveFollowup::UpdatedOther(
                            snapshot_playback_for_update(&self.shared, &st.playback),
                            self.shared.state_gen.load(Ordering::SeqCst),
                            st.playback.queue_index,
                        )
                    }
                }
                QueueRemoveOutcome::RemovedOther => {
                    bump_playback_queue_revision(&self.shared, &mut st);
                    RemoveFollowup::UpdatedOther(
                        snapshot_playback_for_update(&self.shared, &st.playback),
                        self.shared.state_gen.load(Ordering::SeqCst),
                        st.playback.queue_index,
                    )
                }
            }
        };

        match followup {
            RemoveFollowup::Noop(snapshot) => Ok(snapshot),
            RemoveFollowup::Emptied => self.clear_queue(),
            RemoveFollowup::PlayIndex(next_idx) => load_queue_index(&self.shared, next_idx, true),
            RemoveFollowup::StoppedSwap(snapshot, had_loaded) => {
                if had_loaded && self.is_engine_available() {
                    self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                    let _ = stop_and_drain_engine(&self.shared);
                    self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                }
                wake_poller(&self.shared);
                emit_state(&self.shared, &snapshot);
                emit_progress(&self.shared, &make_progress_event(&snapshot));
                save_session_from_shared(&self.shared);
                Ok(snapshot)
            }
            RemoveFollowup::UpdatedOther(snapshot, current_gen, cur_index) => {
                emit_state(&self.shared, &snapshot);
                save_session_from_shared(&self.shared);
                warm_ram_lookahead_for_next(&self.shared, cur_index);
                stage_gapless_next_if_eligible(&self.shared, current_gen);
                Ok(snapshot)
            }
        }
    }

    pub fn move_queue_item(&self, from_index: usize, to_index: usize) -> AppResult<PlaybackState> {
        clear_gapless_lookahead(&self.shared);

        let (moved, snapshot, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let moved = {
                let pb = &mut st.playback;
                queue_ops::move_queue_item(
                    &mut pb.queue,
                    &mut pb.queue_index,
                    from_index,
                    to_index,
                )
            };
            if moved {
                bump_playback_queue_revision(&self.shared, &mut st);
            }
            (
                moved,
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
                st.playback.queue_index,
            )
        };

        if moved {
            emit_state(&self.shared, &snapshot);
            save_session_from_shared(&self.shared);
            warm_ram_lookahead_for_next(&self.shared, cur_index);
            stage_gapless_next_if_eligible(&self.shared, current_gen);
        }

        Ok(snapshot)
    }

    pub fn remove_queue_indices(&self, indices: &[usize]) -> AppResult<PlaybackState> {
        if indices.is_empty() {
            return Ok(self.snapshot_current_for_update());
        }
        clear_gapless_lookahead(&self.shared);

        enum RemoveBatchFollowup {
            Noop(PlaybackState, u64),
            Emptied,
            PlayIndex(usize),
            StoppedSwap(PlaybackState, bool),
            UpdatedKeepActive(PlaybackState, u64, usize),
        }

        let followup = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let outcome = {
                let pb = &mut st.playback;
                remove_indices_batch(&mut pb.queue, &mut pb.queue_index, indices)
            };
            match outcome {
                QueueBatchRemoveOutcome::Noop => RemoveBatchFollowup::Noop(
                    snapshot_playback_for_update(&self.shared, &st.playback),
                    self.shared.state_gen.load(Ordering::SeqCst),
                ),
                QueueBatchRemoveOutcome::QueueEmptied { .. } => {
                    bump_playback_queue_revision(&self.shared, &mut st);
                    RemoveBatchFollowup::Emptied
                }
                QueueBatchRemoveOutcome::RemovedActivePlayIndex { next_index, .. } => {
                    bump_playback_queue_revision(&self.shared, &mut st);
                    if !st.playback.is_audition
                        && st.loaded_source.is_some()
                        && st.playback.is_playing
                    {
                        RemoveBatchFollowup::PlayIndex(next_index)
                    } else if !st.playback.is_audition {
                        self.idle_release.notify_stopped_or_track_changed();
                        let had_loaded = st.loaded_source.is_some();
                        st.loaded_source = None;
                        st.loaded_disk_source = None;
                        st.file_loaded = false;
                        st.pending_restore_position_secs = None;
                        st.pending_seek_on_load_secs = None;
                        st.prev_loaded_sample_rate = 0;
                        st.prev_loaded_channels = 0;
                        st.prev_loaded_is_dsd = false;
                        st.prev_loaded_dop_active = false;
                        st.dop_fallback_forced_for_track = None;
                        st.channel_guard_forced_for_track = None;
                        st.playback.is_playing = false;
                        st.playback.idle_exclusive_released = false;
                        st.playback.position_secs = 0.0;
                        st.playback.ram_preload_active = false;
                        st.playback.ram_preload_bytes = 0;
                        st.playback.dop_active = false;
                        st.playback.channel_guard_active = false;
                        st.playback.channel_guard_note = None;
                        if let Some(next_track) = st.playback.queue.get(next_index).cloned() {
                            st.playback.duration_secs = next_track.duration_secs;
                            st.playback.sample_rate = next_track.sample_rate;
                            st.playback.bit_depth = next_track.bit_depth;
                            st.playback.channels = next_track.channels;
                            st.playback.bitrate_kbps = next_track.bitrate_kbps;
                            st.playback.codec_info = format_codec_badge(
                                &next_track.format,
                                next_track.sample_rate,
                                next_track.bit_depth,
                                next_track.channels,
                            );
                            st.playback.current_track = Some(next_track);
                        } else {
                            st.playback.current_track = None;
                        }
                        st.playback.signal_path = AudioSignalPath::default();
                        refresh_signal_path(&mut st);
                        RemoveBatchFollowup::StoppedSwap(
                            snapshot_playback_for_update(&self.shared, &st.playback),
                            had_loaded,
                        )
                    } else {
                        RemoveBatchFollowup::UpdatedKeepActive(
                            snapshot_playback_for_update(&self.shared, &st.playback),
                            self.shared.state_gen.load(Ordering::SeqCst),
                            st.playback.queue_index,
                        )
                    }
                }
                QueueBatchRemoveOutcome::UpdatedKeepActive { .. } => {
                    bump_playback_queue_revision(&self.shared, &mut st);
                    RemoveBatchFollowup::UpdatedKeepActive(
                        snapshot_playback_for_update(&self.shared, &st.playback),
                        self.shared.state_gen.load(Ordering::SeqCst),
                        st.playback.queue_index,
                    )
                }
            }
        };

        match followup {
            RemoveBatchFollowup::Noop(snapshot, current_gen) => {
                stage_gapless_next_if_eligible(&self.shared, current_gen);
                Ok(snapshot)
            }
            RemoveBatchFollowup::Emptied => self.clear_queue(),
            RemoveBatchFollowup::PlayIndex(next_idx) => {
                load_queue_index(&self.shared, next_idx, true)
            }
            RemoveBatchFollowup::StoppedSwap(snapshot, had_loaded) => {
                if had_loaded && self.is_engine_available() {
                    self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                    let _ = stop_and_drain_engine(&self.shared);
                    self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                }
                wake_poller(&self.shared);
                emit_state(&self.shared, &snapshot);
                emit_progress(&self.shared, &make_progress_event(&snapshot));
                save_session_from_shared(&self.shared);
                Ok(snapshot)
            }
            RemoveBatchFollowup::UpdatedKeepActive(snapshot, current_gen, cur_index) => {
                emit_state(&self.shared, &snapshot);
                save_session_from_shared(&self.shared);
                warm_ram_lookahead_for_next(&self.shared, cur_index);
                stage_gapless_next_if_eligible(&self.shared, current_gen);
                Ok(snapshot)
            }
        }
    }

    pub fn promote_queue_indices(&self, indices: &[usize]) -> AppResult<PlaybackState> {
        if indices.is_empty() {
            return Ok(self.snapshot_current_for_update());
        }
        clear_gapless_lookahead(&self.shared);

        let (moved, snapshot, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let moved_count = {
                let pb = &mut st.playback;
                promote_indices_play_next(&mut pb.queue, &mut pb.queue_index, indices)
            };
            if moved_count > 0 {
                bump_playback_queue_revision(&self.shared, &mut st);
            }
            (
                moved_count > 0,
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
                st.playback.queue_index,
            )
        };

        if moved {
            emit_state(&self.shared, &snapshot);
            save_session_from_shared(&self.shared);
            warm_ram_lookahead_for_next(&self.shared, cur_index);
        }
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn deduplicate_queue(&self) -> AppResult<PlaybackState> {
        clear_gapless_lookahead(&self.shared);

        let (removed, snapshot, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let removed_count = {
                let pb = &mut st.playback;
                deduplicate_queue_preserving_active(&mut pb.queue, &mut pb.queue_index)
            };
            if removed_count > 0 {
                bump_playback_queue_revision(&self.shared, &mut st);
            }
            (
                removed_count > 0,
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
                st.playback.queue_index,
            )
        };

        if removed {
            emit_state(&self.shared, &snapshot);
            save_session_from_shared(&self.shared);
            warm_ram_lookahead_for_next(&self.shared, cur_index);
        }
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn clear_played_queue(&self) -> AppResult<PlaybackState> {
        clear_gapless_lookahead(&self.shared);

        let (cleared, snapshot, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let cleared_count = {
                let pb = &mut st.playback;
                clear_played_before_active(&mut pb.queue, &mut pb.queue_index)
            };
            if cleared_count > 0 {
                bump_playback_queue_revision(&self.shared, &mut st);
            }
            (
                cleared_count > 0,
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
                st.playback.queue_index,
            )
        };

        if cleared {
            emit_state(&self.shared, &snapshot);
            save_session_from_shared(&self.shared);
            warm_ram_lookahead_for_next(&self.shared, cur_index);
        }
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn group_queue_by_clock_domain(&self) -> AppResult<PlaybackState> {
        clear_gapless_lookahead(&self.shared);

        let (changed, snapshot, current_gen, cur_index) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let (_switches_before, _switches_after, moved_slots) = {
                let pb = &mut st.playback;
                group_upcoming_by_clock_domain(&mut pb.queue, pb.queue_index)
            };
            if moved_slots > 0 {
                bump_playback_queue_revision(&self.shared, &mut st);
            }
            (
                moved_slots > 0,
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
                st.playback.queue_index,
            )
        };

        if changed {
            emit_state(&self.shared, &snapshot);
            save_session_from_shared(&self.shared);
            warm_ram_lookahead_for_next(&self.shared, cur_index);
        }
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn clear_queue(&self) -> AppResult<PlaybackState> {
        self.shared.load_seq.fetch_add(1, Ordering::SeqCst);
        self.shared.wireless_lookahead.clear();
        self.idle_release.notify_stopped_or_track_changed();
        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        if self.is_engine_available() {
            let _ = stop_and_drain_engine(&self.shared);
        }

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.loaded_source = None;
            st.loaded_disk_source = None;
            st.file_loaded = false;
            st.is_network_stream = false;
            st.stream_started_at = None;
            st.online_queue.clear();
            st.online_queue_index = 0;
            st.last_boundary_advance_at = None;
            st.pending_restore_position_secs = None;
            st.pending_seek_on_load_secs = None;
            st.last_deferred_prefetch_check = None;
            st.gapless_appended_index = None;
            st.gapless_target_playlist_pos = None;
            st.prev_loaded_sample_rate = 0;
            st.prev_loaded_channels = 0;
            st.prev_loaded_is_dsd = false;
            st.prev_loaded_dop_active = false;
            st.dop_fallback_forced_for_track = None;
            st.channel_guard_forced_for_track = None;
            st.lan_stream_retry_count = 0;
            st.last_lan_retry_track_id = None;
            st.lan_stream_resume_anchor_secs = 0.0;
            st.retry_stage = 0;
            st.dsd_filter_tier = 0;
            st.dsp_state.clear();
            st.decoder_name.clear();
            st.out_sample_rate = 0;
            st.out_format_raw.clear();
            st.out_channels = 0;
            st.playback.queue.clear();
            st.playback.queue_index = 0;
            bump_playback_queue_revision(&self.shared, &mut st);
            st.playback.current_track = None;
            st.playback.audition_track = None;
            st.playback.is_audition = false;
            st.playback.is_playing = false;
            st.playback.idle_exclusive_released = false;
            st.playback.position_secs = 0.0;
            st.playback.duration_secs = 0.0;
            st.playback.codec_info.clear();
            st.playback.sample_rate = 0;
            st.playback.bit_depth = 0;
            st.playback.bitrate_kbps = 0;
            st.playback.buffering = false;
            st.playback.buffering_text = None;
            st.playback.playback_error = None;
            st.playback.ram_preload_active = false;
            st.playback.ram_preload_bytes = 0;
            st.playback.dop_active = false;
            st.playback.channel_guard_active = false;
            st.playback.channel_guard_note = None;
            st.playback.signal_path = AudioSignalPath::default();
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };

        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        emit_progress(&self.shared, &make_progress_event(&snapshot));
        Ok(snapshot)
    }

    pub fn set_graceful_stop_mode(&self, mode: &str) -> AppResult<PlaybackState> {
        self.set_graceful_stop_options(mode, None)
    }

    pub fn set_graceful_stop_options(
        &self,
        mode: &str,
        wait_track_end: Option<bool>,
    ) -> AppResult<PlaybackState> {
        clear_gapless_lookahead(&self.shared);

        let (snapshot, current_gen) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.graceful_stop
                .set_mode_with_options(mode, wait_track_end, Utc::now().timestamp());
            st.playback.graceful_stop_mode = st.graceful_stop.mode().to_string();
            st.playback.graceful_stop_target_at = st.graceful_stop.target_at();
            st.playback.graceful_stop_wait_track_end = st.graceful_stop.wait_for_track_end();
            (
                snapshot_playback_for_update(&self.shared, &st.playback),
                self.shared.state_gen.load(Ordering::SeqCst),
            )
        };

        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        stage_gapless_next_if_eligible(&self.shared, current_gen);
        Ok(snapshot)
    }

    pub fn set_ram_preload_max_mb(&self, max_mb: u32) -> AppResult<PlaybackState> {
        let normalized = ram_buffer::normalize_ram_preload_max_mb(max_mb);
        if let Some(ref rc) = self.shared.ram_cache {
            rc.set_max_mb(normalized);
        }

        if let Ok(mut settings) = self.shared.db.get_settings() {
            settings.ram_preload_max_mb = normalized;
            let _ = self.shared.db.save_settings(&settings);
        }

        let reload_from_disk = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let was_streaming_ram = normalized == 0
                && st.playback.ram_preload_active
                && !st.playback.is_audition
                && st.loaded_disk_source.is_some();
            if normalized == 0 {
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
            }
            if was_streaming_ram {
                if st.playback.is_playing {
                    Some((st.playback.queue_index, st.playback.position_secs))
                } else {
                    let pos = st.playback.position_secs;
                    st.loaded_source = None;
                    st.file_loaded = false;
                    st.pending_seek_on_load_secs = None;
                    st.pending_restore_position_secs = if pos > 0.0 { Some(pos) } else { None };
                    self.shared
                        .needs_post_stop_drain
                        .store(true, Ordering::Release);
                    None
                }
            } else {
                None
            }
        };

        if let Some((q_idx, cur_pos)) = reload_from_disk {
            if self.is_engine_available() {
                return load_queue_index_with_offset(&self.shared, q_idx, true, Some(cur_pos));
            }
        }

        let snapshot = self.snapshot_current_for_update();
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    pub fn set_anti_pop_drain_enabled(&self, enabled: bool) {
        if let Ok(mut st) = self.shared.state.lock() {
            st.anti_pop_drain_enabled = enabled;
        }
    }

    /// Enable or disable automatic WASAPI Exclusive endpoint lock release after pausing >= 3s.
    pub fn set_release_exclusive_on_pause(&self, enabled: bool) -> AppResult<PlaybackState> {
        self.idle_release.set_enabled(enabled);
        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.idle_exclusive_released = self.idle_release.is_released();
            if enabled
                && !st.playback.is_playing
                && st.loaded_source.is_some()
                && !self.idle_release.is_released()
            {
                if st.playback.is_audition {
                    if let Some(ref src) = st.loaded_source {
                        self.idle_release.notify_paused(
                            unix_now_ms(),
                            src,
                            st.playback.position_secs,
                            0.0,
                            None,
                        );
                    }
                } else if let Some(ref cur) = st.playback.current_track {
                    let base_start = if is_sacd_iso_track(cur) {
                        0.0
                    } else {
                        cur.start_secs.max(0.0)
                    };
                    let src_path = if !cur.file_path.trim().is_empty() {
                        cur.file_path.as_str()
                    } else {
                        st.loaded_disk_source
                            .as_deref()
                            .or(st.loaded_source.as_deref())
                            .unwrap_or("")
                    };
                    self.idle_release.notify_paused(
                        unix_now_ms(),
                        src_path,
                        st.playback.position_secs,
                        base_start,
                        cur.end_secs,
                    );
                }
            }
            snapshot_playback_for_update(&self.shared, &st.playback)
        };
        if let Ok(mut settings) = self.shared.db.get_settings() {
            if settings.release_exclusive_on_pause != enabled {
                settings.release_exclusive_on_pause = enabled;
                let _ = self.shared.db.save_settings(&settings);
            }
        }
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    /// Synchronize all live audio engine settings from a saved `AppSettings` payload.
    pub fn apply_audio_settings(&self, settings: &AppSettings) -> AppResult<PlaybackState> {
        self.set_anti_pop_drain_enabled(settings.anti_pop_drain_enabled);
        let _ = self.set_ram_preload_max_mb(settings.ram_preload_max_mb);
        let _ = self.set_channel_guard(settings.channel_guard_enabled);
        let _ = self.apply_audiophile_settings(
            settings.auto_switch_usb_dac,
            settings.dac_lock_delay_ms,
            settings.dsd_target_sample_rate,
        );
        self.set_release_exclusive_on_pause(settings.release_exclusive_on_pause)
    }

    /// Switch DSD output mode (`"pcm"` SoX 28-bit linear-phase conversion vs `"native"` DoP/direct),
    /// persist to `AppSettings`, update live state, and re-apply `af` or DoP loopback immediately if playing DSD.
    pub fn set_dsd_output_mode(&self, mode: &str) -> AppResult<PlaybackState> {
        let normalized = normalize_dsd_output_mode(mode);

        let (
            is_dsd_active,
            was_playing,
            was_dop_active,
            cur_index,
            cur_pos,
            dsd_target_sample_rate,
            should_now_dop,
        ) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.dsd_output_mode = normalized.to_string();
            st.dop_fallback_forced_for_track = None;
            let active_dsd = st.loaded_source.is_some()
                && !st.playback.is_audition
                && st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                    .unwrap_or(false);
            let active_is_usb_dac = st
                .cached_live_devices
                .iter()
                .find(|d| d.id == st.playback.active_audio_device)
                .map(|d| d.is_usb_dac)
                .unwrap_or(false);
            let now_dop = active_dsd
                && self.shared.dop_server.is_some()
                && dop_stream::should_engage_dop(
                    normalized,
                    st.effective_wasapi_exclusive,
                    st.playback.bit_perfect_mode,
                    &st.playback.active_audio_device,
                    active_is_usb_dac,
                );
            (
                active_dsd,
                st.playback.is_playing,
                st.playback.dop_active,
                st.playback.queue_index,
                st.playback.position_secs,
                st.dsd_target_sample_rate,
                now_dop,
            )
        };

        if let Ok(mut settings) = self.shared.db.get_settings() {
            settings.dsd_output_mode = normalized.to_string();
            let _ = self.shared.db.save_settings(&settings);
        }

        if is_dsd_active && (was_dop_active != should_now_dop) {
            if was_playing && self.is_engine_available() {
                return load_queue_index_with_offset(&self.shared, cur_index, true, Some(cur_pos));
            }
            if self.is_engine_available() {
                self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                let _ = stop_and_drain_engine(&self.shared);
            }
            let snapshot = {
                let mut st = self
                    .shared
                    .state
                    .lock()
                    .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
                st.loaded_source = None;
                st.file_loaded = false;
                st.pending_seek_on_load_secs = None;
                st.playback.dop_active = false;
                st.pending_restore_position_secs =
                    if cur_pos > 0.0 { Some(cur_pos) } else { None };
                refresh_signal_path(&mut st);
                self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                snapshot_playback_for_update(&self.shared, &st.playback)
            };
            wake_poller(&self.shared);
            emit_state(&self.shared, &snapshot);
            return Ok(snapshot);
        }

        let preferred_tier = if self.shared.soxr_unsupported.load(Ordering::Relaxed) {
            1
        } else {
            0
        };

        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        let updated_dsp = {
            let guard = self
                .shared
                .engine
                .lock()
                .map_err(|_| AppError::Internal("Audio engine lock poisoned".to_string()))?;
            if let Some(eng) = guard.as_ref() {
                if is_dsd_active && !was_dop_active {
                    Some(eng.configure_audio_filters(
                        true,
                        "pcm",
                        dsd_target_sample_rate,
                        preferred_tier,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if let Some((dsp_label, tier)) = updated_dsp {
                st.dsp_state = dsp_label;
                st.dsd_filter_tier = tier;
            }
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };

        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    /// Toggle strict Bit-Perfect `0.0 dB` volume lock (`volume=100.0` pass-through + `gapless-audio=weak`).
    /// Disabling Bit-Perfect immediately restores the user's saved software volume slider.
    pub fn set_bit_perfect_mode(&self, enabled: bool) -> AppResult<PlaybackState> {
        let (
            saved_volume,
            effective_exclusive,
            muted,
            is_dsd_active,
            was_dop_active,
            was_playing,
            cur_index,
            cur_pos,
            should_now_dop,
        ) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.dop_fallback_forced_for_track = None;
            let active_dsd = st.loaded_source.is_some()
                && !st.playback.is_audition
                && st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                    .unwrap_or(false);
            let active_is_usb_dac = st
                .cached_live_devices
                .iter()
                .find(|d| d.id == st.playback.active_audio_device)
                .map(|d| d.is_usb_dac)
                .unwrap_or(false);
            let now_dop = active_dsd
                && self.shared.dop_server.is_some()
                && dop_stream::should_engage_dop(
                    &st.playback.dsd_output_mode,
                    st.effective_wasapi_exclusive,
                    enabled,
                    &st.playback.active_audio_device,
                    active_is_usb_dac,
                );
            (
                st.playback.volume,
                st.effective_wasapi_exclusive,
                st.playback.muted,
                active_dsd,
                st.playback.dop_active,
                st.playback.is_playing,
                st.playback.queue_index,
                st.playback.position_secs,
                now_dop,
            )
        };

        if let Ok(mut settings) = self.shared.db.get_settings() {
            settings.bit_perfect_mode = enabled;
            let _ = self.shared.db.save_settings(&settings);
        }

        // Never attenuate a live DoP carrier with software volume; reload into SoX PCM or DoP cleanly.
        if is_dsd_active && (was_dop_active != should_now_dop) {
            {
                let mut st = self
                    .shared
                    .state
                    .lock()
                    .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
                st.playback.bit_perfect_mode = enabled;
                if !was_playing {
                    st.loaded_source = None;
                    st.file_loaded = false;
                    st.pending_seek_on_load_secs = None;
                    st.playback.dop_active = false;
                    st.pending_restore_position_secs =
                        if cur_pos > 0.0 { Some(cur_pos) } else { None };
                    refresh_signal_path(&mut st);
                }
            }
            if was_playing && self.is_engine_available() {
                return load_queue_index_with_offset(&self.shared, cur_index, true, Some(cur_pos));
            }
            if self.is_engine_available() {
                self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
                let _ = stop_and_drain_engine(&self.shared);
                self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            }
            let snapshot = self.snapshot_current_for_update();
            wake_poller(&self.shared);
            emit_state(&self.shared, &snapshot);
            return Ok(snapshot);
        }

        let target_vol = if enabled || was_dop_active {
            100.0
        } else {
            saved_volume as f64
        };
        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        with_engine(&self.shared, |eng| {
            eng.set_volume(target_vol)?;
            if enabled {
                // Redline #1: Bit-Perfect lock strictly enforces zero ReplayGain, zero pitch DSP,
                // zero downmix normalization, and empty `af` on all PCM / DoP streams.
                let _ = eng.set_property_string("replaygain", "no");
                let _ = eng.set_property_string("audio-normalize-downmix", "no");
                let _ = eng.set_property_string("audio-pitch-correction", "no");
                let _ = eng.set_property_string("audio-format", "no");
                if !is_dsd_active || was_dop_active {
                    let _ = eng.set_property_string("af", "");
                }
            }
            let _ = eng.set_muted(muted);
            let _ = eng.set_gapless_mode(enabled || effective_exclusive);
            Ok(())
        })?;

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.bit_perfect_mode = enabled;
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    /// Apply audiophile DAC settings (`auto_switch_usb_dac`, `dac_lock_delay_ms`,
    /// `dsd_target_sample_rate`), persist them to SQLite, and immediately update the live
    /// `libmpv` pipeline (`audio-wait-open` + active DSD filter graph if playing DSD).
    pub fn apply_audiophile_settings(
        &self,
        auto_switch_usb_dac: bool,
        dac_lock_delay_ms: u32,
        dsd_target_sample_rate: u32,
    ) -> AppResult<PlaybackState> {
        let clamped_delay = clamp_dac_lock_delay_ms(dac_lock_delay_ms);
        let normalized_dsd_sr = normalize_dsd_target_sample_rate(dsd_target_sample_rate);

        let is_dsd_pcm_active = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.loaded_source.is_some()
                && !st.playback.is_audition
                && !st.playback.dop_active
                && st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                    .unwrap_or(false)
        };

        let preferred_tier = if self.shared.soxr_unsupported.load(Ordering::Relaxed) {
            1
        } else {
            0
        };

        let updated_dsp = {
            let guard = self
                .shared
                .engine
                .lock()
                .map_err(|_| AppError::Internal("Audio engine lock poisoned".to_string()))?;
            if let Some(eng) = guard.as_ref() {
                let _ = eng.set_dac_lock_delay_ms(clamped_delay);
                if is_dsd_pcm_active {
                    Some(eng.configure_audio_filters(
                        true,
                        "pcm",
                        normalized_dsd_sr,
                        preferred_tier,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        };

        let snapshot = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.auto_switch_usb_dac = auto_switch_usb_dac;
            st.dac_lock_delay_ms = clamped_delay;
            st.dsd_target_sample_rate = normalized_dsd_sr;
            if let Ok(db_settings) = self.shared.db.get_settings() {
                st.playback.channel_guard_enabled = db_settings.channel_guard_enabled;
            }
            if let Some((dsp_label, tier)) = updated_dsp {
                st.dsp_state = dsp_label;
                st.dsd_filter_tier = tier;
            }
            refresh_signal_path(&mut st);
            snapshot_playback_for_update(&self.shared, &st.playback)
        };

        if let Ok(mut settings) = self.shared.db.get_settings() {
            settings.auto_switch_usb_dac = auto_switch_usb_dac;
            settings.dac_lock_delay_ms = clamped_delay;
            settings.dsd_target_sample_rate = normalized_dsd_sr;
            let _ = self.shared.db.save_settings(&settings);
        }

        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    pub fn set_wasapi_exclusive(&self, enabled: bool) -> AppResult<PlaybackState> {
        let (
            saved_device,
            bit_perfect_mode,
            is_dsd_active,
            was_dop_active,
            was_playing,
            cur_index,
            cur_pos,
            has_active_local,
            source_channels,
            channel_guard_enabled,
            anti_pop_drain,
        ) = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let active_local = st.loaded_source.is_some() && !st.playback.is_audition;
            let active_dsd = active_local
                && st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                    .unwrap_or(false);
            let src_ch = if active_local {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| t.channels)
                    .filter(|&c| c > 0)
                    .unwrap_or(st.playback.channels)
            } else {
                0
            };
            (
                st.playback.audio_device.clone(),
                st.playback.bit_perfect_mode,
                active_dsd,
                st.playback.dop_active,
                st.playback.is_playing,
                st.playback.queue_index,
                st.playback.position_secs,
                active_local,
                src_ch,
                st.playback.channel_guard_enabled,
                st.anti_pop_drain_enabled && st.loaded_source.is_some() && st.playback.is_playing,
            )
        };

        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        let (effective_device, fallback_reason, live_devices, cg_decision) =
            with_engine(&self.shared, |eng| {
                if anti_pop_drain {
                    let _ = eng.set_paused(true);
                    thread::sleep(Duration::from_millis(20));
                }
                let live_devices = eng.list_audio_devices().unwrap_or_default();
                let (effective, reason) =
                    resolve_effective_audio_device(&saved_device, &live_devices);
                let _ = eng.set_property_string("audio-device", &effective);
                let _ = eng.set_gapless_mode(enabled || bit_perfect_mode);
                if enabled && bit_perfect_mode {
                    let _ = eng.set_property_string("replaygain", "no");
                    let _ = eng.set_property_string("audio-normalize-downmix", "no");
                    let _ = eng.set_property_string("audio-pitch-correction", "no");
                    let _ = eng.set_volume(100.0);
                }
                let cg_decision = if has_active_local && !was_dop_active {
                    let max_ch = if enabled && channel_guard_enabled && source_channels > 2 {
                        let friendly =
                            resolve_friendly_device_name(&effective, &live_devices, None);
                        dac_caps::probe_dac_capabilities(&effective, &friendly).max_channels
                    } else {
                        0
                    };
                    channel_guard::evaluate_channel_guard(
                        channel_guard_enabled,
                        enabled,
                        source_channels,
                        max_ch,
                    )
                } else {
                    ChannelGuardDecision::BypassStereo
                };
                let _ = eng.set_property_string(
                    "audio-channels",
                    cg_decision.mpv_audio_channels_value(),
                );
                if !enabled {
                    let _ = eng.set_property_string("audio-samplerate", "0");
                }
                let reload_res = eng.set_wasapi_exclusive(enabled);
                if anti_pop_drain {
                    let _ = eng.set_paused(false);
                }
                reload_res?;
                Ok((effective, reason, live_devices, cg_decision))
            })?;

        let (should_reload_dop, snapshot) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            if !enabled && self.idle_release.is_released() {
                if let Some(bm) = self.idle_release.take_resume_bookmark() {
                    if bm.position_secs > 0.0 {
                        st.pending_restore_position_secs = Some(bm.position_secs);
                    }
                }
                st.playback.idle_exclusive_released = false;
            }
            st.playback.wasapi_exclusive = enabled;
            st.effective_wasapi_exclusive = enabled;
            st.out_sample_rate = 0;
            st.out_format_raw.clear();
            st.out_channels = if cg_decision.is_fold_down() { 2 } else { 0 };
            st.playback.channel_guard_active = cg_decision.is_fold_down();
            st.playback.channel_guard_note = cg_decision.summary_note();
            st.dop_fallback_forced_for_track = None;
            st.channel_guard_forced_for_track = None;
            st.retry_stage = 0;
            st.cached_live_devices = live_devices;
            let classified = refresh_output_device_routing(
                &st.playback.audio_device,
                st.saved_device_name.as_deref(),
                &effective_device,
                &st.cached_live_devices,
                false,
                false,
                fallback_reason.as_deref(),
            );
            st.playback.active_audio_device = effective_device;
            st.playback.standby_device_name = classified.standby_device_name;
            st.playback.device_fallback_reason = classified.runtime_fallback_reason;
            st.playback.playback_error = None;
            st.playback.configured_device_name = resolve_friendly_device_name(
                &st.playback.audio_device,
                &st.cached_live_devices,
                st.saved_device_name.as_deref(),
            );
            let active_saved = if st.playback.active_audio_device == st.playback.audio_device {
                st.saved_device_name.as_deref()
            } else {
                None
            };
            st.playback.active_device_name = resolve_friendly_device_name(
                &st.playback.active_audio_device,
                &st.cached_live_devices,
                active_saved,
            );
            let active_is_usb_dac = st
                .cached_live_devices
                .iter()
                .find(|d| d.id == st.playback.active_audio_device)
                .map(|d| d.is_usb_dac)
                .unwrap_or(false);
            let now_dop = is_dsd_active
                && self.shared.dop_server.is_some()
                && dop_stream::should_engage_dop(
                    &st.playback.dsd_output_mode,
                    enabled,
                    st.playback.bit_perfect_mode,
                    &st.playback.active_audio_device,
                    active_is_usb_dac,
                );
            let reload = is_dsd_active && was_playing && (was_dop_active != now_dop);
            if cg_decision.is_fold_down()
                && st.playback.bit_perfect_mode
                && st.playback.device_fallback_reason.is_none()
            {
                st.playback.device_fallback_reason = build_fold_down_fallback_disclosure(
                    source_channels,
                    2,
                    &st.playback.active_device_name,
                );
            }
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            (reload, snapshot_playback_for_update(&self.shared, &st.playback))
        };
        if let Ok(mut settings) = self.shared.db.get_settings() {
            settings.wasapi_exclusive = enabled;
            let _ = self.shared.db.save_settings(&settings);
        }
        if should_reload_dop {
            return load_queue_index_with_offset(&self.shared, cur_index, false, Some(cur_pos));
        }
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }

    pub fn set_audio_device(&self, device_id: &str) -> AppResult<PlaybackState> {
        let clean_id = if device_id.trim().is_empty() {
            "auto"
        } else {
            device_id.trim()
        };

        let (
            is_dsd_active,
            was_dop_active,
            was_playing,
            cur_index,
            cur_pos,
            has_active_local,
            source_channels,
            channel_guard_enabled,
            wasapi_exclusive,
            anti_pop_drain,
        ) = {
            let st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let active_local = st.loaded_source.is_some() && !st.playback.is_audition;
            let active_dsd = active_local
                && st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                    .unwrap_or(false);
            let src_ch = if active_local {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| t.channels)
                    .filter(|&c| c > 0)
                    .unwrap_or(st.playback.channels)
            } else {
                0
            };
            (
                active_dsd,
                st.playback.dop_active,
                st.playback.is_playing,
                st.playback.queue_index,
                st.playback.position_secs,
                active_local,
                src_ch,
                st.playback.channel_guard_enabled,
                st.playback.wasapi_exclusive,
                st.anti_pop_drain_enabled && st.loaded_source.is_some() && st.playback.is_playing,
            )
        };

        dac_caps::clear_dac_caps_cache();
        self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
        let (effective_device, fallback_reason, live_devices, cg_decision) =
            with_engine(&self.shared, |eng| {
                if anti_pop_drain {
                    let _ = eng.set_paused(true);
                    thread::sleep(Duration::from_millis(20));
                }
                let live_devices = eng.list_audio_devices().unwrap_or_default();
                let (effective, reason) = resolve_effective_audio_device(clean_id, &live_devices);
                let cg_decision = if has_active_local && !was_dop_active {
                    let max_ch =
                        if wasapi_exclusive && channel_guard_enabled && source_channels > 2 {
                            let friendly =
                                resolve_friendly_device_name(&effective, &live_devices, None);
                            dac_caps::probe_dac_capabilities(&effective, &friendly).max_channels
                        } else {
                            0
                        };
                    channel_guard::evaluate_channel_guard(
                        channel_guard_enabled,
                        wasapi_exclusive,
                        source_channels,
                        max_ch,
                    )
                } else {
                    ChannelGuardDecision::BypassStereo
                };
                let _ = eng.set_property_string(
                    "audio-channels",
                    cg_decision.mpv_audio_channels_value(),
                );
                let _ = eng.set_property_string("audio-samplerate", "0");
                let dev_res = eng.set_audio_device(&effective);
                if anti_pop_drain {
                    let _ = eng.set_paused(false);
                }
                dev_res?;
                Ok((effective, reason, live_devices, cg_decision))
            })?;

        let resolved_saved_name: Option<String> = if clean_id == "auto" {
            None
        } else {
            live_devices
                .iter()
                .find(|d| d.id == clean_id)
                .map(|d| d.name.trim().to_string())
                .filter(|n| !n.is_empty() && !looks_like_raw_device_guid(n))
        };

        let (should_reload_dop, snapshot) = {
            let mut st = self
                .shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            let next_saved_name = if clean_id == "auto" {
                None
            } else if resolved_saved_name.is_some() {
                resolved_saved_name.clone()
            } else if st.playback.audio_device == clean_id {
                st.saved_device_name.clone()
            } else {
                None
            };
            st.saved_device_name = next_saved_name;
            st.cached_live_devices = live_devices;
            st.known_device_ids = st.cached_live_devices.iter().map(|d| d.id.clone()).collect();
            st.playback.audio_device = clean_id.to_string();
            let classified = refresh_output_device_routing(
                &st.playback.audio_device,
                st.saved_device_name.as_deref(),
                &effective_device,
                &st.cached_live_devices,
                false,
                false,
                fallback_reason.as_deref(),
            );
            st.playback.active_audio_device = effective_device;
            st.playback.standby_device_name = classified.standby_device_name;
            st.playback.device_fallback_reason = classified.runtime_fallback_reason;
            st.playback.playback_error = None;
            st.effective_wasapi_exclusive = st.playback.wasapi_exclusive;
            st.out_sample_rate = 0;
            st.out_format_raw.clear();
            st.out_channels = if cg_decision.is_fold_down() { 2 } else { 0 };
            st.playback.channel_guard_active = cg_decision.is_fold_down();
            st.playback.channel_guard_note = cg_decision.summary_note();
            st.dop_fallback_forced_for_track = None;
            st.channel_guard_forced_for_track = None;
            st.retry_stage = 0;
            st.playback.configured_device_name = resolve_friendly_device_name(
                &st.playback.audio_device,
                &st.cached_live_devices,
                st.saved_device_name.as_deref(),
            );
            let active_saved = if st.playback.active_audio_device == st.playback.audio_device {
                st.saved_device_name.as_deref()
            } else {
                None
            };
            st.playback.active_device_name = resolve_friendly_device_name(
                &st.playback.active_audio_device,
                &st.cached_live_devices,
                active_saved,
            );
            let active_is_usb_dac = st
                .cached_live_devices
                .iter()
                .find(|d| d.id == st.playback.active_audio_device)
                .map(|d| d.is_usb_dac)
                .unwrap_or(false);
            let now_dop = is_dsd_active
                && self.shared.dop_server.is_some()
                && dop_stream::should_engage_dop(
                    &st.playback.dsd_output_mode,
                    st.effective_wasapi_exclusive,
                    st.playback.bit_perfect_mode,
                    &st.playback.active_audio_device,
                    active_is_usb_dac,
                );
            let reload = is_dsd_active && was_playing && (was_dop_active != now_dop);
            if cg_decision.is_fold_down()
                && st.playback.bit_perfect_mode
                && st.playback.device_fallback_reason.is_none()
            {
                st.playback.device_fallback_reason = build_fold_down_fallback_disclosure(
                    source_channels,
                    2,
                    &st.playback.active_device_name,
                );
            }
            refresh_signal_path(&mut st);
            self.shared.state_gen.fetch_add(1, Ordering::SeqCst);
            (reload, snapshot_playback_for_update(&self.shared, &st.playback))
        };
        if let Ok(mut settings) = self.shared.db.get_settings() {
            let prev_id = settings.audio_device_id.clone();
            settings.audio_device_id = clean_id.to_string();
            settings.audio_device_name = if clean_id == "auto" {
                None
            } else if resolved_saved_name.is_some() {
                resolved_saved_name
            } else if prev_id == clean_id {
                settings.audio_device_name
            } else {
                None
            };
            let _ = self.shared.db.save_settings(&settings);
        }
        if should_reload_dop {
            return load_queue_index_with_offset(&self.shared, cur_index, false, Some(cur_pos));
        }
        wake_poller(&self.shared);
        emit_state(&self.shared, &snapshot);
        Ok(snapshot)
    }
}

impl Drop for AudioService {
    fn drop(&mut self) {
        self.shared.running.store(false, Ordering::SeqCst);
        self.shared.wireless_lookahead.clear();
        wake_poller(&self.shared);
        if let Ok(mut guard) = self.poller.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        // Fallback safety in case poller thread failed to spawn at startup.
        self.shared.sleep_guard.set_playing(false);
    }
}

fn with_engine<F, T>(shared: &AudioShared, f: F) -> AppResult<T>
where
    F: FnOnce(&MpvEngine) -> AppResult<T>,
{
    let guard = shared
        .engine
        .lock()
        .map_err(|_| AppError::Internal("Audio engine lock poisoned".to_string()))?;
    match guard.as_ref() {
        Some(eng) => f(eng),
        None => {
            let reason = shared
                .unavailable_reason
                .lock()
                .ok()
                .and_then(|r| r.clone())
                .unwrap_or_else(|| "libmpv-2.dll is not loaded".to_string());
            Err(AppError::AudioEngineUnavailable(reason))
        }
    }
}

fn stop_and_drain_engine(shared: &AudioShared) -> AppResult<()> {
    stop_and_drain_engine_with_anti_pop(shared, false)
}

fn stop_and_drain_engine_with_anti_pop(
    shared: &AudioShared,
    anti_pop_settle: bool,
) -> AppResult<()> {
    let res = with_engine(shared, |eng| {
        let _ = eng.clear_appended_playlist();
        let _ = eng.set_paused(true);
        if anti_pop_settle {
            thread::sleep(Duration::from_millis(25));
        }
        let res = eng.stop();
        let _ = eng.drain_events();
        res
    });
    shared.needs_post_stop_drain.store(true, Ordering::Release);
    res
}

fn clear_gapless_lookahead(shared: &AudioShared) {
    let had_appended = if let Ok(mut st) = shared.state.lock() {
        let had = st.gapless_appended_index.is_some() || st.gapless_target_playlist_pos.is_some();
        st.gapless_appended_index = None;
        st.gapless_target_playlist_pos = None;
        had
    } else {
        false
    };
    if had_appended {
        let _ = with_engine(shared, |eng| eng.clear_appended_playlist());
    }
}

fn warm_ram_lookahead_for_next(shared: &AudioShared, current_index: usize) {
    let Some(ref rc) = shared.ram_cache else {
        return;
    };
    if rc.max_mb() == 0 {
        return;
    }
    let next_path = {
        let Ok(st) = shared.state.lock() else {
            return;
        };
        if st.playback.is_audition {
            return;
        }
        st.playback
            .queue
            .get(current_index + 1)
            .filter(|t| t.cue_path.is_none() && !track_needs_materialization(t))
            .map(|t| PathBuf::from(&t.file_path))
            .filter(|p| p.is_file())
    };
    if let Some(path) = next_path {
        rc.warm_lookahead_async(path);
    }
}

fn stage_gapless_next_if_eligible(shared: &Arc<AudioShared>, expected_gen: u64) {
    let candidate = {
        let Ok(st) = shared.state.lock() else {
            return;
        };
        if shared.state_gen.load(Ordering::SeqCst) != expected_gen {
            return;
        }
        if st.playback.is_audition
            || st.loaded_source.is_none()
            || !st.playback.is_playing
            || st.playback.dop_active
        {
            return;
        }
        let cur_idx = st.playback.queue_index;
        let next_idx = cur_idx + 1;
        if st.gapless_appended_index == Some(next_idx) {
            return;
        }
        let Some(current) = st.playback.current_track.as_ref() else {
            return;
        };
        let Some(next) = st.playback.queue.get(next_idx) else {
            return;
        };
        let remaining_secs = (st.playback.duration_secs - st.playback.position_secs).max(0.0);
        if !gapless_cue::can_append_gapless_next_with_remaining(
            current,
            next,
            &st.playback.loop_mode,
            &st.graceful_stop,
            remaining_secs,
            Utc::now().timestamp(),
        ) {
            return;
        }
        (cur_idx, next_idx, next.file_path.clone())
    };

    let (cur_idx, next_idx, next_path) = candidate;
    let append_res = with_engine(shared, |eng| {
        if shared.state_gen.load(Ordering::SeqCst) != expected_gen {
            return Ok(None);
        }
        let _ = eng.clear_appended_playlist();
        let count_before = eng.get_property_u32("playlist-count").unwrap_or(1).max(1);
        eng.append_target(&next_path)?;
        Ok(Some(count_before))
    });

    match append_res {
        Ok(Some(target_pos)) => {
            let committed = if let Ok(mut st) = shared.state.lock() {
                if shared.state_gen.load(Ordering::SeqCst) == expected_gen
                    && st.playback.queue_index == cur_idx
                    && !st.playback.is_audition
                    && st.playback.is_playing
                {
                    st.gapless_appended_index = Some(next_idx);
                    st.gapless_target_playlist_pos = Some(target_pos);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !committed {
                let _ = with_engine(shared, |eng| eng.clear_appended_playlist());
            }
        }
        Ok(None) => {}
        Err(err) => {
            debug!("Gapless lookahead append skipped for index {}: {}", next_idx, err);
        }
    }
}

fn track_needs_materialization(track: &LocalTrack) -> bool {
    let fp = track.file_path.trim();
    if fp.starts_with("dap-pending://") {
        return true;
    }
    if is_http_media_url(fp) {
        return false;
    }
    if track.id.starts_with("dap::") {
        return fp.is_empty() || !Path::new(fp).is_file();
    }
    false
}

fn record_and_emit_playback_error(shared: &AudioShared, message: &str) {
    shared.idle_release.notify_stopped_or_track_changed();
    shared.needs_post_stop_drain.store(true, Ordering::Release);
    shared.state_gen.fetch_add(1, Ordering::SeqCst);
    let snapshot = {
        let Ok(mut st) = shared.state.lock() else {
            wake_poller(shared);
            emit_error(shared, message);
            return;
        };
        st.loaded_source = None;
        st.loaded_disk_source = None;
        st.file_loaded = false;
        st.pending_seek_on_load_secs = None;
        st.gapless_appended_index = None;
        st.gapless_target_playlist_pos = None;
        st.prev_loaded_sample_rate = 0;
        st.prev_loaded_channels = 0;
        st.prev_loaded_is_dsd = false;
        st.prev_loaded_dop_active = false;
        st.dsp_state.clear();
        st.decoder_name.clear();
        st.out_sample_rate = 0;
        st.out_format_raw.clear();
        st.out_channels = 0;
        st.playback.is_playing = false;
        st.playback.idle_exclusive_released = false;
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.ram_preload_active = false;
        st.playback.ram_preload_bytes = 0;
        st.playback.dop_active = false;
        st.playback.channel_guard_active = false;
        st.playback.channel_guard_note = None;
        st.playback.playback_error = Some(message.to_string());
        st.playback.signal_path = AudioSignalPath::default();
        refresh_signal_path(&mut st);
        shared.state_gen.fetch_add(1, Ordering::SeqCst);
        snapshot_playback_for_update(shared, &st.playback)
    };
    wake_poller(shared);
    emit_state(shared, &snapshot);
    emit_progress(shared, &make_progress_event(&snapshot));
    emit_error(shared, message);
}

#[allow(clippy::too_many_arguments)]
fn prepare_output_on_engine(
    eng: &MpvEngine,
    saved_device: &str,
    saved_exclusive: bool,
    bit_perfect_mode: bool,
    saved_volume: u8,
    dac_lock_delay_ms: u32,
    prev_active_device: &str,
    prev_effective_exclusive: bool,
    prev_fallback_reason: Option<String>,
    preserve_exclusive_fallback: bool,
) -> (String, bool, Option<String>, Vec<AudioDeviceInfo>) {
    let live_devices = eng.list_audio_devices().unwrap_or_default();

    // Preserve a live USB DAC auto-takeover when saved preference is `"auto"` and that DAC is still online.
    let (effective_device, mut fallback_reason) = if (saved_device.trim().is_empty()
        || saved_device.trim() == "auto")
        && prev_active_device != "auto"
        && live_devices.iter().any(|d| d.id == prev_active_device)
    {
        (prev_active_device.to_string(), None)
    } else {
        resolve_effective_audio_device(saved_device, &live_devices)
    };

    let target_exclusive = if preserve_exclusive_fallback
        && effective_device == prev_active_device
        && saved_exclusive
        && !prev_effective_exclusive
    {
        if fallback_reason.is_none() {
            fallback_reason = prev_fallback_reason;
        }
        false
    } else {
        saved_exclusive
    };

    let _ = eng.set_property_string("audio-device", &effective_device);
    let _ = eng.set_property_string(
        "audio-exclusive",
        if target_exclusive { "yes" } else { "no" },
    );
    // Redline #1: Never apply ReplayGain, downmix normalization, pitch DSP, or software attenuation
    // in WASAPI Exclusive / Bit-Perfect transport.
    let _ = eng.set_property_string("replaygain", "no");
    let _ = eng.set_property_string("audio-normalize-downmix", "no");
    let _ = eng.set_property_string("audio-pitch-correction", "no");
    let _ = eng.set_property_string("audio-format", "no");
    let _ = eng.set_gapless_mode(target_exclusive || bit_perfect_mode);
    let _ = eng.set_dac_lock_delay_ms(dac_lock_delay_ms);
    let engine_vol = if bit_perfect_mode {
        100.0
    } else {
        saved_volume as f64
    };
    let _ = eng.set_volume(engine_vol);

    if effective_device != prev_active_device || target_exclusive != prev_effective_exclusive {
        let _ = eng.command(&["ao-reload"]);
    }

    (
        effective_device,
        target_exclusive,
        fallback_reason,
        live_devices,
    )
}

struct PrefetchSlotGuard {
    shared: Arc<AudioShared>,
    track_id: String,
}

impl Drop for PrefetchSlotGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.shared.prefetching_ids.lock() {
            set.remove(&self.track_id);
        }
    }
}

fn build_saved_session_snapshot(st: &AudioStateInner) -> Option<SavedPlaybackSession> {
    let queue = &st.playback.queue;
    if queue.is_empty() {
        return None;
    }
    let cur_idx = st.playback.queue_index.min(queue.len().saturating_sub(1));
    let (start, end) = if queue.len() <= session_store::MAX_SAVED_QUEUE_TRACKS {
        (0, queue.len())
    } else if cur_idx < session_store::MAX_SAVED_QUEUE_TRACKS {
        (0, session_store::MAX_SAVED_QUEUE_TRACKS)
    } else {
        let end = (cur_idx + 1).min(queue.len());
        let start = end.saturating_sub(session_store::MAX_SAVED_QUEUE_TRACKS);
        (start, end)
    };

    let slice = queue.get(start..end).unwrap_or(&[]);
    let mut queue_track_ids = Vec::with_capacity(slice.len());
    let mut mapped_index: usize = 0;
    for (offset, track) in slice.iter().enumerate() {
        if is_in_memory_queue_track_id(&track.id) {
            continue;
        }
        let orig_idx = start + offset;
        if orig_idx <= cur_idx {
            mapped_index = queue_track_ids.len();
        }
        queue_track_ids.push(track.id.clone());
    }
    if queue_track_ids.is_empty() {
        return None;
    }

    let clamped_idx = mapped_index.min(queue_track_ids.len() - 1);
    let pos = if st.playback.is_audition {
        0.0
    } else if st.playback.position_secs.is_finite() && st.playback.position_secs >= 0.0 {
        st.playback.position_secs
    } else {
        0.0
    };

    Some(SavedPlaybackSession {
        queue_track_ids,
        queue_index: clamped_idx,
        position_secs: pos,
        loop_mode: st.playback.loop_mode.clone(),
        saved_at: Utc::now().timestamp(),
    })
}

fn save_session_from_shared(shared: &AudioShared) {
    let session_opt = {
        let Ok(mut st) = shared.state.lock() else {
            return;
        };
        let snap = build_saved_session_snapshot(&st);
        if snap.is_some() {
            st.last_session_saved_at = Instant::now();
        }
        snap
    };
    if let Some(session) = session_opt {
        if let Err(err) = session_store::save_playback_session(&session) {
            debug!("Failed saving playback session: {err}");
        }
    }
}

fn maybe_spawn_next_track_prefetch(
    shared: &Arc<AudioShared>,
    current_index: usize,
    current_pos_secs: f64,
    current_dur_secs: f64,
) {
    let prefetcher = shared.prefetcher.lock().ok().and_then(|g| g.clone());
    let materializer = if prefetcher.is_none() {
        shared.materializer.lock().ok().and_then(|g| g.clone())
    } else {
        None
    };
    if prefetcher.is_none() && materializer.is_none() {
        return;
    }

    let next_track = {
        let Ok(st) = shared.state.lock() else {
            return;
        };
        let next_idx = current_index + 1;
        let Some(candidate) = st.playback.queue.get(next_idx) else {
            return;
        };
        if !track_needs_materialization(candidate) {
            return;
        }
        candidate.clone()
    };

    {
        let Ok(mut in_flight) = shared.prefetching_ids.lock() else {
            return;
        };
        if !in_flight.insert(next_track.id.clone()) {
            return;
        }
    }

    let shared_bg = Arc::clone(shared);
    let _ = thread::Builder::new()
        .name("hiresdesk-dap-prefetch".to_string())
        .spawn(move || {
            let _guard = PrefetchSlotGuard {
                shared: Arc::clone(&shared_bg),
                track_id: next_track.id.clone(),
            };
            let result: AppResult<Option<PathBuf>> = if let Some(ref pf) = prefetcher {
                pf(&next_track, current_pos_secs, current_dur_secs)
            } else if let Some(ref mat) = materializer {
                mat(&next_track).map(Some)
            } else {
                Ok(None)
            };

            match result {
                Ok(Some(cached_path)) => {
                    let cached_str = cached_path.to_string_lossy().into_owned();
                    debug!(
                        "Prefetched next DAP track '{}' -> {}",
                        next_track.title, cached_str
                    );
                    if let Ok(mut st) = shared_bg.state.lock() {
                        let mut queue_changed = false;
                        for tr in &mut st.playback.queue {
                            if tr.id == next_track.id && tr.file_path != cached_str {
                                tr.file_path = cached_str.clone();
                                queue_changed = true;
                            }
                        }
                        if let Some(ref mut cur) = st.playback.current_track {
                            if cur.id == next_track.id && track_needs_materialization(cur) {
                                cur.file_path = cached_str;
                            }
                        }
                        if queue_changed {
                            bump_playback_queue_revision(&shared_bg, &mut st);
                        }
                    }
                }
                Ok(None) => {
                    debug!(
                        "Background prefetch deferred for '{}' by DAP I/O scheduler",
                        next_track.title
                    );
                }
                Err(err) => {
                    debug!(
                        "Background prefetch skipped for '{}': {}",
                        next_track.title, err
                    );
                }
            }
        });
}

fn get_or_init_sacd_server(shared: &AudioShared) -> AppResult<SacdLoopbackServer> {
    let mut guard = shared
        .sacd_server
        .lock()
        .map_err(|_| AppError::Internal("SACD loopback server lock poisoned".to_string()))?;
    if let Some(ref srv) = *guard {
        return Ok(srv.clone());
    }
    let srv = SacdLoopbackServer::new()?;
    *guard = Some(srv.clone());
    Ok(srv)
}

fn load_queue_index(
    shared: &Arc<AudioShared>,
    index: usize,
    preserve_exclusive_fallback: bool,
) -> AppResult<PlaybackState> {
    load_queue_index_internal(shared, index, preserve_exclusive_fallback, None, false)
}

fn load_queue_index_with_offset(
    shared: &Arc<AudioShared>,
    index: usize,
    preserve_exclusive_fallback: bool,
    initial_relative_secs: Option<f64>,
) -> AppResult<PlaybackState> {
    load_queue_index_internal(
        shared,
        index,
        preserve_exclusive_fallback,
        initial_relative_secs,
        false,
    )
}

fn load_queue_index_internal(
    shared: &Arc<AudioShared>,
    index: usize,
    preserve_exclusive_fallback: bool,
    initial_relative_secs: Option<f64>,
    start_paused: bool,
) -> AppResult<PlaybackState> {
    let my_load_seq = shared.load_seq.fetch_add(1, Ordering::SeqCst) + 1;

    let mut track = {
        let st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        st.playback
            .queue
            .get(index)
            .cloned()
            .ok_or_else(|| AppError::InvalidInput(format!("Queue index {} out of range", index)))?
    };

    if track_needs_materialization(&track) {
        let materializer = shared.materializer.lock().ok().and_then(|g| g.clone());
        let Some(mat) = materializer else {
            let msg = format!("播放器曲目尚未缓存且未注册缓存器: {}", track.title);
            record_and_emit_playback_error(shared, &msg);
            return Err(AppError::NotFound(msg));
        };

        let my_gen = shared.state_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let buffering_snapshot = {
            let mut st = shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            st.playback.queue_index = index;
            st.playback.is_audition = false;
            st.playback.audition_track = None;
            st.playback.current_track = Some(track.clone());
            st.playback.buffering = true;
            st.playback.buffering_text = Some(format!("正在从播放器缓存：{}", track.title));
            st.playback.playback_error = None;
            snapshot_playback_for_update(shared, &st.playback)
        };
        emit_state(shared, &buffering_snapshot);

        match mat(&track) {
            Ok(local_path) => {
                let path_str = local_path.to_string_lossy().into_owned();
                let mut st = shared
                    .state
                    .lock()
                    .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
                let mut queue_changed = false;
                for tr in &mut st.playback.queue {
                    if tr.id == track.id && tr.file_path != path_str {
                        tr.file_path = path_str.clone();
                        queue_changed = true;
                    }
                }
                if queue_changed {
                    bump_playback_queue_revision(shared, &mut st);
                }
                if shared.state_gen.load(Ordering::SeqCst) != my_gen
                    || shared.load_seq.load(Ordering::SeqCst) != my_load_seq
                {
                    return Ok(snapshot_playback_for_update(shared, &st.playback));
                }
                track.file_path = path_str;
            }
            Err(err) => {
                if shared.state_gen.load(Ordering::SeqCst) == my_gen
                    && shared.load_seq.load(Ordering::SeqCst) == my_load_seq
                {
                    let msg = format!("从播放器缓存《{}》失败：{}", track.title, err);
                    record_and_emit_playback_error(shared, &msg);
                }
                return Err(err);
            }
        }
    }

    let is_http_source = is_http_media_url(&track.file_path);
    let is_optical_loopback =
        track.id.starts_with("optical::") && is_optical_loopback_url(&track.file_path);

    if !is_http_source && !Path::new(&track.file_path).is_file() {
        let msg = format!("Audio file does not exist on disk: {}", track.file_path);
        record_and_emit_playback_error(shared, &msg);
        return Err(AppError::NotFound(msg));
    }

    let sacd_track_no = sacd_iso::parse_sacd_track_uri(track.cue_path.as_deref());
    let is_sacd_iso = sacd_track_no.is_some();

    // Probe local/materialized files whenever essential source telemetry is missing
    // so `sample_rate`, `bit_depth`, `channels`, `bitrate_kbps`, and `duration_secs` are exact
    // (fixes `FLAC · 32bit/48kHz` display bug and ensures 5.1/7.1 channel count is known before opening WASAPI).
    let needs_probe = !is_sacd_iso
        && !is_http_source
        && (track.sample_rate == 0
            || track.channels == 0
            || track.bitrate_kbps == 0
            || (track.cue_path.is_none() && track.duration_secs <= 0.0)
            || (track.bit_depth == 0
                && !matches!(
                    track.format.trim().to_ascii_uppercase().as_str(),
                    "MP3" | "OGG" | "OPUS" | "AAC" | "M4A"
                )));
    if needs_probe {
        let probed = crate::audio::scanner::probe_audio_file(Path::new(&track.file_path), false);
        if track.sample_rate == 0 && probed.sample_rate > 0 {
            track.sample_rate = probed.sample_rate;
        }
        if track.bit_depth == 0 && probed.bit_depth > 0 {
            track.bit_depth = probed.bit_depth;
        }
        if track.channels == 0 && probed.channels > 0 {
            track.channels = probed.channels;
        }
        if track.bitrate_kbps == 0 && probed.bitrate_kbps > 0 {
            track.bitrate_kbps = probed.bitrate_kbps;
        }
        if track.cue_path.is_none() && track.duration_secs <= 0.0 && probed.duration_secs > 0.0 {
            track.duration_secs = probed.duration_secs;
        }
        if (track.format.trim().is_empty() || track.format.eq_ignore_ascii_case("AUDIO"))
            && !probed.format.is_empty()
        {
            track.format = probed.format;
        }
        if shared.load_seq.load(Ordering::SeqCst) != my_load_seq {
            let st = shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            return Ok(snapshot_playback_for_update(shared, &st.playback));
        }
    }

    let is_dsd = is_sacd_iso || is_dsd_format_or_path(&track.format, &track.file_path);
    let initial_dsd_tier = if shared.soxr_unsupported.load(Ordering::Relaxed) {
        1
    } else {
        0
    };

    let rel_offset = initial_relative_secs
        .filter(|&s| s.is_finite() && s > 0.0)
        .map(|s| {
            if track.duration_secs > 0.3 {
                s.min((track.duration_secs - 0.05).max(0.0))
            } else {
                s.max(0.0)
            }
        })
        .unwrap_or(0.0);
    let base_start = if is_sacd_iso {
        0.0
    } else {
        track.start_secs.max(0.0)
    };
    let total_start = base_start + rel_offset;
    let start_offset = if total_start > 0.000_5 {
        Some(total_start)
    } else {
        None
    };

    let (
        saved_device,
        saved_device_name,
        saved_exclusive,
        bit_perfect_mode,
        channel_guard_enabled,
        saved_volume,
        dac_lock_delay_ms,
        dsd_target_sample_rate,
        dsd_output_mode,
        prev_active_device,
        prev_effective_exclusive,
        prev_fallback_reason,
        anti_pop_drain_enabled,
        prev_loaded_sample_rate,
        prev_loaded_channels,
        prev_loaded_is_dsd,
        prev_loaded_dop_active,
        was_loaded_and_playing,
        dop_fallback_forced,
        channel_guard_forced,
    ) = {
        let st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        (
            st.playback.audio_device.clone(),
            st.saved_device_name.clone(),
            st.playback.wasapi_exclusive,
            st.playback.bit_perfect_mode,
            st.playback.channel_guard_enabled,
            st.playback.volume,
            st.dac_lock_delay_ms,
            st.dsd_target_sample_rate,
            st.playback.dsd_output_mode.clone(),
            st.playback.active_audio_device.clone(),
            st.effective_wasapi_exclusive,
            st.playback.device_fallback_reason.clone(),
            st.anti_pop_drain_enabled,
            st.prev_loaded_sample_rate,
            st.prev_loaded_channels,
            st.prev_loaded_is_dsd,
            st.prev_loaded_dop_active,
            st.loaded_source.is_some() && st.playback.is_playing,
            st.dop_fallback_forced_for_track.as_deref() == Some(track.id.as_str()),
            st.channel_guard_forced_for_track.as_deref() == Some(track.id.as_str()),
        )
    };

    let channel_layout_transition = saved_exclusive
        && prev_loaded_channels > 0
        && track.channels > 0
        && prev_loaded_channels != track.channels;
    let needs_anti_pop_drain = was_loaded_and_playing
        && (gapless_cue::should_drain_before_switch(
            prev_loaded_sample_rate,
            track.sample_rate,
            prev_loaded_is_dsd,
            is_dsd,
            anti_pop_drain_enabled,
        ) || prev_loaded_dop_active
            || channel_layout_transition);

    // Preload local non-CUE PCM track into RAM outside the engine lock so playback streaming
    // never stalls waiting for disk I/O.
    let mut preloaded_ram_handle: Option<ram_buffer::RamPreloadHandle> = None;
    if !is_dsd && !is_sacd_iso && !is_http_source && track.cue_path.is_none() {
        if let Some(ref rc) = shared.ram_cache {
            if rc.max_mb() > 0 {
                if let Ok(Some(handle)) = rc.preload_file(Path::new(&track.file_path)) {
                    preloaded_ram_handle = Some(handle);
                }
            }
        }
    }

    if shared.load_seq.load(Ordering::SeqCst) != my_load_seq {
        let st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        return Ok(snapshot_playback_for_update(shared, &st.playback));
    }

    let had_prior_runtime_fallback =
        preserve_exclusive_fallback && prev_fallback_reason.is_some();

    shared.state_gen.fetch_add(1, Ordering::SeqCst);
    let load_res = with_engine(shared, |eng| {
        if shared.load_seq.load(Ordering::SeqCst) != my_load_seq {
            return Ok(None);
        }
        let _ = eng.clear_appended_playlist();
        if needs_anti_pop_drain {
            // Cleanly pause, drain the outgoing WASAPI Exclusive DMA buffer to digital zero,
            // and stop the stream before reopening on a new clock family (44.1k <-> 48k),
            // PCM <-> DoP boundary, or channel count change. This eliminates transient Pop/Click,
            // unlocks IAudioClient for hardware probing, and ensures `audio-wait-open` PLL pre-roll
            // runs fresh so the opening transient of the new track is never clipped.
            let _ = eng.set_paused(true);
            thread::sleep(Duration::from_millis(25));
            let _ = eng.stop();
        }

        let (effective_device, target_exclusive, fallback_reason, live_devices) =
            prepare_output_on_engine(
                eng,
                &saved_device,
                saved_exclusive,
                bit_perfect_mode,
                saved_volume,
                dac_lock_delay_ms,
                &prev_active_device,
                prev_effective_exclusive,
                prev_fallback_reason,
                preserve_exclusive_fallback,
            );

        let active_is_usb_dac = live_devices
            .iter()
            .find(|d| d.id == effective_device)
            .map(|d| d.is_usb_dac)
            .unwrap_or(false);
        let active_saved_hint = if effective_device == saved_device {
            saved_device_name.as_deref()
        } else {
            None
        };
        let friendly_hint =
            resolve_friendly_device_name(&effective_device, &live_devices, active_saved_hint);

        let mut used_dop = false;
        let mut dop_or_sacd_url: Option<String> = None;
        let mut dsp_label_override: Option<String> = None;
        let mut honest_extra_fallback: Option<String> = None;
        let wants_native_dop = normalize_dsd_output_mode(&dsd_output_mode) == "native";

        if let Some(track_no) = sacd_track_no {
            let sacd_srv = get_or_init_sacd_server(shared)?;
            let engage_sacd_dop = !dop_fallback_forced
                && dop_stream::should_engage_dop(
                    &dsd_output_mode,
                    target_exclusive,
                    bit_perfect_mode,
                    &effective_device,
                    active_is_usb_dac,
                );
            if engage_sacd_dop {
                match sacd_srv.register_track_dop_wav(Path::new(&track.file_path), track_no) {
                    Ok(url) => {
                        used_dop = true;
                        dop_or_sacd_url = Some(url);
                        let dop_rate = dop_stream::dop_pcm_sample_rate(track.sample_rate)
                            .unwrap_or(176_400);
                        dsp_label_override = Some(format!(
                            "DoP v1.1 ({})",
                            format_sample_rate_khz(dop_rate)
                        ));
                    }
                    Err(err) => {
                        debug!(
                            "SACD ISO DoP v1.1 registration declined for '{}' ({}); trying virtual DSF",
                            track.title, err
                        );
                        if wants_native_dop && target_exclusive && bit_perfect_mode {
                            honest_extra_fallback = Some(
                                "DST 压缩或多声道 SACD 音轨，已转为 28-bit PCM 输出"
                                    .to_string(),
                            );
                        }
                    }
                }
            } else if wants_native_dop && target_exclusive && bit_perfect_mode && !dop_fallback_forced
            {
                honest_extra_fallback = Some(
                    "当前设备不支持原生 DoP，已转为 28-bit PCM 输出"
                        .to_string(),
                );
            }
            if dop_or_sacd_url.is_none() {
                let dsf_url = sacd_srv.register_track_dsf(Path::new(&track.file_path), track_no)?;
                dop_or_sacd_url = Some(dsf_url);
            }
        } else if is_dsd {
            if is_http_source {
                if wants_native_dop
                    && target_exclusive
                    && bit_perfect_mode
                    && !dop_fallback_forced
                {
                    honest_extra_fallback = Some(
                        "无线直拉 DSD 暂不支持原生 DoP，已转为 28-bit PCM 输出".to_string(),
                    );
                }
            } else if !dop_fallback_forced
                && dop_stream::should_engage_dop(
                    &dsd_output_mode,
                    target_exclusive,
                    bit_perfect_mode,
                    &effective_device,
                    active_is_usb_dac,
                )
            {
                if let Some(ref srv) = shared.dop_server {
                    match srv.register_dsd_file(Path::new(&track.file_path)) {
                        Ok(prepared) => {
                            used_dop = true;
                            dop_or_sacd_url = Some(prepared.url);
                            dsp_label_override = Some(format!(
                                "DoP v1.1 ({})",
                                format_sample_rate_khz(prepared.dop_pcm_sample_rate)
                            ));
                        }
                        Err(err) => {
                            debug!(
                                "DoP v1.1 registration declined for '{}' ({}); falling back to SoX 28-bit PCM",
                                track.title, err
                            );
                            if wants_native_dop && target_exclusive && bit_perfect_mode {
                                honest_extra_fallback = Some(
                                    "当前 DSD 音源不支持原生 DoP，已转为 28-bit PCM 输出"
                                        .to_string(),
                                );
                            }
                        }
                    }
                }
            } else if wants_native_dop && target_exclusive && bit_perfect_mode && !dop_fallback_forced
            {
                honest_extra_fallback = Some(
                    "当前设备不支持原生 DoP，已转为 28-bit PCM 输出"
                        .to_string(),
                );
            }
        }

        // Query cached WASAPI Exclusive DAC hardware capabilities for non-DoP PCM clock-family
        // guarding and multichannel-to-stereo exclusive stream initialization / fold-down protection.
        let source_channels = track.channels.max(1);
        let need_dac_caps = target_exclusive
            && !used_dop
            && ((!is_dsd && track.sample_rate > 0) || source_channels > 2);
        let dac_caps = if need_dac_caps {
            Some(dac_caps::probe_dac_capabilities(
                &effective_device,
                &friendly_hint,
            ))
        } else {
            None
        };

        let mut adapted_hw_rate: Option<u32> = None;
        if target_exclusive && !is_dsd && !used_dop && track.sample_rate > 0 {
            if let Some(ref caps) = dac_caps {
                if !caps.supported_sample_rates.is_empty()
                    && !caps.supported_sample_rates.contains(&track.sample_rate)
                {
                    if let Some(target_rate) = dac_caps::select_nearest_integer_rate(
                        track.sample_rate,
                        &caps.supported_sample_rates,
                    ) {
                        info!(
                            "WASAPI Exclusive clock guard: {} Hz unsupported by '{}'; locking integer-family rate {} Hz",
                            track.sample_rate, caps.device_name, target_rate
                        );
                        let _ =
                            eng.set_property_string("audio-samplerate", &target_rate.to_string());
                        if target_rate != track.sample_rate {
                            adapted_hw_rate = Some(target_rate);
                            honest_extra_fallback = Some(format!(
                                "设备「{}」不支持 {}，已适配为 {} 输出",
                                friendly_hint,
                                format_sample_rate_khz(track.sample_rate),
                                format_sample_rate_khz(target_rate)
                            ));
                        }
                    } else {
                        let _ = eng.set_property_string("audio-samplerate", "0");
                    }
                } else {
                    let _ = eng.set_property_string("audio-samplerate", "0");
                }
            } else {
                let _ = eng.set_property_string("audio-samplerate", "0");
            }
        } else {
            let _ = eng.set_property_string("audio-samplerate", "0");
        }

        let dac_max_channels = dac_caps.as_ref().map(|c| c.max_channels).unwrap_or(0);
        // Never allow a 5.1/7.1 source onto a confirmed 2-channel WASAPI Exclusive DAC without
        // explicit stereo fold-down; otherwise `IAudioClient::Initialize` fails or drops channels.
        let effective_cg_enabled = channel_guard_enabled
            || channel_guard_forced
            || (target_exclusive && dac_max_channels > 0 && dac_max_channels < source_channels);
        let cg_decision = if used_dop {
            ChannelGuardDecision::BypassStereo
        } else {
            channel_guard::evaluate_channel_guard(
                effective_cg_enabled,
                target_exclusive,
                source_channels,
                dac_max_channels,
            )
        };
        let _ = eng.set_property_string(
            "audio-channels",
            cg_decision.mpv_audio_channels_value(),
        );
        if cg_decision.is_fold_down() && bit_perfect_mode && honest_extra_fallback.is_none() {
            honest_extra_fallback =
                build_fold_down_fallback_disclosure(source_channels, 2, &friendly_hint);
        }

        // If DSD fell back to SoX PCM (not using DoP or SACD ISO), allow full-track RAM preload for local non-CUE tracks.
        let mut ram_handle = preloaded_ram_handle;
        if is_dsd
            && !is_sacd_iso
            && !is_http_source
            && !used_dop
            && track.cue_path.is_none()
            && ram_handle.is_none()
        {
            if let Some(ref rc) = shared.ram_cache {
                if rc.max_mb() > 0 {
                    if let Ok(Some(handle)) = rc.preload_file(Path::new(&track.file_path)) {
                        ram_handle = Some(handle);
                    }
                }
            }
        }

        let (mut dsp_label, used_tier) = if used_dop {
            // Redline #0 & #1: Zero DSP / zero attenuation / strict unity gain for raw DoP v1.1 bitstreams.
            let _ = eng.set_property_string("af", "");
            let _ = eng.set_property_string("replaygain", "no");
            let _ = eng.set_property_string("audio-normalize-downmix", "no");
            let _ = eng.set_property_string("audio-pitch-correction", "no");
            let _ = eng.set_volume(100.0);
            (
                dsp_label_override
                    .unwrap_or_else(|| "DoP v1.1 源码直通".to_string()),
                0,
            )
        } else if is_dsd {
            // DoP was not engaged (shared mode, non-DAC, DST-compressed DFF, or DAC fallback):
            // always route through SoX 28-bit linear-phase PCM conversion cleanly.
            eng.configure_audio_filters(true, "pcm", dsd_target_sample_rate, initial_dsd_tier)
        } else {
            eng.configure_audio_filters(false, "pcm", dsd_target_sample_rate, 0)
        };
        if let Some(hw_rate) = adapted_hw_rate {
            dsp_label = format!(
                "硬件时钟适配 ({} -> {})",
                format_sample_rate_khz(track.sample_rate),
                format_sample_rate_khz(hw_rate)
            );
        }

        if !is_wireless_remote_http_url(&track.file_path) {
            shared.wireless_lookahead.clear();
        }
        let (playback_target, ram_preload_active, ram_preload_bytes) =
            if let Some(ref url) = dop_or_sacd_url {
                (url.clone(), false, 0u64)
            } else if let Some(ref handle) = ram_handle {
                (handle.url.clone(), true, handle.bytes)
            } else if is_optical_loopback {
                let est_bytes = if track.duration_secs > 0.0
                    && track.sample_rate > 0
                    && track.bit_depth > 0
                {
                    (track.duration_secs
                        * (track.sample_rate as f64)
                        * (f64::from(track.channels.max(1)))
                        * (f64::from(track.bit_depth) / 8.0))
                        .round() as u64
                } else {
                    0
                };
                (track.file_path.clone(), true, est_bytes)
            } else if is_wireless_remote_http_url(&track.file_path) {
                let resolved = shared
                    .wireless_lookahead
                    .resolve_play_url(&track.id, &track.file_path);
                if resolved == track.file_path {
                    shared.wireless_lookahead.clear();
                }
                (resolved, false, 0u64)
            } else {
                (track.file_path.clone(), false, 0u64)
            };

        let _ = eng.drain_events();
        eng.load_target_with_pause(&playback_target, start_offset, start_paused)?;
        Ok(Some((
            (effective_device, target_exclusive, fallback_reason, live_devices),
            dsp_label,
            used_tier,
            playback_target,
            used_dop,
            ram_preload_active,
            ram_preload_bytes,
            cg_decision,
            adapted_hw_rate,
            honest_extra_fallback,
        )))
    });

    let (
        (effective_device, target_exclusive, fallback_reason, live_devices),
        dsp_label,
        used_tier,
        playback_target,
        used_dop,
        ram_preload_active,
        ram_preload_bytes,
        cg_decision,
        adapted_hw_rate,
        honest_extra_fallback,
    ) = match load_res {
        Ok(Some(info)) => info,
        Ok(None) => {
            let st = shared
                .state
                .lock()
                .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
            return Ok(snapshot_playback_for_update(shared, &st.playback));
        }
        Err(err) => {
            if shared.load_seq.load(Ordering::SeqCst) == my_load_seq {
                let msg = format!("加载音轨《{}》失败：{}", track.title, err);
                record_and_emit_playback_error(shared, &msg);
            }
            return Err(err);
        }
    };

    if start_paused {
        shared.idle_release.notify_stopped_or_track_changed();
    } else {
        shared.idle_release.notify_playback_started();
    }

    let is_dap_track = track.id.starts_with("dap::");
    let track_duration = track.duration_secs;
    let track_id = track.id.clone();
    let track_album_id = track.album_id.clone();
    let track_sample_rate = track.sample_rate;
    let track_channels = track.channels;
    let pro_audio_active = shared.pro_audio_elevated.load(Ordering::Acquire);
    let (snapshot, committed_gen) = {
        let mut st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        if shared.load_seq.load(Ordering::SeqCst) != my_load_seq {
            return Ok(snapshot_playback_for_update(shared, &st.playback));
        }
        st.loaded_source = Some(playback_target);
        let is_remote_http_stream = is_http_source && !is_optical_loopback;
        st.loaded_disk_source = if is_remote_http_stream {
            None
        } else {
            Some(track.file_path.clone())
        };
        st.file_loaded = false;
        st.is_network_stream = is_remote_http_stream;
        st.stream_started_at = is_remote_http_stream.then(Instant::now);
        st.last_boundary_advance_at = None;
        st.pending_restore_position_secs = None;
        st.pending_seek_on_load_secs = start_offset;
        st.last_deferred_prefetch_check = None;
        st.gapless_appended_index = None;
        st.gapless_target_playlist_pos = None;
        st.prev_loaded_sample_rate = track_sample_rate;
        st.prev_loaded_channels = track_channels;
        st.prev_loaded_is_dsd = is_dsd;
        st.prev_loaded_dop_active = used_dop;
        if st.dop_fallback_forced_for_track.as_deref() != Some(track.id.as_str()) {
            st.dop_fallback_forced_for_track = None;
        }
        if st.channel_guard_forced_for_track.as_deref() != Some(track.id.as_str()) {
            st.channel_guard_forced_for_track = None;
        }
        st.lan_stream_retry_count = 0;
        st.last_lan_retry_track_id = None;
        st.lan_stream_resume_anchor_secs = 0.0;
        st.effective_wasapi_exclusive = target_exclusive;
        st.retry_stage = 0;
        st.dsd_filter_tier = used_tier;
        st.dsp_state = dsp_label;
        st.decoder_name.clear();
        st.out_sample_rate = adapted_hw_rate.unwrap_or(0);
        st.out_format_raw.clear();
        st.out_channels = if cg_decision.is_fold_down() { 2 } else { 0 };
        st.cached_live_devices = live_devices;
        st.known_device_ids = st.cached_live_devices.iter().map(|d| d.id.clone()).collect();
        let runtime_failure_still_active =
            had_prior_runtime_fallback && effective_device != st.playback.audio_device;
        let classified = refresh_output_device_routing(
            &st.playback.audio_device,
            st.saved_device_name.as_deref(),
            &effective_device,
            &st.cached_live_devices,
            false,
            runtime_failure_still_active || (saved_exclusive && !target_exclusive),
            fallback_reason.as_deref(),
        );
        st.playback.active_audio_device = effective_device;
        st.playback.standby_device_name = classified.standby_device_name;
        st.playback.device_fallback_reason =
            classified.runtime_fallback_reason.or(honest_extra_fallback);
        st.playback.configured_device_name = resolve_friendly_device_name(
            &st.playback.audio_device,
            &st.cached_live_devices,
            st.saved_device_name.as_deref(),
        );
        let active_saved = if st.playback.active_audio_device == st.playback.audio_device {
            st.saved_device_name.as_deref()
        } else {
            None
        };
        st.playback.active_device_name = resolve_friendly_device_name(
            &st.playback.active_audio_device,
            &st.cached_live_devices,
            active_saved,
        );
        st.playback.playback_error = None;
        st.playback.idle_exclusive_released = false;
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.ram_preload_active = ram_preload_active;
        st.playback.ram_preload_bytes = ram_preload_bytes;
        st.playback.dop_active = used_dop;
        st.playback.pro_audio_active = pro_audio_active;
        st.playback.channel_guard_active = cg_decision.is_fold_down();
        st.playback.channel_guard_note = cg_decision.summary_note();
        st.playback.queue_index = index;
        let mut queue_slot_changed = false;
        if let Some(slot) = st.playback.queue.get_mut(index) {
            if slot.id == track.id {
                let changed = slot.file_path != track.file_path
                    || slot.sample_rate != track.sample_rate
                    || slot.bit_depth != track.bit_depth
                    || slot.channels != track.channels
                    || slot.bitrate_kbps != track.bitrate_kbps
                    || slot.duration_secs.to_bits() != track.duration_secs.to_bits()
                    || slot.format != track.format;
                if changed {
                    slot.file_path = track.file_path.clone();
                    slot.sample_rate = track.sample_rate;
                    slot.bit_depth = track.bit_depth;
                    slot.channels = track.channels;
                    slot.bitrate_kbps = track.bitrate_kbps;
                    slot.duration_secs = track.duration_secs;
                    slot.format = track.format.clone();
                    queue_slot_changed = true;
                }
            }
        }
        if queue_slot_changed {
            bump_playback_queue_revision(shared, &mut st);
        }
        st.playback.is_playing = !start_paused;
        st.playback.is_audition = false;
        st.playback.audition_track = None;
        st.playback.position_secs = rel_offset;
        st.playback.duration_secs = track.duration_secs;
        st.playback.sample_rate = track.sample_rate;
        st.playback.bit_depth = track.bit_depth;
        st.playback.channels = track.channels;
        st.playback.bitrate_kbps = track.bitrate_kbps;
        st.playback.codec_info = format_codec_badge(
            &track.format,
            track.sample_rate,
            track.bit_depth,
            track.channels,
        );
        st.playback.current_track = Some(track);
        st.playback.signal_path = AudioSignalPath::default();
        refresh_signal_path(&mut st);
        let next_gen = shared.state_gen.fetch_add(1, Ordering::SeqCst) + 1;
        (snapshot_playback_for_update(shared, &st.playback), next_gen)
    };

    shared.needs_post_stop_drain.store(false, Ordering::Release);
    wake_poller(shared);
    if !is_in_memory_queue_track_id(&track_album_id) && !track_album_id.starts_with("ext::") {
        let _ = shared.db.record_album_play(&track_album_id);
    }
    if !is_in_memory_queue_track_id(&track_id)
        && !is_in_memory_queue_track_id(&track_album_id)
        && !track_id.starts_with("ext::")
        && !track_album_id.starts_with("ext::")
    {
        let _ = shared.db.record_track_play(&track_id, &track_album_id);
    }
    emit_state(shared, &snapshot);
    emit_progress(shared, &make_progress_event(&snapshot));
    save_session_from_shared(shared);

    if is_dap_track {
        maybe_spawn_next_track_prefetch(shared, index, rel_offset, track_duration);
    } else {
        warm_ram_lookahead_for_next(shared, index);
    }
    if !start_paused {
        stage_gapless_next_if_eligible(shared, committed_gen);
    }

    Ok(snapshot)
}

fn load_online_queue_index(
    shared: &Arc<AudioShared>,
    index: usize,
    preserve_exclusive_fallback: bool,
) -> AppResult<PlaybackState> {
    load_online_queue_index_with_offset(shared, index, preserve_exclusive_fallback, None)
}

fn load_online_queue_index_with_offset(
    shared: &Arc<AudioShared>,
    index: usize,
    preserve_exclusive_fallback: bool,
    initial_start_secs: Option<f64>,
) -> AppResult<PlaybackState> {
    let my_load_seq = shared.load_seq.fetch_add(1, Ordering::SeqCst) + 1;
    shared.wireless_lookahead.clear();

    let entry = {
        let st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        st.online_queue
            .get(index)
            .cloned()
            .ok_or_else(|| {
                AppError::InvalidInput(format!("Online queue index {} out of range", index))
            })?
    };

    if entry.track.url.trim().is_empty() {
        return Err(AppError::InvalidInput(
            "Online audio stream URL is empty".to_string(),
        ));
    }

    let preserved_rel = initial_start_secs
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(0.0);
    let clean_start = (preserved_rel > 0.000_5).then_some(preserved_rel);

    let (
        saved_device,
        saved_exclusive,
        bit_perfect_mode,
        saved_volume,
        dac_lock_delay_ms,
        dsd_target_sample_rate,
        prev_active_device,
        prev_effective_exclusive,
        prev_fallback_reason,
        needs_anti_pop_drain,
    ) = {
        let st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        let drain = st.loaded_source.is_some()
            && st.playback.is_playing
            && (st.prev_loaded_dop_active
                || gapless_cue::should_drain_before_switch(
                    st.prev_loaded_sample_rate,
                    0,
                    st.prev_loaded_is_dsd,
                    false,
                    st.anti_pop_drain_enabled,
                ));
        (
            st.playback.audio_device.clone(),
            st.playback.wasapi_exclusive,
            st.playback.bit_perfect_mode,
            st.playback.volume,
            st.dac_lock_delay_ms,
            st.dsd_target_sample_rate,
            st.playback.active_audio_device.clone(),
            st.effective_wasapi_exclusive,
            st.playback.device_fallback_reason.clone(),
            drain,
        )
    };
    let had_prior_runtime_fallback =
        preserve_exclusive_fallback && prev_fallback_reason.is_some();

    shared.state_gen.fetch_add(1, Ordering::SeqCst);
    let load_res = with_engine(shared, |eng| {
        if shared.load_seq.load(Ordering::SeqCst) != my_load_seq {
            return Ok(None);
        }
        let _ = eng.clear_appended_playlist();
        if needs_anti_pop_drain {
            let _ = eng.set_paused(true);
            thread::sleep(Duration::from_millis(25));
            let _ = eng.stop();
        }
        let output_info = prepare_output_on_engine(
            eng,
            &saved_device,
            saved_exclusive,
            bit_perfect_mode,
            saved_volume,
            dac_lock_delay_ms,
            &prev_active_device,
            prev_effective_exclusive,
            prev_fallback_reason,
            preserve_exclusive_fallback,
        );
        let (dsp_label, _) = eng.configure_audio_filters(false, "pcm", dsd_target_sample_rate, 0);
        let _ = eng.set_property_string("audio-samplerate", "0");
        let _ = eng.set_property_string("audio-channels", MPV_AUDIO_CHANNELS_AUTO_SAFE);
        let _ = eng.drain_events();
        eng.load_stream(
            &entry.track.url,
            entry.user_agent.as_deref(),
            &entry.headers,
            clean_start,
        )?;
        Ok(Some((output_info, dsp_label)))
    });

    let ((effective_device, target_exclusive, fallback_reason, live_devices), dsp_label) =
        match load_res {
            Ok(Some(info)) => info,
            Ok(None) => {
                let st = shared
                    .state
                    .lock()
                    .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
                return Ok(snapshot_playback_for_update(shared, &st.playback));
            }
            Err(err) => {
                if shared.load_seq.load(Ordering::SeqCst) == my_load_seq {
                    let msg = format!("加载在线音频《{}》失败：{}", entry.track.title, err);
                    record_and_emit_playback_error(shared, &msg);
                }
                return Err(err);
            }
        };

    shared.idle_release.notify_playback_started();
    let pro_audio_active = shared.pro_audio_elevated.load(Ordering::Acquire);
    let snapshot = {
        let mut st = shared
            .state
            .lock()
            .map_err(|_| AppError::Internal("Audio state lock poisoned".to_string()))?;
        if shared.load_seq.load(Ordering::SeqCst) != my_load_seq {
            return Ok(snapshot_playback_for_update(shared, &st.playback));
        }
        st.loaded_source = Some(entry.track.url.clone());
        st.loaded_disk_source = None;
        st.file_loaded = false;
        st.is_network_stream = true;
        st.stream_started_at = Some(Instant::now());
        st.online_queue_index = index;
        st.last_boundary_advance_at = None;
        st.pending_restore_position_secs = None;
        st.pending_seek_on_load_secs = clean_start;
        st.gapless_appended_index = None;
        st.gapless_target_playlist_pos = None;
        st.prev_loaded_sample_rate = 0;
        st.prev_loaded_channels = 0;
        st.prev_loaded_is_dsd = false;
        st.prev_loaded_dop_active = false;
        st.dop_fallback_forced_for_track = None;
        st.channel_guard_forced_for_track = None;
        st.effective_wasapi_exclusive = target_exclusive;
        st.retry_stage = 0;
        st.dsd_filter_tier = 0;
        st.dsp_state = dsp_label;
        st.decoder_name.clear();
        st.out_sample_rate = 0;
        st.out_format_raw.clear();
        st.out_channels = 0;
        st.cached_live_devices = live_devices;
        st.known_device_ids = st.cached_live_devices.iter().map(|d| d.id.clone()).collect();
        let runtime_failure_still_active =
            had_prior_runtime_fallback && effective_device != st.playback.audio_device;
        let classified = refresh_output_device_routing(
            &st.playback.audio_device,
            st.saved_device_name.as_deref(),
            &effective_device,
            &st.cached_live_devices,
            false,
            runtime_failure_still_active || (saved_exclusive && !target_exclusive),
            fallback_reason.as_deref(),
        );
        st.playback.active_audio_device = effective_device;
        st.playback.standby_device_name = classified.standby_device_name;
        st.playback.device_fallback_reason = classified.runtime_fallback_reason;
        st.playback.idle_exclusive_released = false;
        st.playback.configured_device_name = resolve_friendly_device_name(
            &st.playback.audio_device,
            &st.cached_live_devices,
            st.saved_device_name.as_deref(),
        );
        let active_saved = if st.playback.active_audio_device == st.playback.audio_device {
            st.saved_device_name.as_deref()
        } else {
            None
        };
        st.playback.active_device_name = resolve_friendly_device_name(
            &st.playback.active_audio_device,
            &st.cached_live_devices,
            active_saved,
        );
        st.playback.playback_error = None;
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.ram_preload_active = false;
        st.playback.ram_preload_bytes = 0;
        st.playback.dop_active = false;
        st.playback.pro_audio_active = pro_audio_active;
        st.playback.channel_guard_active = false;
        st.playback.channel_guard_note = None;
        let is_cloud = entry.track.is_cloud_stream;
        st.playback.is_playing = true;
        st.playback.is_audition = true;
        st.playback.audition_track = Some(entry.track);
        st.playback.current_track = None;
        st.playback.position_secs = preserved_rel;
        st.playback.duration_secs = 0.0;
        st.playback.bitrate_kbps = 0;
        st.playback.codec_info = if is_cloud {
            "云端无损 · 缓冲中...".to_string()
        } else {
            "在线试听 · 缓冲中...".to_string()
        };
        st.playback.sample_rate = 0;
        st.playback.bit_depth = 0;
        st.playback.channels = 2;
        st.playback.signal_path = AudioSignalPath::default();
        refresh_signal_path(&mut st);
        shared.state_gen.fetch_add(1, Ordering::SeqCst);
        snapshot_playback_for_update(shared, &st.playback)
    };

    shared.needs_post_stop_drain.store(false, Ordering::Release);
    wake_poller(shared);
    emit_state(shared, &snapshot);
    emit_progress(shared, &make_progress_event(&snapshot));
    Ok(snapshot)
}

fn retry_current_load_after_error(
    shared: &Arc<AudioShared>,
    target_device: &str,
    target_exclusive: bool,
) {
    enum RetrySource {
        Local {
            path: String,
            sacd_track_no: Option<u32>,
            start_secs: Option<f64>,
            is_dsd: bool,
            source_channels: u16,
            cg_forced: bool,
        },
        Online {
            entry: OnlineQueueEntry,
            start_secs: Option<f64>,
        },
        None,
    }

    let (
        source,
        bit_perfect_mode,
        saved_volume,
        channel_guard_enabled,
        dsd_target_sr,
        dsd_tier,
        friendly_hint,
    ) = {
        let Ok(st) = shared.state.lock() else {
            return;
        };
        let rel_pos = if st.playback.position_secs.is_finite() && st.playback.position_secs > 0.0 {
            st.playback.position_secs
        } else {
            0.0
        };
        let src = if st.playback.is_audition {
            st.online_queue
                .get(st.online_queue_index)
                .cloned()
                .map(|entry| RetrySource::Online {
                    entry,
                    start_secs: (rel_pos > 0.000_5).then_some(rel_pos),
                })
                .unwrap_or(RetrySource::None)
        } else if let Some(path) = st
            .loaded_disk_source
            .clone()
            .or_else(|| st.loaded_source.clone())
        {
            let sacd_track_no = st
                .playback
                .current_track
                .as_ref()
                .and_then(|t| sacd_iso::parse_sacd_track_uri(t.cue_path.as_deref()));
            let base_start = if sacd_track_no.is_some() {
                0.0
            } else {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| t.start_secs.max(0.0))
                    .unwrap_or(0.0)
            };
            let total_start = base_start + rel_pos;
            let start = (total_start > 0.000_5).then_some(total_start);
            let is_dsd = sacd_track_no.is_some()
                || st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                    .unwrap_or(false);
            let source_channels = st
                .playback
                .current_track
                .as_ref()
                .map(|t| t.channels)
                .filter(|&c| c > 0)
                .unwrap_or(st.playback.channels);
            let cg_forced = st.channel_guard_forced_for_track.is_some()
                && st.channel_guard_forced_for_track
                    == st.playback.current_track.as_ref().map(|t| t.id.clone());
            RetrySource::Local {
                path,
                sacd_track_no,
                start_secs: start,
                is_dsd,
                source_channels,
                cg_forced,
            }
        } else {
            RetrySource::None
        };
        (
            src,
            st.playback.bit_perfect_mode,
            st.playback.volume,
            st.playback.channel_guard_enabled,
            st.dsd_target_sample_rate,
            st.dsd_filter_tier,
            st.playback.active_device_name.clone(),
        )
    };

    let engine_vol = if bit_perfect_mode {
        100.0
    } else {
        saved_volume as f64
    };
    shared.state_gen.fetch_add(1, Ordering::SeqCst);
    let reload_res: AppResult<(
        Option<(String, u8)>,
        Option<String>,
        ChannelGuardDecision,
        Option<f64>,
    )> = match source {
        RetrySource::Local {
            path,
            sacd_track_no,
            start_secs,
            is_dsd,
            source_channels,
            cg_forced,
        } => {
            let effective_target = if let Some(track_no) = sacd_track_no {
                let srv = get_or_init_sacd_server(shared);
                match srv.and_then(|s| s.register_track_dsf(Path::new(&path), track_no)) {
                    Ok(url) => url,
                    Err(err) => {
                        let msg = format!("SACD ISO 回退虚拟 DSF 失败：{err}");
                        record_and_emit_playback_error(shared, &msg);
                        return;
                    }
                }
            } else {
                path
            };
            let dac_max_ch = if target_exclusive && source_channels > 2 {
                dac_caps::probe_dac_capabilities(target_device, &friendly_hint).max_channels
            } else {
                0
            };
            let effective_cg = channel_guard_enabled
                || cg_forced
                || (target_exclusive && dac_max_ch > 0 && dac_max_ch < source_channels);
            let cg_decision = channel_guard::evaluate_channel_guard(
                effective_cg,
                target_exclusive,
                source_channels,
                dac_max_ch,
            );
            with_engine(shared, |eng| {
                let _ = eng.clear_appended_playlist();
                let _ = eng.set_property_string("audio-device", target_device);
                let _ = eng.set_property_string(
                    "audio-exclusive",
                    if target_exclusive { "yes" } else { "no" },
                );
                let _ = eng.set_property_string("replaygain", "no");
                let _ = eng.set_property_string("audio-normalize-downmix", "no");
                let _ = eng.set_property_string("audio-pitch-correction", "no");
                let _ = eng.set_property_string("audio-format", "no");
                let _ = eng.set_property_string("audio-samplerate", "0");
                let _ = eng.set_property_string(
                    "audio-channels",
                    cg_decision.mpv_audio_channels_value(),
                );
                let _ = eng.set_gapless_mode(target_exclusive || bit_perfect_mode);
                let _ = eng.set_volume(engine_vol);
                // Retry path always uses direct disk / virtual DSF + SoX PCM for DSD (never re-enters failed DoP loopback).
                let dsp_res =
                    eng.configure_audio_filters(is_dsd, "pcm", dsd_target_sr, dsd_tier);
                let _ = eng.command(&["ao-reload"]);
                let _ = eng.drain_events();
                eng.load_target(&effective_target, start_secs)?;
                Ok((Some(dsp_res), Some(effective_target), cg_decision, start_secs))
            })
        }
        RetrySource::Online { entry, start_secs } => with_engine(shared, |eng| {
            let _ = eng.clear_appended_playlist();
            let _ = eng.set_property_string("audio-device", target_device);
            let _ = eng.set_property_string(
                "audio-exclusive",
                if target_exclusive { "yes" } else { "no" },
            );
            let _ = eng.set_property_string("replaygain", "no");
            let _ = eng.set_property_string("audio-normalize-downmix", "no");
            let _ = eng.set_property_string("audio-pitch-correction", "no");
            let _ = eng.set_property_string("audio-format", "no");
            let _ = eng.set_property_string("audio-samplerate", "0");
            let _ = eng.set_property_string("audio-channels", MPV_AUDIO_CHANNELS_AUTO_SAFE);
            let _ = eng.set_gapless_mode(target_exclusive || bit_perfect_mode);
            let _ = eng.set_volume(engine_vol);
            let dsp_res = eng.configure_audio_filters(false, "pcm", dsd_target_sr, 0);
            let _ = eng.command(&["ao-reload"]);
            let _ = eng.drain_events();
            eng.load_stream(
                &entry.track.url,
                entry.user_agent.as_deref(),
                &entry.headers,
                start_secs,
            )?;
            Ok((Some(dsp_res), None, ChannelGuardDecision::BypassStereo, start_secs))
        }),
        RetrySource::None => return,
    };

    match reload_res {
        Ok((dsp_opt, local_retry_path, cg_decision, retry_start_secs)) => {
            shared.idle_release.notify_playback_started();
            let snapshot = {
                let Ok(mut st) = shared.state.lock() else {
                    return;
                };
                if let Some(p) = local_retry_path {
                    st.loaded_source = Some(p);
                }
                st.file_loaded = false;
                st.pending_seek_on_load_secs = retry_start_secs;
                st.gapless_appended_index = None;
                st.gapless_target_playlist_pos = None;
                st.prev_loaded_dop_active = false;
                st.playback.dop_active = false;
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
                st.playback.channel_guard_active = cg_decision.is_fold_down();
                st.playback.channel_guard_note = cg_decision.summary_note();
                if let Some((dsp_label, used_tier)) = dsp_opt {
                    st.dsp_state = dsp_label;
                    st.dsd_filter_tier = used_tier;
                }
                st.out_sample_rate = 0;
                st.out_format_raw.clear();
                st.out_channels = if cg_decision.is_fold_down() { 2 } else { 0 };
                st.playback.is_playing = true;
                st.playback.idle_exclusive_released = false;
                st.playback.playback_error = None;
                let active_saved = if st.playback.active_audio_device == st.playback.audio_device {
                    st.saved_device_name.as_deref()
                } else {
                    None
                };
                st.playback.active_device_name = resolve_friendly_device_name(
                    &st.playback.active_audio_device,
                    &st.cached_live_devices,
                    active_saved,
                );
                refresh_signal_path(&mut st);
                shared.state_gen.fetch_add(1, Ordering::SeqCst);
                snapshot_playback_for_update(shared, &st.playback)
            };
            shared.needs_post_stop_drain.store(false, Ordering::Release);
            wake_poller(shared);
            emit_state(shared, &snapshot);
        }
        Err(err) => {
            let msg = format!("音频回退重试失败：{err}");
            record_and_emit_playback_error(shared, &msg);
        }
    }
}

/// Reload a wireless LAN HTTP stream directly from its raw remote URL at `resume_secs`
/// after a transient Wi-Fi roaming hiccup while preserving WASAPI Exclusive & USB DAC binding.
fn retry_lan_stream_after_disconnect(
    shared: &Arc<AudioShared>,
    expected_gen: u64,
    target_device: &str,
    target_exclusive: bool,
    backoff_ms: u64,
    resume_secs: f64,
) {
    shared.wireless_lookahead.clear();

    // Gentle interruptible backoff so explicit Stop/Next/Pause aborts immediately.
    let mut waited_ms = 0u64;
    while waited_ms < backoff_ms {
        if !shared.running.load(Ordering::Acquire)
            || shared.state_gen.load(Ordering::SeqCst) != expected_gen
        {
            return;
        }
        let step = (backoff_ms - waited_ms).min(50);
        thread::sleep(Duration::from_millis(step));
        waited_ms += step;
    }

    let (
        raw_url,
        is_dsd,
        source_channels,
        bit_perfect_mode,
        saved_volume,
        channel_guard_enabled,
        cg_forced,
        dsd_target_sr,
        dsd_tier,
        friendly_hint,
    ) = {
        let Ok(st) = shared.state.lock() else {
            return;
        };
        if shared.state_gen.load(Ordering::SeqCst) != expected_gen || st.playback.is_audition {
            return;
        }
        let Some(ref track) = st.playback.current_track else {
            return;
        };
        if !is_wireless_remote_http_url(&track.file_path) {
            return;
        }
        let is_dsd = is_dsd_format_or_path(&track.format, &track.file_path);
        let source_channels = if track.channels > 0 {
            track.channels
        } else {
            st.playback.channels.max(1)
        };
        let cg_forced = st.channel_guard_forced_for_track.as_deref() == Some(track.id.as_str());
        (
            track.file_path.clone(),
            is_dsd,
            source_channels,
            st.playback.bit_perfect_mode,
            st.playback.volume,
            st.playback.channel_guard_enabled,
            cg_forced,
            st.dsd_target_sample_rate,
            st.dsd_filter_tier,
            st.playback.active_device_name.clone(),
        )
    };

    let start_secs = (resume_secs.is_finite() && resume_secs > 0.05).then_some(resume_secs);
    let engine_vol = if bit_perfect_mode {
        100.0
    } else {
        saved_volume as f64
    };
    let dac_max_ch = if target_exclusive && source_channels > 2 {
        dac_caps::probe_dac_capabilities(target_device, &friendly_hint).max_channels
    } else {
        0
    };
    let effective_cg = channel_guard_enabled
        || cg_forced
        || (target_exclusive && dac_max_ch > 0 && dac_max_ch < source_channels);
    let cg_decision = channel_guard::evaluate_channel_guard(
        effective_cg,
        target_exclusive,
        source_channels,
        dac_max_ch,
    );

    shared.state_gen.fetch_add(1, Ordering::SeqCst);
    let reload_res = with_engine(shared, |eng| {
        let _ = eng.clear_appended_playlist();
        let _ = eng.set_property_string("audio-device", target_device);
        let _ = eng.set_property_string(
            "audio-exclusive",
            if target_exclusive { "yes" } else { "no" },
        );
        let _ = eng.set_property_string("replaygain", "no");
        let _ = eng.set_property_string("audio-normalize-downmix", "no");
        let _ = eng.set_property_string("audio-pitch-correction", "no");
        let _ = eng.set_property_string("audio-format", "no");
        let _ = eng.set_property_string("audio-samplerate", "0");
        let _ = eng.set_property_string("audio-channels", cg_decision.mpv_audio_channels_value());
        let _ = eng.set_gapless_mode(target_exclusive || bit_perfect_mode);
        let _ = eng.set_volume(engine_vol);
        let dsp_res = eng.configure_audio_filters(is_dsd, "pcm", dsd_target_sr, dsd_tier);
        let _ = eng.drain_events();
        eng.load_target(&raw_url, start_secs)?;
        Ok(dsp_res)
    });

    match reload_res {
        Ok((dsp_label, used_tier)) => {
            shared.idle_release.notify_playback_started();
            let snapshot = {
                let Ok(mut st) = shared.state.lock() else {
                    return;
                };
                st.loaded_source = Some(raw_url);
                st.loaded_disk_source = None;
                st.file_loaded = false;
                st.is_network_stream = true;
                st.stream_started_at = Some(Instant::now());
                st.pending_seek_on_load_secs = start_secs;
                st.gapless_appended_index = None;
                st.gapless_target_playlist_pos = None;
                st.dsp_state = dsp_label;
                st.dsd_filter_tier = used_tier;
                st.playback.is_playing = true;
                st.playback.position_secs = resume_secs.max(0.0);
                st.playback.idle_exclusive_released = false;
                st.playback.playback_error = None;
                refresh_signal_path(&mut st);
                shared.state_gen.fetch_add(1, Ordering::SeqCst);
                snapshot_playback_for_update(shared, &st.playback)
            };
            shared.needs_post_stop_drain.store(false, Ordering::Release);
            wake_poller(shared);
            emit_state(shared, &snapshot);
        }
        Err(err) => {
            warn!("Wireless LAN reconnect reload failed: {err}");
        }
    }
}

fn normalize_match_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let forward = stripped.replace('\\', "/");
    let trimmed = forward.trim_end_matches('/');
    trimmed.to_ascii_lowercase()
}

fn path_matches_targets(candidate: &str, normalized_targets: &[String]) -> bool {
    if candidate.trim().is_empty() || normalized_targets.is_empty() {
        return false;
    }
    let norm = normalize_match_path(Path::new(candidate));
    if norm.is_empty() {
        return false;
    }
    normalized_targets.iter().any(|target| {
        if target.is_empty() {
            return false;
        }
        norm == *target
            || (norm.len() > target.len()
                && norm.starts_with(target.as_str())
                && norm.as_bytes().get(target.len()) == Some(&b'/'))
    })
}

fn taskbar_meta_from_state(state: &PlaybackState) -> (bool, String) {
    if state.is_audition {
        if let Some(ref aud) = state.audition_track {
            let label = if aud.artist.trim().is_empty() {
                aud.title.clone()
            } else {
                format!("{} - {}", aud.title, aud.artist)
            };
            return (true, label);
        }
    }
    if let Some(ref tr) = state.current_track {
        let label = if tr.artist.trim().is_empty() {
            tr.title.clone()
        } else {
            format!("{} - {}", tr.title, tr.artist)
        };
        return (true, label);
    }
    (false, String::new())
}

fn sync_taskbar_thumb_from_state(shared: &AudioShared, state: &PlaybackState) {
    let (has_track, title) = taskbar_meta_from_state(state);
    if let Ok(mut meta) = shared.taskbar_meta.lock() {
        *meta = (has_track, title.clone());
    }
    let app = shared.app_handle.lock().ok().and_then(|g| g.clone());
    let thumb = shared.taskbar_thumb.lock().ok().and_then(|g| g.clone());
    if let (Some(app), Some(thumb)) = (app, thumb) {
        thumb.update_playback(
            &app,
            state.is_playing,
            has_track,
            state.position_secs,
            state.duration_secs,
            &title,
        );
    }
}

fn sync_taskbar_thumb_from_progress(shared: &AudioShared, progress: &PlaybackProgressEvent) {
    let app = shared.app_handle.lock().ok().and_then(|g| g.clone());
    let thumb = shared.taskbar_thumb.lock().ok().and_then(|g| g.clone());
    if let (Some(app), Some(thumb)) = (app, thumb) {
        let (has_track, title) = shared
            .taskbar_meta
            .lock()
            .map(|g| g.clone())
            .unwrap_or((false, String::new()));
        thumb.update_playback(
            &app,
            progress.is_playing,
            has_track,
            progress.position_secs,
            progress.duration_secs,
            &title,
        );
    }
}

fn resolve_smtc_album_title_for_shared(shared: &AudioShared, album_id: &str) -> String {
    let cached = match shared.cached_smtc_album_title.lock() {
        Ok(guard) => smtc_album_cache_lookup(&guard, album_id),
        Err(poisoned) => smtc_album_cache_lookup(&poisoned.into_inner(), album_id),
    };
    if let Some(title) = cached {
        return title;
    }
    let resolved = shared
        .db
        .get_local_album(album_id)
        .ok()
        .flatten()
        .map(|a| a.title)
        .unwrap_or_default();
    match shared.cached_smtc_album_title.lock() {
        Ok(mut guard) => *guard = Some((album_id.to_string(), resolved.clone())),
        Err(poisoned) => *poisoned.into_inner() = Some((album_id.to_string(), resolved.clone())),
    }
    resolved
}

fn sync_smtc_and_tray_from_state(shared: &AudioShared, state: &PlaybackState) {
    let smtc = shared.smtc.lock().ok().and_then(|g| g.clone());
    let tray = shared.tray.lock().ok().and_then(|g| g.clone());
    if smtc.is_none() && tray.is_none() {
        return;
    }

    let (has_track, title, artist, album, cover_path) = if state.is_audition {
        if let Some(ref aud) = state.audition_track {
            (
                true,
                aud.title.clone(),
                aud.artist.clone(),
                String::new(),
                None,
            )
        } else {
            (false, String::new(), String::new(), String::new(), None)
        }
    } else if let Some(ref tr) = state.current_track {
        let album_title = resolve_smtc_album_title_for_shared(shared, &tr.album_id);
        (
            true,
            tr.title.clone(),
            tr.artist.clone(),
            album_title,
            tr.cover_path.clone(),
        )
    } else {
        (false, String::new(), String::new(), String::new(), None)
    };

    let fingerprint: SmtcTrayFingerprint = (
        state.is_playing,
        has_track,
        title,
        artist,
        album,
        cover_path,
    );

    let changed = match shared.last_smtc_tray_fingerprint.lock() {
        Ok(mut guard) => smtc_fingerprint_changed(&mut guard, &fingerprint),
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            smtc_fingerprint_changed(&mut guard, &fingerprint)
        }
    };
    if !changed {
        return;
    }

    let (is_playing, has_track, title, artist, album, cover_path) = fingerprint;

    if let Some(ctrl) = smtc {
        ctrl.update(SmtcMetadata {
            is_playing,
            has_track,
            title: title.clone(),
            artist: artist.clone(),
            album,
            cover_path,
        });
    }
    if let Some(ctrl) = tray {
        ctrl.update(is_playing, &title, &artist);
    }
}

fn emit_state(shared: &AudioShared, state: &PlaybackState) {
    sync_taskbar_thumb_from_state(shared, state);
    sync_smtc_and_tray_from_state(shared, state);
    let emitter = shared.emitter.lock().ok().and_then(|g| g.clone());
    if let Some(cb) = emitter {
        let payload = if !state.queue_omitted
            && !state.queue.is_empty()
            && state.queue_revision > 0
        {
            let len = state.queue.len();
            if shared.last_emitted_queue_revision.load(Ordering::Acquire) == state.queue_revision
                && shared.last_emitted_queue_len.load(Ordering::Acquire) == len
            {
                state.slim_without_queue()
            } else {
                shared.last_emitted_queue_len.store(len, Ordering::Release);
                shared
                    .last_emitted_queue_revision
                    .store(state.queue_revision, Ordering::Release);
                let mut full = state.clone();
                full.queue_total = len;
                full.queue_omitted = false;
                full
            }
        } else if !state.queue_omitted && state.queue.is_empty() {
            shared.last_emitted_queue_len.store(0, Ordering::Release);
            shared
                .last_emitted_queue_revision
                .store(state.queue_revision, Ordering::Release);
            let mut empty = state.clone();
            empty.queue_total = 0;
            empty.queue_omitted = false;
            empty
        } else {
            state.clone()
        };
        cb(payload);
    }
}

fn emit_progress(shared: &AudioShared, progress: &PlaybackProgressEvent) {
    sync_taskbar_thumb_from_progress(shared, progress);
    let emitter = shared.progress_emitter.lock().ok().and_then(|g| g.clone());
    if let Some(cb) = emitter {
        cb(progress.clone());
    }
}

fn emit_error(shared: &AudioShared, message: &str) {
    let emitter = shared.error_emitter.lock().ok().and_then(|g| g.clone());
    if let Some(cb) = emitter {
        cb(message.to_string());
    }
}

/// RAII controller bound strictly to `hiresdesk-mpv-poller` so Win32 per-thread
/// `SetThreadExecutionState` (`PlaybackSleepGuard`) and MMCSS `"Pro Audio"` thread elevation
/// (`ProAudioThreadController`) are acquired ONLY during active playback and ALWAYS reverted on
/// the exact same OS thread when paused, stopped, end-of-queue reached, errored, idle-released, or dropped.
struct PollerThreadOsGuard<'a> {
    shared: &'a AudioShared,
    mmcss: ProAudioThreadController,
}

impl<'a> PollerThreadOsGuard<'a> {
    fn new(shared: &'a AudioShared) -> Self {
        Self {
            shared,
            mmcss: ProAudioThreadController::new(),
        }
    }

    fn sync(&mut self) {
        let should_elevate = if !self.shared.running.load(Ordering::Acquire) {
            false
        } else if let Ok(st) = self.shared.state.lock() {
            st.playback.is_playing
                && st.loaded_source.is_some()
                && !st.playback.idle_exclusive_released
                && st.playback.playback_error.is_none()
        } else {
            false
        };

        self.shared.sleep_guard.set_playing(should_elevate);
        let elevated = self.mmcss.set_playing(should_elevate);
        let prev = self
            .shared
            .pro_audio_elevated
            .swap(elevated, Ordering::AcqRel);
        if prev != elevated {
            if let Ok(mut st) = self.shared.state.lock() {
                st.playback.pro_audio_active = elevated;
            }
        }
    }
}

impl Drop for PollerThreadOsGuard<'_> {
    fn drop(&mut self) {
        self.mmcss.set_playing(false);
        self.shared
            .pro_audio_elevated
            .store(false, Ordering::Release);
        self.shared.sleep_guard.set_playing(false);
        if let Ok(mut slot) = self.shared.poller_thread.lock() {
            *slot = None;
        }
    }
}

fn poll_loop(shared: Arc<AudioShared>) {
    if let Ok(mut slot) = shared.poller_thread.lock() {
        *slot = Some(thread::current());
    }
    let mut os_guards = PollerThreadOsGuard::new(&shared);
    os_guards.sync();

    let mut last_progress_emit = Instant::now()
        .checked_sub(Duration::from_millis(250))
        .unwrap_or_else(Instant::now);
    let mut last_hotplug_check = Instant::now();
    let mut paused_countdown: Option<(u64, Instant)> = None;
    let mut next_sleep = shared
        .state
        .lock()
        .map(|st| {
            let watch = has_pending_hotplug_watch(&st);
            let mode = classify_poller_mode(
                st.loaded_source.is_some(),
                st.playback.is_playing,
                st.file_loaded,
            );
            match mode {
                PollerMode::ActiveOrLoading => Duration::ZERO,
                PollerMode::Idle | PollerMode::Paused => {
                    compute_idle_or_paused_sleep(mode, watch, false, None)
                        .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS))
                }
            }
        })
        .unwrap_or_else(|_| Duration::from_millis(IDLE_POLL_INTERVAL_MS));

    while shared.running.load(Ordering::Acquire) {
        if !next_sleep.is_zero() {
            thread::park_timeout(next_sleep);
        }
        if !shared.running.load(Ordering::Acquire) {
            break;
        }
        let outcome = poll_tick(&shared, &mut last_progress_emit, &mut paused_countdown);
        next_sleep = outcome.next_sleep;
        if outcome.should_check_hotplug
            && last_hotplug_check.elapsed() >= Duration::from_secs(2)
            && shared.running.load(Ordering::Acquire)
        {
            last_hotplug_check = Instant::now();
            hotplug_check_tick(&shared);
        }
        os_guards.sync();
    }
}

enum HotplugAction {
    None,
    RestoreSaved {
        device_id: String,
        wasapi_exclusive: bool,
        bit_perfect_mode: bool,
        saved_volume: u8,
        dac_lock_delay_ms: u32,
        was_playing_with_source: bool,
    },
    TakeoverUsbDac {
        device_id: String,
        device_name: String,
        dac_lock_delay_ms: u32,
        was_playing_with_source: bool,
    },
    FallbackDisconnected {
        wasapi_exclusive: bool,
        bit_perfect_mode: bool,
        saved_volume: u8,
        had_mid_playback_drop: bool,
        had_loaded_handle: bool,
        base_start_secs: f64,
        dropped_device_name: String,
    },
}

fn hotplug_check_tick(shared: &Arc<AudioShared>) {
    let live_devices = {
        let guard = match shared.engine.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let Some(eng) = guard.as_ref() else {
            return;
        };
        match eng.list_audio_devices() {
            Ok(list) => list,
            Err(_) => return,
        }
    };

    let live_ids: HashSet<String> = live_devices.iter().map(|d| d.id.clone()).collect();

    let action = {
        let mut st = match shared.state.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let prev_known = std::mem::replace(&mut st.known_device_ids, live_ids);
        st.cached_live_devices = live_devices.clone();

        let saved_dev = st.playback.audio_device.as_str();
        let saved_is_now_online =
            saved_dev != "auto" && live_devices.iter().any(|d| d.id == saved_dev);
        let saved_was_offline_or_inactive = st.playback.active_audio_device != saved_dev
            || st.playback.standby_device_name.is_some()
            || (st.playback.device_fallback_reason.is_some() && !prev_known.contains(saved_dev));
        let was_playing_with_source = st.playback.is_playing && st.loaded_source.is_some();

        if saved_is_now_online && saved_was_offline_or_inactive {
            HotplugAction::RestoreSaved {
                device_id: saved_dev.to_string(),
                wasapi_exclusive: st.playback.wasapi_exclusive,
                bit_perfect_mode: st.playback.bit_perfect_mode,
                saved_volume: st.playback.volume,
                dac_lock_delay_ms: st.dac_lock_delay_ms,
                was_playing_with_source,
            }
        } else if st.auto_switch_usb_dac && st.playback.active_audio_device == "auto" {
            if let Some(new_dac) = live_devices
                .iter()
                .find(|d| d.is_usb_dac && !prev_known.contains(&d.id))
            {
                HotplugAction::TakeoverUsbDac {
                    device_id: new_dac.id.clone(),
                    device_name: new_dac.name.clone(),
                    dac_lock_delay_ms: st.dac_lock_delay_ms,
                    was_playing_with_source,
                }
            } else {
                HotplugAction::None
            }
        } else if st.playback.active_audio_device != "auto"
            && !live_devices
                .iter()
                .any(|d| d.id == st.playback.active_audio_device)
        {
            let base_start_secs = if !st.playback.is_audition {
                st.playback
                    .current_track
                    .as_ref()
                    .filter(|t| !is_sacd_iso_track(t))
                    .map(|t| t.start_secs.max(0.0))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            HotplugAction::FallbackDisconnected {
                wasapi_exclusive: st.effective_wasapi_exclusive,
                bit_perfect_mode: st.playback.bit_perfect_mode,
                saved_volume: st.playback.volume,
                had_mid_playback_drop: was_playing_with_source,
                had_loaded_handle: st.loaded_source.is_some(),
                base_start_secs,
                dropped_device_name: st.playback.active_device_name.clone(),
            }
        } else {
            HotplugAction::None
        }
    };

    match action {
        HotplugAction::None => {}
        HotplugAction::RestoreSaved {
            device_id,
            wasapi_exclusive,
            bit_perfect_mode,
            saved_volume,
            dac_lock_delay_ms,
            was_playing_with_source,
        } => {
            dac_caps::clear_dac_caps_cache();
            info!("Hot-plug detected saved audio device reconnected: {}", device_id);
            let switch_ok = with_engine(shared, |eng| {
                if was_playing_with_source {
                    let _ = eng.set_paused(true);
                    thread::sleep(Duration::from_millis(20));
                }
                eng.set_property_string("audio-device", &device_id)?;
                let _ = eng.set_property_string(
                    "audio-exclusive",
                    if wasapi_exclusive { "yes" } else { "no" },
                );
                let _ = eng.set_gapless_mode(wasapi_exclusive || bit_perfect_mode);
                let _ = eng.set_dac_lock_delay_ms(dac_lock_delay_ms);
                let vol = if bit_perfect_mode {
                    100.0
                } else {
                    saved_volume as f64
                };
                let _ = eng.set_volume(vol);
                let _ = eng.command(&["ao-reload"]);
                if was_playing_with_source {
                    let _ = eng.set_paused(false);
                }
                Ok(())
            })
            .is_ok();
            if switch_ok {
                let snapshot = {
                    let Ok(mut st) = shared.state.lock() else {
                        return;
                    };
                    st.effective_wasapi_exclusive = wasapi_exclusive;
                    st.retry_stage = 0;
                    st.out_sample_rate = 0;
                    st.out_format_raw.clear();
                    st.out_channels = 0;
                    st.playback.active_audio_device = device_id.clone();
                    st.playback.standby_device_name = None;
                    st.playback.device_fallback_reason = None;
                    st.playback.configured_device_name = resolve_friendly_device_name(
                        &st.playback.audio_device,
                        &st.cached_live_devices,
                        st.saved_device_name.as_deref(),
                    );
                    st.playback.active_device_name = resolve_friendly_device_name(
                        &device_id,
                        &st.cached_live_devices,
                        st.saved_device_name.as_deref(),
                    );
                    refresh_signal_path(&mut st);
                    snapshot_playback_for_update(shared, &st.playback)
                };
                emit_state(shared, &snapshot);
            }
        }
        HotplugAction::TakeoverUsbDac {
            device_id,
            device_name,
            dac_lock_delay_ms,
            was_playing_with_source,
        } => {
            dac_caps::clear_dac_caps_cache();
            info!(
                "Hot-plug auto-takeover external USB DAC: {} ({})",
                device_name, device_id
            );
            let switch_ok = with_engine(shared, |eng| {
                if was_playing_with_source {
                    let _ = eng.set_paused(true);
                    thread::sleep(Duration::from_millis(20));
                }
                eng.set_property_string("audio-device", &device_id)?;
                let _ = eng.set_property_string("audio-exclusive", "yes");
                let _ = eng.set_gapless_mode(true);
                let _ = eng.set_dac_lock_delay_ms(dac_lock_delay_ms);
                let _ = eng.set_volume(100.0);
                let _ = eng.command(&["ao-reload"]);
                if was_playing_with_source {
                    let _ = eng.set_paused(false);
                }
                Ok(())
            })
            .is_ok();
            if switch_ok {
                let snapshot = {
                    let Ok(mut st) = shared.state.lock() else {
                        return;
                    };
                    st.effective_wasapi_exclusive = true;
                    st.retry_stage = 0;
                    st.out_sample_rate = 0;
                    st.out_format_raw.clear();
                    st.out_channels = 0;
                    st.playback.wasapi_exclusive = true;
                    st.playback.bit_perfect_mode = true;
                    st.playback.active_audio_device = device_id.clone();
                    st.playback.active_device_name = resolve_friendly_device_name(
                        &device_id,
                        &st.cached_live_devices,
                        Some(&device_name),
                    );
                    st.playback.standby_device_name = None;
                    st.playback.device_fallback_reason = None;
                    refresh_signal_path(&mut st);
                    snapshot_playback_for_update(shared, &st.playback)
                };
                emit_state(shared, &snapshot);
            }
        }
        HotplugAction::FallbackDisconnected {
            wasapi_exclusive,
            bit_perfect_mode,
            saved_volume,
            had_mid_playback_drop,
            had_loaded_handle,
            base_start_secs,
            dropped_device_name,
        } => {
            dac_caps::clear_dac_caps_cache();
            warn!(
                "Active audio device '{}' disconnected (mid_playback={}); pausing safely to protect speakers",
                dropped_device_name, had_mid_playback_drop
            );
            shared.load_seq.fetch_add(1, Ordering::SeqCst);
            shared.state_gen.fetch_add(1, Ordering::SeqCst);
            let live_pos = with_engine(shared, |eng| {
                let pos = if had_loaded_handle {
                    eng.get_property_f64("time-pos")
                } else {
                    None
                };
                if had_loaded_handle {
                    let _ = eng.clear_appended_playlist();
                    let _ = eng.set_paused(true);
                    let _ = eng.stop();
                }
                let _ = eng.set_property_string("audio-device", "auto");
                let _ = eng.set_gapless_mode(wasapi_exclusive || bit_perfect_mode);
                let _ = eng.set_volume(saved_volume.min(100) as f64);
                let _ = eng.command(&["ao-reload"]);
                let _ = eng.drain_events();
                Ok(pos)
            })
            .ok()
            .flatten();

            let snapshot = {
                let Ok(mut st) = shared.state.lock() else {
                    return;
                };
                if had_loaded_handle {
                    shared.idle_release.notify_stopped_or_track_changed();
                    shared.needs_post_stop_drain.store(true, Ordering::Release);
                    let preserved = live_pos
                        .filter(|p| p.is_finite() && *p >= 0.0)
                        .map(|abs_pos| (abs_pos - base_start_secs).max(0.0))
                        .map(|rel| {
                            if st.playback.duration_secs > 0.0 {
                                rel.min(st.playback.duration_secs)
                            } else {
                                rel
                            }
                        })
                        .unwrap_or_else(|| st.playback.position_secs.max(0.0));
                    st.playback.position_secs = preserved;
                    st.pending_restore_position_secs =
                        (preserved > 0.0).then_some(preserved);
                    st.pending_seek_on_load_secs = None;
                    st.loaded_source = None;
                    st.file_loaded = false;
                    st.gapless_appended_index = None;
                    st.gapless_target_playlist_pos = None;
                    st.prev_loaded_dop_active = false;
                    st.playback.is_playing = false;
                    st.playback.idle_exclusive_released = false;
                    st.playback.ram_preload_active = false;
                    st.playback.ram_preload_bytes = 0;
                    st.playback.dop_active = false;
                    st.playback.channel_guard_active = false;
                    st.playback.channel_guard_note = None;
                }
                st.retry_stage = 0;
                st.out_sample_rate = 0;
                st.out_format_raw.clear();
                st.out_channels = 0;
                st.playback.active_audio_device = "auto".to_string();
                st.playback.active_device_name = "系统默认".to_string();
                let friendly_hint = st
                    .saved_device_name
                    .as_deref()
                    .or(Some(dropped_device_name.as_str()));
                let classified = refresh_output_device_routing(
                    &st.playback.audio_device,
                    friendly_hint,
                    "auto",
                    &st.cached_live_devices,
                    had_mid_playback_drop,
                    false,
                    None,
                );
                st.playback.standby_device_name = classified.standby_device_name;
                st.playback.device_fallback_reason = classified.runtime_fallback_reason;
                refresh_signal_path(&mut st);
                shared.state_gen.fetch_add(1, Ordering::SeqCst);
                snapshot_playback_for_update(shared, &st.playback)
            };
            emit_state(shared, &snapshot);
            if had_mid_playback_drop {
                emit_progress(shared, &make_progress_event(&snapshot));
                save_session_from_shared(shared);
            }
        }
    }
}

enum PostPollAction {
    None,
    ClearAppendedPlaylist,
    VerifyLoadedSeek {
        expected_abs_secs: Option<f64>,
    },
    PauseOnDeviceDisconnect {
        safe_volume: f64,
        wasapi_exclusive: bool,
        bit_perfect_mode: bool,
    },
    ReleaseIdleExclusive,
    StopGracefully,
    SeekTo(f64),
    LoadIndex(usize),
    LoadOnlineIndex(usize),
    RetryLoad {
        target_device: String,
        target_exclusive: bool,
    },
    RetryLanStream {
        target_device: String,
        target_exclusive: bool,
        backoff_ms: u64,
        resume_secs: f64,
    },
    EmitError(String),
    SeamlessCueAdvance {
        next_index: usize,
        seek_to: Option<f64>,
    },
    GaplessAdvanced {
        track_id: String,
        album_id: String,
        next_index: usize,
        cleanup_prev_playlist_entry: bool,
    },
}

/// Record pause snapshot (idempotently) and evaluate the 3-second WASAPI Exclusive release
/// threshold. Returns `true` when the threshold fired and `st` transitioned to idle-released.
fn notify_and_poll_idle_exclusive_release(shared: &AudioShared, st: &mut AudioStateInner) -> bool {
    let now_ms = unix_now_ms();
    if st.playback.is_audition {
        if let Some(ref src) = st.loaded_source {
            shared.idle_release.notify_paused(
                now_ms,
                src,
                st.playback.position_secs,
                0.0,
                None,
            );
        }
    } else if let Some(ref cur) = st.playback.current_track {
        let base_start = if is_sacd_iso_track(cur) {
            0.0
        } else {
            cur.start_secs.max(0.0)
        };
        let src_path = if !cur.file_path.trim().is_empty() {
            cur.file_path.as_str()
        } else {
            st.loaded_disk_source
                .as_deref()
                .or(st.loaded_source.as_deref())
                .unwrap_or("")
        };
        shared.idle_release.notify_paused(
            now_ms,
            src_path,
            st.playback.position_secs,
            base_start,
            cur.end_secs,
        );
    }

    if let Some(bookmark) = shared.idle_release.poll_should_release(
        now_ms,
        st.playback.wasapi_exclusive && st.effective_wasapi_exclusive,
        st.playback.is_playing,
    ) {
        st.loaded_source = None;
        st.file_loaded = false;
        st.pending_seek_on_load_secs = None;
        st.gapless_appended_index = None;
        st.gapless_target_playlist_pos = None;
        st.playback.is_playing = false;
        if bookmark.position_secs.is_finite() && bookmark.position_secs >= 0.0 {
            st.playback.position_secs = if st.playback.duration_secs > 0.0 {
                bookmark.position_secs.min(st.playback.duration_secs)
            } else {
                bookmark.position_secs
            };
        }
        st.playback.idle_exclusive_released = true;
        refresh_signal_path(st);
        true
    } else {
        false
    }
}

fn suspend_exclusive_device_on_idle(
    shared: &Arc<AudioShared>,
    gen_before: u64,
    full_snapshot: Option<&PlaybackState>,
) {
    info!("Pause-idle threshold reached; stopping mpv to release WASAPI Exclusive lock");
    let should_emit = with_engine(shared, |eng| {
        if !shared.idle_release.is_released()
            || shared.state_gen.load(Ordering::SeqCst) != gen_before
        {
            return Ok(false);
        }
        let _ = eng.clear_appended_playlist();
        let _ = eng.set_paused(true);
        let _ = eng.stop();
        let _ = eng.drain_events();
        Ok(true)
    })
    .unwrap_or(true);
    if should_emit {
        shared.needs_post_stop_drain.store(true, Ordering::Release);
        if let Some(snapshot) = full_snapshot {
            emit_state(shared, snapshot);
        }
    }
}

fn poll_tick(
    shared: &Arc<AudioShared>,
    last_progress_emit: &mut Instant,
    paused_countdown: &mut Option<(u64, Instant)>,
) -> PollTickOutcome {
    let default_sleep = Duration::from_millis(gapless_cue::DEFAULT_POLL_INTERVAL_MS);
    let gen_before = shared.state_gen.load(Ordering::SeqCst);
    let load_seq_now = shared.load_seq.load(Ordering::Acquire);
    let release_exclusive_on_pause = shared.idle_release.is_enabled();
    let pro_audio_active = shared.pro_audio_elevated.load(Ordering::Acquire);

    // Phase 1: Acquire `shared.state` briefly FIRST to classify Idle / Paused / ActiveOrLoading
    // BEFORE locking `shared.engine` or executing synchronous `libmpv` FFI calls.
    let (mode, pending_hotplug_watch) = {
        let mut st = match shared.state.lock() {
            Ok(g) => g,
            Err(_) => {
                return PollTickOutcome {
                    next_sleep: default_sleep,
                    should_check_hotplug: false,
                };
            }
        };
        let has_loaded = st.loaded_source.is_some();
        if !has_loaded {
            st.file_loaded = false;
            st.playback.is_playing = false;
        }
        let watch = has_pending_hotplug_watch(&st);
        let m = classify_poller_mode(has_loaded, st.playback.is_playing, st.file_loaded);
        (m, watch)
    };

    // Fast-path A: Idle / Stopped (`!has_loaded_source`).
    // Run `eng.drain_events()` at most ONCE after stop/unload; subsequent idle ticks execute
    // ZERO `shared.engine` locks and ZERO `libmpv` FFI calls!
    if mode == PollerMode::Idle {
        *paused_countdown = None;
        if shared.needs_post_stop_drain.load(Ordering::Acquire)
            && shared.needs_post_stop_drain.swap(false, Ordering::AcqRel)
        {
            if let Ok(guard) = shared.engine.lock() {
                if let Some(eng) = guard.as_ref() {
                    let _ = eng.drain_events();
                }
            }
        }
        let idle_sleep = compute_idle_or_paused_sleep(
            PollerMode::Idle,
            pending_hotplug_watch,
            false,
            None,
        )
        .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS));
        return PollTickOutcome {
            next_sleep: idle_sleep,
            should_check_hotplug: pending_hotplug_watch,
        };
    }

    enum EnginePollSnapshot {
        PausedSettled,
        Full {
            events: Vec<MpvEventKind>,
            err_live_devices: Option<Vec<AudioDeviceInfo>>,
            time_pos: Option<f64>,
            mpv_duration: Option<f64>,
            mpv_paused: Option<bool>,
            paused_for_cache: bool,
            playlist_pos: Option<u32>,
            src_sr_mpv: Option<u32>,
            src_fmt_mpv: Option<String>,
            src_ch_mpv: Option<u16>,
            codec_name: Option<String>,
            out_sr_mpv: Option<u32>,
            out_fmt_mpv: Option<String>,
            out_ch_mpv: Option<u16>,
            audio_bitrate_bps: Option<f64>,
        },
    }

    let engine_snapshot = {
        let guard = match shared.engine.lock() {
            Ok(g) => g,
            Err(_) => {
                return PollTickOutcome {
                    next_sleep: default_sleep,
                    should_check_hotplug: true,
                };
            }
        };
        let Some(eng) = guard.as_ref() else {
            let sleep = if mode == PollerMode::Paused {
                Duration::from_millis(PAUSED_POLL_INTERVAL_MS)
            } else {
                default_sleep
            };
            return PollTickOutcome {
                next_sleep: sleep,
                should_check_hotplug: pending_hotplug_watch,
            };
        };

        let events = eng.drain_events();
        let mpv_paused = eng.get_property_bool("pause");

        // Fast-path B check: when Paused with no external unpause and no lifecycle events,
        // skip all heavy audio-format/time/bitrate FFI property reads (1 FFI read instead of 11).
        let stay_paused_fast_path = mode == PollerMode::Paused
            && mpv_paused != Some(false)
            && !events
                .iter()
                .any(|ev| !matches!(ev, MpvEventKind::PropertyChange { .. }));

        if stay_paused_fast_path {
            EnginePollSnapshot::PausedSettled
        } else {
            let has_error_event = events.iter().any(|ev| {
                matches!(
                    ev,
                    MpvEventKind::EndFile {
                        reason: MPV_END_FILE_REASON_ERROR,
                        ..
                    }
                )
            });
            let err_live_devices = if has_error_event {
                eng.list_audio_devices().ok()
            } else {
                None
            };
            let time_pos = eng.get_property_f64("time-pos");
            let mpv_duration = eng.get_property_f64("duration");
            let paused_for_cache = eng.get_property_bool("paused-for-cache").unwrap_or(false);
            let playlist_pos = eng.get_property_u32("playlist-pos");
            let src_sr_mpv = eng.get_property_u32("audio-params/samplerate");
            let src_fmt_mpv = eng.get_property_string("audio-params/format");
            let src_ch_mpv = eng.get_property_u16("audio-params/channel-count");
            let codec_name = eng.get_property_string("audio-codec-name");
            let out_sr_mpv = eng.get_property_u32("audio-out-params/samplerate");
            let out_fmt_mpv = eng.get_property_string("audio-out-params/format");
            let out_ch_mpv = eng.get_property_u16("audio-out-params/channel-count");
            let audio_bitrate_bps = eng.get_property_f64("audio-bitrate");
            EnginePollSnapshot::Full {
                events,
                err_live_devices,
                time_pos,
                mpv_duration,
                mpv_paused,
                paused_for_cache,
                playlist_pos,
                src_sr_mpv,
                src_fmt_mpv,
                src_ch_mpv,
                codec_name,
                out_sr_mpv,
                out_fmt_mpv,
                out_ch_mpv,
                audio_bitrate_bps,
            }
        }
    };

    // Fast-path B: Paused (`has_loaded_source && file_loaded && !is_playing`).
    if matches!(engine_snapshot, EnginePollSnapshot::PausedSettled) {
        let (released_now, countdown_active, watch_now, snapshot_opt) = {
            let mut st = match shared.state.lock() {
                Ok(g) => g,
                Err(_) => {
                    return PollTickOutcome {
                        next_sleep: Duration::from_millis(PAUSED_POLL_INTERVAL_MS),
                        should_check_hotplug: true,
                    };
                }
            };
            if shared.state_gen.load(Ordering::SeqCst) != gen_before {
                return PollTickOutcome {
                    next_sleep: default_sleep,
                    should_check_hotplug: true,
                };
            }
            if st.loaded_source.is_none() {
                st.file_loaded = false;
                st.playback.is_playing = false;
                *paused_countdown = None;
                let watch = has_pending_hotplug_watch(&st);
                let idle_sleep =
                    compute_idle_or_paused_sleep(PollerMode::Idle, watch, false, None)
                        .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS));
                return PollTickOutcome {
                    next_sleep: idle_sleep,
                    should_check_hotplug: watch,
                };
            }

            let mut paused_structural_changed = false;
            if st.playback.pro_audio_active != pro_audio_active {
                st.playback.pro_audio_active = pro_audio_active;
                paused_structural_changed = true;
            }

            let released = if st.playback.idle_exclusive_released
                || shared.idle_release.is_released()
            {
                false
            } else if !st.playback.is_playing && st.loaded_source.is_some() {
                notify_and_poll_idle_exclusive_release(shared, &mut st)
            } else {
                false
            };

            if released {
                paused_structural_changed = true;
            } else if refresh_signal_path(&mut st) {
                paused_structural_changed = true;
            }

            let watch = has_pending_hotplug_watch(&st);
            let active_countdown = !released
                && release_exclusive_on_pause
                && st.playback.wasapi_exclusive
                && st.effective_wasapi_exclusive
                && !st.playback.idle_exclusive_released
                && !shared.idle_release.is_released();

            let snap = if paused_structural_changed {
                Some(snapshot_playback_for_update(shared, &st.playback))
            } else {
                None
            };
            (released, active_countdown, watch, snap)
        };

        if shared.state_gen.load(Ordering::SeqCst) != gen_before {
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }

        if released_now {
            *paused_countdown = None;
            suspend_exclusive_device_on_idle(shared, gen_before, snapshot_opt.as_ref());
            *last_progress_emit = Instant::now();
            let idle_sleep =
                compute_idle_or_paused_sleep(PollerMode::Idle, watch_now, false, None)
                    .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS));
            return PollTickOutcome {
                next_sleep: idle_sleep,
                should_check_hotplug: watch_now,
            };
        }

        if let Some(ref snapshot) = snapshot_opt {
            emit_state(shared, snapshot);
        }

        let remaining = if countdown_active {
            let started = match *paused_countdown {
                Some((seq, inst)) if seq == load_seq_now => inst,
                _ => {
                    let now = Instant::now();
                    *paused_countdown = Some((load_seq_now, now));
                    now
                }
            };
            let threshold = Duration::from_millis(shared.idle_release.threshold_ms());
            Some(threshold.saturating_sub(started.elapsed()))
        } else {
            *paused_countdown = None;
            None
        };

        let paused_sleep = compute_idle_or_paused_sleep(
            PollerMode::Paused,
            watch_now,
            countdown_active,
            remaining,
        )
        .unwrap_or_else(|| Duration::from_millis(PAUSED_POLL_INTERVAL_MS));

        return PollTickOutcome {
            next_sleep: paused_sleep,
            should_check_hotplug: true,
        };
    }

    *paused_countdown = None;
    let EnginePollSnapshot::Full {
        events,
        err_live_devices,
        time_pos,
        mpv_duration,
        mpv_paused,
        paused_for_cache,
        playlist_pos,
        src_sr_mpv,
        src_fmt_mpv,
        src_ch_mpv,
        codec_name,
        out_sr_mpv,
        out_fmt_mpv,
        out_ch_mpv,
        audio_bitrate_bps,
    } = engine_snapshot
    else {
        return PollTickOutcome {
            next_sleep: default_sleep,
            should_check_hotplug: true,
        };
    };

    let mut structural_changed = false;
    let mut progress_changed = false;
    let mut action = PostPollAction::None;

    let (
        full_snapshot,
        progress_event,
        periodic_session,
        deferred_prefetch,
        wireless_lookahead_target,
        adaptive_sleep,
        has_loaded_after,
        watch_after,
    ) = {
        let mut st = match shared.state.lock() {
            Ok(g) => g,
            Err(_) => {
                return PollTickOutcome {
                    next_sleep: default_sleep,
                    should_check_hotplug: true,
                };
            }
        };

        if st.playback.pro_audio_active != pro_audio_active {
            st.playback.pro_audio_active = pro_audio_active;
            structural_changed = true;
        }

        // Discard this engine snapshot if a control command (`stop`, `release_for_library_delete`,
        // `load_*`, `pause`, `resume`) mutated playback while we were outside the state lock.
        if shared.state_gen.load(Ordering::SeqCst) != gen_before {
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }

        // If no source is currently loaded (stopped / released), ignore late async mpv
        // events and properties so stale metadata or `pause=no` cannot resurrect playback state.
        if st.loaded_source.is_none() {
            st.file_loaded = false;
            st.playback.is_playing = false;
            let watch = has_pending_hotplug_watch(&st);
            let idle_sleep = compute_idle_or_paused_sleep(PollerMode::Idle, watch, false, None)
                .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS));
            return PollTickOutcome {
                next_sleep: idle_sleep,
                should_check_hotplug: watch,
            };
        }

        // Detect seamless gapless transition inside libmpv's internal playlist (`loadfile <next> append`).
        let gapless_just_advanced = if let (Some(appended_idx), Some(target_pos)) =
            (st.gapless_appended_index, st.gapless_target_playlist_pos)
        {
            if !st.playback.is_audition && playlist_pos.is_some_and(|p| p >= target_pos) {
                Some(appended_idx)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(next_idx) = gapless_just_advanced {
            st.gapless_appended_index = None;
            st.gapless_target_playlist_pos = None;
            if let Some(next_track) = st.playback.queue.get(next_idx).cloned() {
                let track_id = next_track.id.clone();
                let album_id = next_track.album_id.clone();
                st.file_loaded = true;
                st.loaded_source = Some(next_track.file_path.clone());
                st.loaded_disk_source = Some(next_track.file_path.clone());
                st.pending_seek_on_load_secs = None;
                st.prev_loaded_sample_rate = next_track.sample_rate;
                st.prev_loaded_channels = next_track.channels;
                st.prev_loaded_is_dsd = false;
                st.prev_loaded_dop_active = false;
                st.retry_stage = 0;
                st.last_deferred_prefetch_check = None;
                st.playback.queue_index = next_idx;
                st.playback.position_secs = time_pos.unwrap_or(0.0).max(0.0);
                st.playback.duration_secs = next_track.duration_secs;
                st.playback.sample_rate = next_track.sample_rate;
                st.playback.bit_depth = next_track.bit_depth;
                st.playback.channels = next_track.channels;
                st.playback.bitrate_kbps = next_track.bitrate_kbps;
                st.playback.codec_info = format_codec_badge(
                    &next_track.format,
                    next_track.sample_rate,
                    next_track.bit_depth,
                    next_track.channels,
                );
                st.playback.current_track = Some(next_track);
                st.playback.playback_error = None;
                st.playback.buffering = false;
                st.playback.buffering_text = None;
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
                st.playback.dop_active = false;
                st.playback.signal_path = AudioSignalPath::default();
                refresh_signal_path(&mut st);
                structural_changed = true;
                progress_changed = true;
                action = PostPollAction::GaplessAdvanced {
                    track_id,
                    album_id,
                    next_index: next_idx,
                    cleanup_prev_playlist_entry: true,
                };
            }
        }

        let is_dsd_track = !st.playback.is_audition
            && st
                .playback
                .current_track
                .as_ref()
                .map(|t| is_dsd_format_or_path(&t.format, &t.file_path))
                .unwrap_or(false);

        let mut eof_hit = false;
        let mut file_just_loaded = false;
        let mut verify_loaded_seek: Option<f64> = None;
        for ev in events {
            match ev {
                MpvEventKind::FileLoaded => {
                    st.file_loaded = true;
                    st.playback.playback_error = None;
                    st.playback.buffering = false;
                    st.playback.buffering_text = None;
                    verify_loaded_seek = st.pending_seek_on_load_secs.take();
                    file_just_loaded = true;
                    structural_changed = true;
                }
                MpvEventKind::EndFile { reason, error } => {
                    if reason == MPV_END_FILE_REASON_REDIRECT {
                        // Network stream HTTP 301/302 redirect — keep loading state intact.
                        debug!("mpv network stream redirected, awaiting final media");
                    } else if reason == MPV_END_FILE_REASON_EOF {
                        if gapless_just_advanced.is_some() {
                            // EOF belonged to the outgoing track that seamlessly transitioned into the appended track.
                            continue;
                        }
                        // Guard against premature EOF during network buffering/probe startup.
                        let stream_too_young = st.is_network_stream
                            && st.playback.duration_secs <= 0.0
                            && st.playback.position_secs < 0.5
                            && st
                                .stream_started_at
                                .map(|t| t.elapsed() < Duration::from_millis(1500))
                                .unwrap_or(false);
                        if st.file_loaded && !paused_for_cache && !stream_too_young {
                            eof_hit = true;
                        }
                    } else if reason == MPV_END_FILE_REASON_STOP
                        || reason == MPV_END_FILE_REASON_QUIT
                    {
                        if gapless_just_advanced.is_some() {
                            continue;
                        }
                        if st.file_loaded {
                            st.file_loaded = false;
                            st.playback.is_playing = false;
                            structural_changed = true;
                        }
                    } else if reason == MPV_END_FILE_REASON_ERROR {
                        warn!(
                            "mpv playback error code={} (retry_stage={}, active_dev={}, eff_excl={}, dsd_tier={}, dop={})",
                            error,
                            st.retry_stage,
                            st.playback.active_audio_device,
                            st.effective_wasapi_exclusive,
                            st.dsd_filter_tier,
                            st.playback.dop_active
                        );
                        // Self-healing USB DAC hot-unplug / power-off check: if the active non-auto
                        // device vanished from live enumeration, pause immediately (NEVER auto-blast
                        // laptop speakers at 100% volume and NEVER loop retries) while retaining exact timestamp.
                        let active_device_unplugged = st.playback.active_audio_device != "auto"
                            && err_live_devices.as_ref().is_some_and(|devs| {
                                !devs.iter().any(|d| {
                                    d.id.eq_ignore_ascii_case(&st.playback.active_audio_device)
                                })
                            });
                        if active_device_unplugged {
                            if let Some(ref devs) = err_live_devices {
                                st.cached_live_devices = devs.clone();
                                st.known_device_ids =
                                    devs.iter().map(|d| d.id.clone()).collect();
                            }
                            let dropped_name = st.playback.active_device_name.clone();
                            let base_off = if !st.playback.is_audition {
                                st.playback
                                    .current_track
                                    .as_ref()
                                    .filter(|t| !is_sacd_iso_track(t))
                                    .map(|t| t.start_secs.max(0.0))
                                    .unwrap_or(0.0)
                            } else {
                                0.0
                            };
                            let preserved = time_pos
                                .filter(|p| p.is_finite() && *p >= 0.0)
                                .map(|abs_pos| (abs_pos - base_off).max(0.0))
                                .map(|rel| {
                                    if st.playback.duration_secs > 0.0 {
                                        rel.min(st.playback.duration_secs)
                                    } else {
                                        rel
                                    }
                                })
                                .unwrap_or_else(|| st.playback.position_secs.max(0.0));
                            shared.idle_release.notify_stopped_or_track_changed();
                            st.playback.position_secs = preserved;
                            st.pending_restore_position_secs =
                                (preserved > 0.0).then_some(preserved);
                            st.pending_seek_on_load_secs = None;
                            st.playback.is_playing = false;
                            st.playback.idle_exclusive_released = false;
                            st.loaded_source = None;
                            st.file_loaded = false;
                            st.gapless_appended_index = None;
                            st.gapless_target_playlist_pos = None;
                            st.prev_loaded_dop_active = false;
                            st.retry_stage = 0;
                            st.out_sample_rate = 0;
                            st.out_format_raw.clear();
                            st.out_channels = 0;
                            st.playback.ram_preload_active = false;
                            st.playback.ram_preload_bytes = 0;
                            st.playback.dop_active = false;
                            st.playback.channel_guard_active = false;
                            st.playback.channel_guard_note = None;
                            st.playback.active_audio_device = "auto".to_string();
                            st.playback.active_device_name = "系统默认".to_string();
                            let friendly_hint = st
                                .saved_device_name
                                .as_deref()
                                .or(Some(dropped_name.as_str()));
                            let classified = refresh_output_device_routing(
                                &st.playback.audio_device,
                                friendly_hint,
                                "auto",
                                &st.cached_live_devices,
                                true,
                                false,
                                None,
                            );
                            st.playback.standby_device_name = classified.standby_device_name;
                            st.playback.device_fallback_reason =
                                classified.runtime_fallback_reason;
                            refresh_signal_path(&mut st);
                            action = PostPollAction::PauseOnDeviceDisconnect {
                                safe_volume: st.playback.volume.min(100) as f64,
                                wasapi_exclusive: st.effective_wasapi_exclusive,
                                bit_perfect_mode: st.playback.bit_perfect_mode,
                            };
                            structural_changed = true;
                            progress_changed = true;
                        } else if let Some(plan) = decide_lan_stream_reconnect(
                            active_device_unplugged,
                            st.playback.is_audition,
                            st.playback
                                .current_track
                                .as_ref()
                                .map(|t| t.file_path.as_str()),
                            {
                                let cur_id =
                                    st.playback.current_track.as_ref().map(|t| t.id.as_str());
                                if st.last_lan_retry_track_id.as_deref() == cur_id {
                                    st.lan_stream_retry_count
                                } else {
                                    0
                                }
                            },
                            time_pos,
                            st.playback.position_secs,
                            &st.playback.active_audio_device,
                            st.effective_wasapi_exclusive,
                        ) {
                            st.lan_stream_retry_count = plan.next_retry_count;
                            st.last_lan_retry_track_id =
                                st.playback.current_track.as_ref().map(|t| t.id.clone());
                            st.lan_stream_resume_anchor_secs = plan.resume_secs;
                            st.file_loaded = false;
                            st.playback.position_secs = plan.resume_secs;
                            st.pending_seek_on_load_secs =
                                (plan.resume_secs > 0.05).then_some(plan.resume_secs);
                            st.playback.buffering = true;
                            st.playback.buffering_text = Some(format!(
                                "无线连接波动，正在恢复播放（{}/{}）…",
                                plan.next_retry_count, MAX_LAN_STREAM_RETRIES
                            ));
                            st.playback.playback_error = None;
                            // Preserve active_audio_device & effective_wasapi_exclusive 100% untouched!
                            action = PostPollAction::RetryLanStream {
                                target_device: plan.target_device,
                                target_exclusive: plan.target_exclusive,
                                backoff_ms: plan.backoff_ms,
                                resume_secs: plan.resume_secs,
                            };
                            structural_changed = true;
                        } else if st.playback.dop_active && !st.file_loaded {
                            // DAC rejected raw DoP carrier rate: record track ID and retry via SoX 28-bit PCM
                            // before falling back to auto device or shared mode.
                            st.dop_fallback_forced_for_track =
                                st.playback.current_track.as_ref().map(|t| t.id.clone());
                            st.playback.dop_active = false;
                            st.prev_loaded_dop_active = false;
                            st.dsd_filter_tier =
                                if shared.soxr_unsupported.load(Ordering::Relaxed) {
                                    1
                                } else {
                                    0
                                };
                            st.playback.device_fallback_reason = Some(
                                "当前设备不支持该 DoP 采样率，已转为 28-bit PCM 输出"
                                    .to_string(),
                            );
                            action = PostPollAction::RetryLoad {
                                target_device: st.playback.active_audio_device.clone(),
                                target_exclusive: st.effective_wasapi_exclusive,
                            };
                        } else if !st.file_loaded
                            && st.effective_wasapi_exclusive
                            && !st.playback.dop_active
                            && !st.playback.is_audition
                            && !st.playback.channel_guard_active
                            && st.playback.channels.max(src_ch_mpv.unwrap_or(0)) > 2
                        {
                            // 5.1 / 7.1 multichannel stream init failed on 2-channel WASAPI Exclusive DAC:
                            // engage ITU-R BS.775 stereo fold-down on the same exclusive DAC with honest disclosure.
                            let detected_ch = st.playback.channels.max(src_ch_mpv.unwrap_or(0));
                            st.playback.channels = detected_ch;
                            st.channel_guard_forced_for_track =
                                st.playback.current_track.as_ref().map(|t| t.id.clone());
                            let fold_dec =
                                channel_guard::evaluate_channel_guard(true, true, detected_ch, 2);
                            st.playback.channel_guard_active = true;
                            st.playback.channel_guard_note = fold_dec.summary_note();
                            st.playback.device_fallback_reason =
                                build_fold_down_fallback_disclosure(
                                    detected_ch,
                                    2,
                                    &st.playback.active_device_name,
                                );
                            action = PostPollAction::RetryLoad {
                                target_device: st.playback.active_audio_device.clone(),
                                target_exclusive: st.effective_wasapi_exclusive,
                            };
                        } else if st.playback.ram_preload_active
                            && !st.file_loaded
                            && !st
                                .playback
                                .current_track
                                .as_ref()
                                .is_some_and(|t| {
                                    t.id.starts_with("optical::")
                                        && is_optical_loopback_url(&t.file_path)
                                })
                        {
                            // Loopback RAM preload URL failed before FileLoaded: retry direct disk path cleanly.
                            st.playback.ram_preload_active = false;
                            st.playback.ram_preload_bytes = 0;
                            action = PostPollAction::RetryLoad {
                                target_device: st.playback.active_audio_device.clone(),
                                target_exclusive: st.effective_wasapi_exclusive,
                            };
                        } else if is_dsd_track
                            && !st.file_loaded
                            && !st.playback.dop_active
                            && st.dsd_filter_tier < 2
                        {
                            if st.dsd_filter_tier == 0 {
                                shared.soxr_unsupported.store(true, Ordering::Relaxed);
                            }
                            st.dsd_filter_tier += 1;
                            action = PostPollAction::RetryLoad {
                                target_device: st.playback.active_audio_device.clone(),
                                target_exclusive: st.effective_wasapi_exclusive,
                            };
                        } else {
                            let title = if st.playback.is_audition {
                                st.playback.audition_track.as_ref().map(|t| t.title.as_str())
                            } else {
                                st.playback.current_track.as_ref().map(|t| t.title.as_str())
                            };
                            let (next_stage, step) = decide_error_recovery(
                                st.retry_stage,
                                &st.playback.active_audio_device,
                                st.effective_wasapi_exclusive,
                                error,
                                title,
                            );
                            st.retry_stage = next_stage;
                            st.file_loaded = false;
                            match step {
                                ErrorRecoveryStep::FallbackToAutoDevice { reason: fb_reason } => {
                                    st.playback.active_audio_device = "auto".to_string();
                                    st.playback.active_device_name = "系统默认".to_string();
                                    let classified = refresh_output_device_routing(
                                        &st.playback.audio_device,
                                        st.saved_device_name.as_deref(),
                                        "auto",
                                        &st.cached_live_devices,
                                        false,
                                        true,
                                        Some(&fb_reason),
                                    );
                                    st.playback.standby_device_name =
                                        classified.standby_device_name;
                                    st.playback.device_fallback_reason =
                                        classified.runtime_fallback_reason;
                                    action = PostPollAction::RetryLoad {
                                        target_device: "auto".to_string(),
                                        target_exclusive: st.effective_wasapi_exclusive,
                                    };
                                }
                                ErrorRecoveryStep::FallbackToSharedMode { reason: fb_reason } => {
                                    st.effective_wasapi_exclusive = false;
                                    let active_dev_id = st.playback.active_audio_device.clone();
                                    let classified = refresh_output_device_routing(
                                        &st.playback.audio_device,
                                        st.saved_device_name.as_deref(),
                                        &active_dev_id,
                                        &st.cached_live_devices,
                                        false,
                                        true,
                                        Some(&fb_reason),
                                    );
                                    st.playback.standby_device_name =
                                        classified.standby_device_name;
                                    st.playback.device_fallback_reason =
                                        classified.runtime_fallback_reason;
                                    action = PostPollAction::RetryLoad {
                                        target_device: active_dev_id,
                                        target_exclusive: false,
                                    };
                                }
                                ErrorRecoveryStep::Fail { message } => {
                                    shared.idle_release.notify_stopped_or_track_changed();
                                    shared.needs_post_stop_drain.store(true, Ordering::Release);
                                    st.playback.is_playing = false;
                                    st.loaded_source = None;
                                    st.loaded_disk_source = None;
                                    st.pending_seek_on_load_secs = None;
                                    st.gapless_appended_index = None;
                                    st.gapless_target_playlist_pos = None;
                                    st.prev_loaded_dop_active = false;
                                    st.playback.ram_preload_active = false;
                                    st.playback.ram_preload_bytes = 0;
                                    st.playback.dop_active = false;
                                    st.playback.channel_guard_active = false;
                                    st.playback.channel_guard_note = None;
                                    st.playback.playback_error = Some(message.clone());
                                    st.playback.signal_path = AudioSignalPath::default();
                                    refresh_signal_path(&mut st);
                                    action = PostPollAction::EmitError(message);
                                    structural_changed = true;
                                }
                            }
                        }
                    }
                }
                MpvEventKind::Shutdown => {
                    shared.idle_release.notify_stopped_or_track_changed();
                    st.playback.is_playing = false;
                    st.file_loaded = false;
                    structural_changed = true;
                }
                MpvEventKind::StartFile | MpvEventKind::PlaybackRestart => {
                    structural_changed = true;
                }
                MpvEventKind::PropertyChange { .. } => {
                    // Actual changed values below decide whether `structural_changed` is set.
                }
            }
        }

        if file_just_loaded && matches!(action, PostPollAction::None) {
            action = PostPollAction::VerifyLoadedSeek {
                expected_abs_secs: verify_loaded_seek,
            };
        }

        if st.file_loaded {
            if let Some(paused) = mpv_paused {
                if st.playback.is_playing == paused {
                    st.playback.is_playing = !paused;
                    if st.playback.is_playing {
                        shared.idle_release.notify_playback_started();
                        st.playback.idle_exclusive_released = false;
                    }
                    structural_changed = true;
                    progress_changed = true;
                }
            }
        }

        // CRITICAL: Never overwrite non-zero source `sample_rate` / `bit_depth` with `audio-params`
        // (which can reflect WASAPI/filter pipeline `s32` / `48kHz`). Only use `audio-params` as a
        // fallback when source telemetry was `0` (e.g. online streams).
        if !is_dsd_track {
            if st.playback.sample_rate == 0 {
                if let Some(rate) = src_sr_mpv.filter(|&r| r > 0) {
                    st.playback.sample_rate = rate;
                    structural_changed = true;
                }
            }
            if st.playback.bit_depth == 0 {
                if let Some(bits) = src_fmt_mpv.as_deref().and_then(bit_depth_from_mpv_format) {
                    st.playback.bit_depth = bits;
                    structural_changed = true;
                }
            }
        }
        if let Some(channels) = src_ch_mpv.filter(|&c| c > 0) {
            if st.playback.channels == 0
                || st.playback.is_audition
                || (!is_dsd_track && !st.playback.dop_active && channels > 2 && st.playback.channels <= 2)
            {
                if st.playback.channels != channels {
                    st.playback.channels = channels;
                    structural_changed = true;
                }
            }
        }

        if let Some(codec) = codec_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if st.decoder_name != codec {
                st.decoder_name = codec.to_string();
            }
            let badge = if st.playback.is_audition {
                format_codec_badge(
                    codec,
                    st.playback.sample_rate,
                    st.playback.bit_depth,
                    st.playback.channels,
                )
            } else if is_dsd_track {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| format_codec_badge(&t.format, t.sample_rate, t.bit_depth, t.channels))
                    .unwrap_or_else(|| codec.to_ascii_uppercase())
            } else {
                let src_codec = st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| t.format.as_str())
                    .filter(|f| !f.trim().is_empty() && !f.eq_ignore_ascii_case("AUDIO"))
                    .unwrap_or(codec);
                format_codec_badge(
                    src_codec,
                    st.playback.sample_rate,
                    st.playback.bit_depth,
                    st.playback.channels,
                )
            };
            if st.playback.codec_info != badge {
                st.playback.codec_info = badge;
                structural_changed = true;
            }
        }

        // Capture live hardware output telemetry separately from source specs.
        if let Some(osr) = out_sr_mpv.filter(|&r| r > 0) {
            st.out_sample_rate = osr;
        }
        if let Some(ofmt) = out_fmt_mpv.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            st.out_format_raw = ofmt.to_string();
        }
        if let Some(och) = out_ch_mpv.filter(|&c| c > 0) {
            st.out_channels = och;
        }

        // Live Redline #1 Honesty Audit: verify live WASAPI hardware channel count & sample rate
        // against source/DoP carrier specs, disclosing any fold-down or clock adaptation honestly.
        if st.file_loaded && st.effective_wasapi_exclusive {
            if !st.playback.dop_active
                && st.playback.channels > 2
                && st.out_channels > 0
                && st.out_channels < st.playback.channels
            {
                if !st.playback.channel_guard_active {
                    let fold_dec = channel_guard::evaluate_channel_guard(
                        true,
                        true,
                        st.playback.channels,
                        2,
                    );
                    st.playback.channel_guard_active = true;
                    st.playback.channel_guard_note = fold_dec.summary_note();
                    structural_changed = true;
                }
                if st.playback.bit_perfect_mode && st.playback.device_fallback_reason.is_none() {
                    st.playback.device_fallback_reason = build_fold_down_fallback_disclosure(
                        st.playback.channels,
                        st.out_channels,
                        &st.playback.active_device_name,
                    );
                    structural_changed = true;
                }
            }

            if st.playback.bit_perfect_mode
                && st.out_sample_rate > 0
                && st.playback.sample_rate > 0
            {
                if !is_dsd_track && !st.playback.dop_active {
                    if st.out_sample_rate != st.playback.sample_rate {
                        let adapted_label = format!(
                            "硬件时钟适配 ({} -> {})",
                            format_sample_rate_khz(st.playback.sample_rate),
                            format_sample_rate_khz(st.out_sample_rate)
                        );
                        if st.dsp_state != adapted_label {
                            st.dsp_state = adapted_label;
                            structural_changed = true;
                        }
                        if st.playback.device_fallback_reason.is_none() {
                            st.playback.device_fallback_reason = Some(format!(
                                "设备采样率运行于 {}（音源 {}），已启用采样率适配",
                                format_sample_rate_khz(st.out_sample_rate),
                                format_sample_rate_khz(st.playback.sample_rate)
                            ));
                            structural_changed = true;
                        }
                    }
                } else if is_dsd_track
                    && st.playback.dop_active
                    && dop_stream::dop_pcm_sample_rate(st.playback.sample_rate)
                        .is_ok_and(|expected_dop_sr| st.out_sample_rate != expected_dop_sr)
                    && st.playback.device_fallback_reason.is_none()
                {
                    st.playback.device_fallback_reason = Some(format!(
                        "DoP 输出采样率 ({}) 与音源载波规格不匹配",
                        format_sample_rate_khz(st.out_sample_rate)
                    ));
                    structural_changed = true;
                }
            }
        }

        // Live bitrate (`audio-bitrate` is in bits/sec -> kbps, fallback to probed track bitrate).
        let live_bitrate_kbps = audio_bitrate_bps
            .filter(|&bps| bps.is_finite() && bps >= 1000.0)
            .map(|bps| (bps / 1000.0).round() as u32)
            .unwrap_or_else(|| {
                st.playback
                    .current_track
                    .as_ref()
                    .map(|t| t.bitrate_kbps)
                    .unwrap_or(0)
            });
        if live_bitrate_kbps > 0 && st.playback.bitrate_kbps != live_bitrate_kbps {
            st.playback.bitrate_kbps = live_bitrate_kbps;
            progress_changed = true;
        }

        // Always update duration immediately once available (especially on FileLoaded for network streams,
        // even before `time-pos` ticks for the first time).
        if let Some(dur) = mpv_duration.filter(|&d| d > 0.0) {
            if st.playback.is_audition {
                if (st.playback.duration_secs - dur).abs() >= 0.1 || file_just_loaded {
                    st.playback.duration_secs = dur;
                    structural_changed = true;
                    progress_changed = true;
                }
            } else {
                let is_cue_virtual = st
                    .playback
                    .current_track
                    .as_ref()
                    .map(is_real_cue_track)
                    .unwrap_or(false);
                if !is_cue_virtual && st.playback.duration_secs <= 0.0 {
                    st.playback.duration_secs = dur;
                    structural_changed = true;
                    progress_changed = true;
                }
            }
        }

        if let Some(pos) = time_pos.filter(|p| p.is_finite()) {
            let awaiting_initial_seek = (!st.file_loaded && st.pending_seek_on_load_secs.is_some())
                || verify_loaded_seek
                    .filter(|s| s.is_finite() && *s > 0.000_5)
                    .is_some_and(|exp| (pos - exp).abs() > 0.35);

            if st.file_loaded && st.playback.is_playing && !awaiting_initial_seek {
                if pos > 0.5 && st.retry_stage > 0 {
                    st.retry_stage = 0;
                }
                if st.lan_stream_retry_count > 0
                    && pos >= st.lan_stream_resume_anchor_secs + 1.5
                {
                    st.lan_stream_retry_count = 0;
                    st.last_lan_retry_track_id = None;
                    st.lan_stream_resume_anchor_secs = 0.0;
                }
                if st.playback.is_audition {
                    let clamped = if st.playback.duration_secs > 0.0 {
                        pos.max(0.0).min(st.playback.duration_secs)
                    } else {
                        pos.max(0.0)
                    };
                    if (st.playback.position_secs - clamped).abs() >= 0.10 {
                        st.playback.position_secs = clamped;
                        progress_changed = true;
                    }
                } else if let Some(track) = st.playback.current_track.clone() {
                    let is_cue_virtual = is_real_cue_track(&track);
                    let start = if is_cue_virtual {
                        track.start_secs.max(0.0)
                    } else {
                        0.0
                    };

                    let rel_pos = (pos - start).max(0.0);
                    let clamped = if st.playback.duration_secs > 0.0 {
                        rel_pos.min(st.playback.duration_secs)
                    } else {
                        rel_pos
                    };
                    if (st.playback.position_secs - clamped).abs() >= 0.10 {
                        st.playback.position_secs = clamped;
                        progress_changed = true;
                    }

                    if is_cue_virtual
                        && matches!(
                            action,
                            PostPollAction::None | PostPollAction::VerifyLoadedSeek { .. }
                        )
                    {
                        if let Some(end_secs) = track.end_secs.filter(|&e| e > start + 0.1) {
                            let cooldown_ok = st
                                .last_boundary_advance_at
                                .map(|t| t.elapsed() >= Duration::from_millis(750))
                                .unwrap_or(true);
                            if cooldown_ok && pos >= end_secs - 0.05 {
                                st.last_boundary_advance_at = Some(Instant::now());
                                let queue_len = st.playback.queue.len();
                                let queue_index = st.playback.queue_index;
                                let shuffle_next =
                                    if st.playback.loop_mode == "shuffle" && queue_len > 1 {
                                        Some(pick_shuffle_index(
                                            &mut st.rng_state,
                                            queue_len,
                                            queue_index,
                                        ))
                                    } else {
                                        None
                                    };
                                let decision = gapless_cue::plan_cue_transition(
                                    &st.playback.queue,
                                    st.playback.queue_index,
                                    &track,
                                    pos,
                                    end_secs,
                                    &st.playback.loop_mode,
                                    shuffle_next,
                                    &st.graceful_stop,
                                    Utc::now().timestamp(),
                                );
                                action = match decision {
                                    CueBoundaryDecision::None => action,
                                    CueBoundaryDecision::StopGracefully => {
                                        PostPollAction::StopGracefully
                                    }
                                    CueBoundaryDecision::RepeatCurrentSeek(target) => {
                                        st.playback.position_secs = 0.0;
                                        PostPollAction::SeekTo(target)
                                    }
                                    CueBoundaryDecision::SeamlessContinueNoSeek { next_index } => {
                                        PostPollAction::SeamlessCueAdvance {
                                            next_index,
                                            seek_to: None,
                                        }
                                    }
                                    CueBoundaryDecision::SameFileSeek {
                                        next_index,
                                        seek_secs,
                                    } => PostPollAction::SeamlessCueAdvance {
                                        next_index,
                                        seek_to: Some(seek_secs),
                                    },
                                    CueBoundaryDecision::LoadDifferentIndex { next_index } => {
                                        PostPollAction::LoadIndex(next_index)
                                    }
                                };
                            }
                        }
                    }
                }
            }
        }

        // Pause-idle WASAPI Exclusive lock release (>= 3s paused): release endpoint handle while
        // keeping `current_track`, `position_secs`, and `duration_secs` intact and guarding EOF.
        if st.playback.idle_exclusive_released || shared.idle_release.is_released() {
            eof_hit = false;
        } else if !st.playback.is_playing
            && st.loaded_source.is_some()
            && matches!(
                action,
                PostPollAction::None | PostPollAction::VerifyLoadedSeek { .. }
            )
            && !eof_hit
        {
            if notify_and_poll_idle_exclusive_release(shared, &mut st) {
                structural_changed = true;
                action = PostPollAction::ReleaseIdleExclusive;
            }
        }

        let now_unix_tick = Utc::now().timestamp();

        // Immediate sleep-timer stop when `wait_for_track_end == false` and deadline elapsed.
        if matches!(
            action,
            PostPollAction::None | PostPollAction::VerifyLoadedSeek { .. }
        ) && st.playback.is_playing
            && st.graceful_stop.should_stop_immediately(now_unix_tick)
        {
            st.gapless_appended_index = None;
            st.gapless_target_playlist_pos = None;
            eof_hit = false;
            action = PostPollAction::StopGracefully;
        }

        // If a timer graceful stop expires mid-track while a gapless next track was already staged,
        // cancel the staged playlist append immediately so playback stops cleanly at track end.
        if matches!(action, PostPollAction::None)
            && !eof_hit
            && st.gapless_appended_index.is_some()
            && st.graceful_stop.is_active()
        {
            let remaining_secs = (st.playback.duration_secs - st.playback.position_secs).max(0.0);
            let should_cancel_append = st.graceful_stop
                .will_expire_before_track_end(remaining_secs, now_unix_tick)
                || st.playback.current_track.as_ref().is_some_and(|cur| {
                    let next_tr = st
                        .gapless_appended_index
                        .and_then(|i| st.playback.queue.get(i));
                    st.graceful_stop
                        .should_stop_at_track_end(cur, next_tr, false, now_unix_tick)
                });
            if should_cancel_append {
                st.gapless_appended_index = None;
                st.gapless_target_playlist_pos = None;
                action = PostPollAction::ClearAppendedPlaylist;
            }
        }

        if eof_hit
            && matches!(
                action,
                PostPollAction::None | PostPollAction::VerifyLoadedSeek { .. }
            )
        {
            st.gapless_appended_index = None;
            st.gapless_target_playlist_pos = None;
            if st.playback.is_audition {
                let now_unix = Utc::now().timestamp();
                let stop_audition_gracefully = st.graceful_stop.mode()
                    == gapless_cue::GRACEFUL_STOP_AFTER_TRACK
                    || st
                        .graceful_stop
                        .target_at()
                        .is_some_and(|deadline| now_unix >= deadline);
                if stop_audition_gracefully {
                    action = PostPollAction::StopGracefully;
                } else if st.playback.loop_mode == "one" && !st.online_queue.is_empty() {
                    let cur = st.online_queue_index.min(st.online_queue.len() - 1);
                    action = PostPollAction::LoadOnlineIndex(cur);
                } else if st.online_queue.len() > 1 {
                    let len = st.online_queue.len();
                    let cur = st.online_queue_index.min(len - 1);
                    let next = if st.playback.loop_mode == "shuffle" {
                        pick_shuffle_index(&mut st.rng_state, len, cur)
                    } else {
                        (cur + 1) % len
                    };
                    action = PostPollAction::LoadOnlineIndex(next);
                } else {
                    shared.idle_release.notify_stopped_or_track_changed();
                    st.playback.is_playing = false;
                    st.playback.position_secs = 0.0;
                    st.file_loaded = false;
                    st.loaded_source = None;
                    st.loaded_disk_source = None;
                    st.pending_seek_on_load_secs = None;
                    st.prev_loaded_dop_active = false;
                    st.playback.ram_preload_active = false;
                    st.playback.ram_preload_bytes = 0;
                    st.playback.dop_active = false;
                    st.playback.channel_guard_active = false;
                    st.playback.channel_guard_note = None;
                    st.playback.signal_path = AudioSignalPath::default();
                    structural_changed = true;
                    progress_changed = true;
                    action = PostPollAction::None;
                }
            } else if !st.playback.queue.is_empty() {
                let len = st.playback.queue.len();
                let cur_idx = st.playback.queue_index;
                let (next_idx, wrapped) = match st.playback.loop_mode.as_str() {
                    "one" => (cur_idx, false),
                    "shuffle" if len > 1 => {
                        (pick_shuffle_index(&mut st.rng_state, len, cur_idx), false)
                    }
                    _ => {
                        let raw = cur_idx.saturating_add(1);
                        if raw >= len {
                            (0, true)
                        } else {
                            (raw, false)
                        }
                    }
                };
                let should_stop = st.playback.current_track.as_ref().is_some_and(|cur| {
                    let next_tr = st.playback.queue.get(next_idx);
                    st.graceful_stop.should_stop_at_track_end(
                        cur,
                        next_tr,
                        wrapped,
                        Utc::now().timestamp(),
                    )
                });
                if should_stop {
                    action = PostPollAction::StopGracefully;
                } else {
                    action = PostPollAction::LoadIndex(next_idx);
                }
            } else {
                shared.idle_release.notify_stopped_or_track_changed();
                st.playback.is_playing = false;
                st.file_loaded = false;
                st.loaded_source = None;
                st.loaded_disk_source = None;
                st.pending_seek_on_load_secs = None;
                st.prev_loaded_dop_active = false;
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
                st.playback.dop_active = false;
                st.playback.channel_guard_active = false;
                st.playback.channel_guard_note = None;
                st.playback.signal_path = AudioSignalPath::default();
                structural_changed = true;
                progress_changed = true;
                action = PostPollAction::None;
            }
        }

        if refresh_signal_path(&mut st) {
            structural_changed = true;
        }

        let periodic_session = if st.playback.is_playing
            && !st.playback.is_audition
            && !st.playback.queue.is_empty()
            && st.last_session_saved_at.elapsed() >= Duration::from_secs(10)
        {
            st.last_session_saved_at = Instant::now();
            build_saved_session_snapshot(&st)
        } else {
            None
        };

        let deferred_prefetch = if !st.playback.is_audition
            && st.playback.is_playing
            && st.playback.duration_secs > 0.0
            && (st.playback.position_secs / st.playback.duration_secs) >= 0.55
            && st
                .last_deferred_prefetch_check
                .map(|t| t.elapsed() >= Duration::from_secs(5))
                .unwrap_or(true)
            && st
                .playback
                .queue
                .get(st.playback.queue_index + 1)
                .is_some_and(track_needs_materialization)
        {
            st.last_deferred_prefetch_check = Some(Instant::now());
            Some((
                st.playback.queue_index,
                st.playback.position_secs,
                st.playback.duration_secs,
            ))
        } else {
            None
        };

        let wireless_lookahead_target = if !st.playback.is_audition
            && st.playback.is_playing
            && st.file_loaded
            && st
                .playback
                .current_track
                .as_ref()
                .is_some_and(|cur| is_wireless_remote_http_url(&cur.file_path))
            && WirelessLookaheadCache::should_trigger_lookahead(
                st.playback.position_secs,
                st.playback.duration_secs,
            )
        {
            let len = st.playback.queue.len();
            let cur_idx = st.playback.queue_index;
            let next_idx = match st.playback.loop_mode.as_str() {
                "one" if len > 0 => Some(cur_idx.min(len - 1)),
                "shuffle" => None,
                "list" if len > 0 => Some((cur_idx + 1) % len),
                _ => (cur_idx + 1 < len).then_some(cur_idx + 1),
            };
            next_idx
                .and_then(|idx| st.playback.queue.get(idx))
                .filter(|next| is_wireless_remote_http_url(&next.file_path))
                .map(|next| (next.id.clone(), next.file_path.clone()))
        } else {
            None
        };

        let adaptive_sleep = gapless_cue::compute_adaptive_poll_sleep(
            st.playback.is_playing && st.file_loaded && !st.playback.is_audition,
            st.playback
                .current_track
                .as_ref()
                .filter(|t| is_real_cue_track(t)),
            time_pos,
        );

        let progress_ev = make_progress_event(&st.playback);
        // Use slim-IPC snapshot on structural updates so unchanged queues are never cloned!
        let snapshot_opt = if structural_changed
            || matches!(
                action,
                PostPollAction::PauseOnDeviceDisconnect { .. }
                    | PostPollAction::ReleaseIdleExclusive
                    | PostPollAction::SeekTo(_)
                    | PostPollAction::RetryLanStream { .. }
                    | PostPollAction::EmitError(_)
                    | PostPollAction::GaplessAdvanced { .. }
            ) {
            Some(snapshot_playback_for_update(shared, &st.playback))
        } else {
            None
        };
        let has_loaded_now = st.loaded_source.is_some();
        let watch_now = has_pending_hotplug_watch(&st);
        (
            snapshot_opt,
            progress_ev,
            periodic_session,
            deferred_prefetch,
            wireless_lookahead_target,
            adaptive_sleep,
            has_loaded_now,
            watch_now,
        )
    };

    if shared.state_gen.load(Ordering::SeqCst) != gen_before {
        return PollTickOutcome {
            next_sleep: default_sleep,
            should_check_hotplug: true,
        };
    }

    if let Some(session) = periodic_session {
        if let Err(err) = session_store::save_playback_session(&session) {
            debug!("Periodic playback session save skipped: {err}");
        }
    }

    if let Some((q_idx, pos, dur)) = deferred_prefetch {
        maybe_spawn_next_track_prefetch(shared, q_idx, pos, dur);
    }

    if let Some((next_id, next_url)) = wireless_lookahead_target {
        shared
            .wireless_lookahead
            .maybe_warm_next(&next_id, &next_url);
    }

    match action {
        PostPollAction::None => {
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
                emit_progress(shared, &progress_event);
                *last_progress_emit = Instant::now();
            } else if progress_changed
                && last_progress_emit.elapsed() >= Duration::from_millis(220)
            {
                emit_progress(shared, &progress_event);
                *last_progress_emit = Instant::now();
            }
        }
        PostPollAction::ClearAppendedPlaylist => {
            let _ = with_engine(shared, |eng| eng.clear_appended_playlist());
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
                emit_progress(shared, &progress_event);
                *last_progress_emit = Instant::now();
            } else if progress_changed
                && last_progress_emit.elapsed() >= Duration::from_millis(220)
            {
                emit_progress(shared, &progress_event);
                *last_progress_emit = Instant::now();
            }
        }
        PostPollAction::VerifyLoadedSeek { expected_abs_secs } => {
            let _ = with_engine(shared, |eng| {
                // Reset `start` back to `none` immediately after load so subsequent gapless
                // `append` entries or loop-one restarts never inherit a non-zero start offset.
                let _ = eng.set_property_string("start", "none");
                if let Some(exp) = expected_abs_secs.filter(|s| s.is_finite() && *s > 0.000_5) {
                    let cur = eng.get_property_f64("time-pos").unwrap_or(0.0);
                    if !cur.is_finite() || (cur - exp).abs() > 0.35 {
                        let _ = eng.seek_absolute(exp);
                    }
                }
                Ok(())
            });
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
                emit_progress(shared, &progress_event);
                *last_progress_emit = Instant::now();
            } else if progress_changed
                && last_progress_emit.elapsed() >= Duration::from_millis(220)
            {
                emit_progress(shared, &progress_event);
                *last_progress_emit = Instant::now();
            }
        }
        PostPollAction::PauseOnDeviceDisconnect {
            safe_volume,
            wasapi_exclusive,
            bit_perfect_mode,
        } => {
            dac_caps::clear_dac_caps_cache();
            shared.load_seq.fetch_add(1, Ordering::SeqCst);
            shared.state_gen.fetch_add(1, Ordering::SeqCst);
            let _ = with_engine(shared, |eng| {
                let _ = eng.clear_appended_playlist();
                let _ = eng.set_paused(true);
                let _ = eng.stop();
                let _ = eng.set_property_string("audio-device", "auto");
                let _ = eng.set_gapless_mode(wasapi_exclusive || bit_perfect_mode);
                let _ = eng.set_volume(safe_volume);
                let _ = eng.command(&["ao-reload"]);
                let _ = eng.drain_events();
                Ok(())
            });
            shared.needs_post_stop_drain.store(true, Ordering::Release);
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
            }
            emit_progress(shared, &progress_event);
            *last_progress_emit = Instant::now();
            save_session_from_shared(shared);
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }
        PostPollAction::ReleaseIdleExclusive => {
            suspend_exclusive_device_on_idle(shared, gen_before, full_snapshot.as_ref());
            *last_progress_emit = Instant::now();
            let idle_sleep =
                compute_idle_or_paused_sleep(PollerMode::Idle, watch_after, false, None)
                    .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS));
            return PollTickOutcome {
                next_sleep: idle_sleep,
                should_check_hotplug: watch_after,
            };
        }
        PostPollAction::StopGracefully => {
            shared.load_seq.fetch_add(1, Ordering::SeqCst);
            shared.idle_release.notify_stopped_or_track_changed();
            debug!("Graceful stop triggered; executing 25ms anti-pop drain and clean stop");
            let should_drain = shared
                .state
                .lock()
                .map(|st| {
                    st.playback.is_playing
                        || (st.anti_pop_drain_enabled
                            && (st.prev_loaded_is_dsd
                                || st.prev_loaded_dop_active
                                || st.effective_wasapi_exclusive))
                })
                .unwrap_or(true);
            shared.state_gen.fetch_add(1, Ordering::SeqCst);
            let _ = stop_and_drain_engine_with_anti_pop(shared, should_drain);
            let stopped_snapshot = {
                let mut st = match shared.state.lock() {
                    Ok(g) => g,
                    Err(_) => {
                        return PollTickOutcome {
                            next_sleep: default_sleep,
                            should_check_hotplug: watch_after,
                        };
                    }
                };
                st.loaded_source = None;
                st.loaded_disk_source = None;
                st.file_loaded = false;
                st.pending_restore_position_secs = None;
                st.pending_seek_on_load_secs = None;
                st.gapless_appended_index = None;
                st.gapless_target_playlist_pos = None;
                st.prev_loaded_sample_rate = 0;
                st.prev_loaded_channels = 0;
                st.prev_loaded_is_dsd = false;
                st.prev_loaded_dop_active = false;
                st.dsp_state.clear();
                st.decoder_name.clear();
                st.out_sample_rate = 0;
                st.out_format_raw.clear();
                st.out_channels = 0;
                st.graceful_stop.clear();
                st.playback.graceful_stop_mode = st.graceful_stop.mode().to_string();
                st.playback.graceful_stop_target_at = st.graceful_stop.target_at();
                st.playback.graceful_stop_wait_track_end = st.graceful_stop.wait_for_track_end();
                st.playback.is_playing = false;
                st.playback.idle_exclusive_released = false;
                st.playback.position_secs = 0.0;
                st.playback.bitrate_kbps = 0;
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
                st.playback.dop_active = false;
                st.playback.channel_guard_active = false;
                st.playback.channel_guard_note = None;
                st.playback.signal_path = AudioSignalPath::default();
                refresh_signal_path(&mut st);
                shared.state_gen.fetch_add(1, Ordering::SeqCst);
                snapshot_playback_for_update(shared, &st.playback)
            };
            emit_state(shared, &stopped_snapshot);
            emit_progress(shared, &make_progress_event(&stopped_snapshot));
            *last_progress_emit = Instant::now();
            save_session_from_shared(shared);
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: watch_after,
            };
        }
        PostPollAction::SeekTo(target_secs) => {
            debug!("Single-track loop seeking back to {:.3}s", target_secs);
            let _ = with_engine(shared, |eng| eng.seek_absolute(target_secs));
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
            }
            emit_progress(shared, &progress_event);
            *last_progress_emit = Instant::now();
        }
        PostPollAction::LoadIndex(next_idx) => {
            debug!("Auto-advancing queue to index {}", next_idx);
            if let Err(err) = load_queue_index(shared, next_idx, true) {
                warn!("Auto-advance to index {} failed: {}", next_idx, err);
            }
            *last_progress_emit = Instant::now();
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }
        PostPollAction::LoadOnlineIndex(next_idx) => {
            debug!("Auto-advancing online queue to index {}", next_idx);
            if let Err(err) = load_online_queue_index(shared, next_idx, true) {
                warn!("Auto-advance online queue to index {} failed: {}", next_idx, err);
            }
            *last_progress_emit = Instant::now();
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }
        PostPollAction::RetryLoad {
            target_device,
            target_exclusive,
        } => {
            debug!(
                "Retrying playback with device='{}', exclusive={}",
                target_device, target_exclusive
            );
            retry_current_load_after_error(shared, &target_device, target_exclusive);
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }
        PostPollAction::RetryLanStream {
            target_device,
            target_exclusive,
            backoff_ms,
            resume_secs,
        } => {
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
            }
            debug!(
                "Wireless LAN transient disconnect reconnect: device='{}', exclusive={}, backoff={}ms, resume={:.3}s",
                target_device, target_exclusive, backoff_ms, resume_secs
            );
            retry_lan_stream_after_disconnect(
                shared,
                gen_before,
                &target_device,
                target_exclusive,
                backoff_ms,
                resume_secs,
            );
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: true,
            };
        }
        PostPollAction::EmitError(msg) => {
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
            }
            emit_progress(shared, &progress_event);
            *last_progress_emit = Instant::now();
            emit_error(shared, &msg);
            return PollTickOutcome {
                next_sleep: default_sleep,
                should_check_hotplug: watch_after,
            };
        }
        PostPollAction::SeamlessCueAdvance {
            next_index,
            seek_to,
        } => {
            debug!(
                "Seamless CUE advance to queue index {} (seek_to={:?})",
                next_index, seek_to
            );
            if let Some(target) = seek_to {
                let _ = with_engine(shared, |eng| eng.seek_absolute(target));
            }
            let (updated, ids_opt) = {
                let mut st = match shared.state.lock() {
                    Ok(g) => g,
                    Err(_) => {
                        return PollTickOutcome {
                            next_sleep: default_sleep,
                            should_check_hotplug: true,
                        };
                    }
                };
                if shared.state_gen.load(Ordering::SeqCst) != gen_before
                    || st.loaded_source.is_none()
                {
                    return PollTickOutcome {
                        next_sleep: default_sleep,
                        should_check_hotplug: true,
                    };
                }
                let mut ids = None;
                if let Some(next_track) = st.playback.queue.get(next_index).cloned() {
                    ids = Some((next_track.id.clone(), next_track.album_id.clone()));
                    st.playback.queue_index = next_index;
                    st.playback.position_secs = 0.0;
                    st.playback.duration_secs = next_track.duration_secs;
                    st.playback.sample_rate = next_track.sample_rate;
                    st.playback.bit_depth = next_track.bit_depth;
                    st.playback.channels = next_track.channels;
                    st.playback.bitrate_kbps = next_track.bitrate_kbps;
                    st.playback.codec_info = format_codec_badge(
                        &next_track.format,
                        next_track.sample_rate,
                        next_track.bit_depth,
                        next_track.channels,
                    );
                    st.playback.current_track = Some(next_track);
                    st.playback.signal_path = AudioSignalPath::default();
                    refresh_signal_path(&mut st);
                }
                (snapshot_playback_for_update(shared, &st.playback), ids)
            };
            if let Some((tid, aid)) = ids_opt {
                if !is_in_memory_queue_track_id(&aid) && !aid.starts_with("ext::") {
                    let _ = shared.db.record_album_play(&aid);
                }
                if !is_in_memory_queue_track_id(&tid)
                    && !is_in_memory_queue_track_id(&aid)
                    && !tid.starts_with("ext::")
                    && !aid.starts_with("ext::")
                {
                    let _ = shared.db.record_track_play(&tid, &aid);
                }
            }
            emit_state(shared, &updated);
            emit_progress(shared, &make_progress_event(&updated));
            *last_progress_emit = Instant::now();
            save_session_from_shared(shared);
        }
        PostPollAction::GaplessAdvanced {
            track_id,
            album_id,
            next_index,
            cleanup_prev_playlist_entry,
        } => {
            debug!("Seamless libmpv gapless advance to queue index {}", next_index);
            if cleanup_prev_playlist_entry {
                let _ = with_engine(shared, |eng| {
                    if eng.get_property_u32("playlist-pos").unwrap_or(0) > 0 {
                        let _ = eng.command(&["playlist-remove", "0"]);
                    }
                    Ok(())
                });
            }
            if !is_in_memory_queue_track_id(&album_id) && !album_id.starts_with("ext::") {
                let _ = shared.db.record_album_play(&album_id);
            }
            if !is_in_memory_queue_track_id(&track_id)
                && !is_in_memory_queue_track_id(&album_id)
                && !track_id.starts_with("ext::")
                && !album_id.starts_with("ext::")
            {
                let _ = shared.db.record_track_play(&track_id, &album_id);
            }
            if let Some(ref snapshot) = full_snapshot {
                emit_state(shared, snapshot);
            }
            emit_progress(shared, &progress_event);
            *last_progress_emit = Instant::now();
            save_session_from_shared(shared);
            warm_ram_lookahead_for_next(shared, next_index);
            stage_gapless_next_if_eligible(shared, gen_before);
        }
    }

    if !has_loaded_after {
        let idle_sleep =
            compute_idle_or_paused_sleep(PollerMode::Idle, watch_after, false, None)
                .unwrap_or_else(|| Duration::from_millis(IDLE_POLL_INTERVAL_MS));
        PollTickOutcome {
            next_sleep: idle_sleep,
            should_check_hotplug: watch_after,
        }
    } else {
        PollTickOutcome {
            next_sleep: adaptive_sleep,
            should_check_hotplug: true,
        }
    }
}

fn pick_shuffle_index(rng_state: &mut u64, len: usize, current: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut x = *rng_state;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *rng_state = x;

    let mut candidate = (x as usize) % len;
    if candidate == current {
        candidate = (candidate + 1) % len;
    }
    candidate
}

pub fn bit_depth_from_mpv_format(fmt: &str) -> Option<u16> {
    let lower = fmt.trim().to_ascii_lowercase();
    if lower.starts_with("u8") {
        Some(8)
    } else if lower.starts_with("s16") {
        Some(16)
    } else if lower.starts_with("s24") {
        Some(24)
    } else if lower.starts_with("s32") || lower.starts_with("float") {
        Some(32)
    } else if lower.starts_with("double") {
        Some(64)
    } else {
        None
    }
}

pub fn format_codec_badge(codec: &str, sample_rate: u32, bit_depth: u16, channels: u16) -> String {
    let upper = codec.trim().to_ascii_uppercase();
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" || upper.starts_with("SACD") {
        let dsd_tier = if upper.starts_with("SACD") {
            upper.as_str()
        } else {
            dsd_tier_label(sample_rate)
        };
        let mhz = if sample_rate > 0 {
            format!("{:.1}MHz", sample_rate as f64 / 1_000_000.0)
        } else {
            String::new()
        };
        return if mhz.is_empty() {
            dsd_tier.to_string()
        } else {
            format!("{} · 1bit/{}", dsd_tier, mhz)
        };
    }

    let codec_label = if upper.is_empty() { "AUDIO" } else { &upper };
    let mut specs = Vec::new();
    if bit_depth > 0 {
        specs.push(format!("{}bit", bit_depth));
    }
    if sample_rate > 0 {
        if sample_rate % 1000 == 0 {
            specs.push(format!("{}kHz", sample_rate / 1000));
        } else {
            specs.push(format!("{:.1}kHz", sample_rate as f64 / 1000.0));
        }
    }
    if channels > 2 {
        specs.push(format!("{}ch", channels));
    }

    if specs.is_empty() {
        codec_label.to_string()
    } else {
        format!("{} · {}", codec_label, specs.join("/"))
    }
}

pub fn dsd_tier_label(sample_rate: u32) -> &'static str {
    match sample_rate {
        r if r >= 20_000_000 => "DSD512",
        r if r >= 10_000_000 => "DSD256",
        r if r >= 5_000_000 => "DSD128",
        _ => "DSD64",
    }
}

#[cfg(test)]
mod mpv_stream_tests {
    use super::*;

    #[test]
    fn test_format_mpv_http_header_fields_simple_and_comma_escaped() {
        let simple = vec![
            ("Referer".to_string(), "https://hr.cnhifi.net/".to_string()),
            ("Cookie".to_string(), "PHPSESSID=abc123; uid=7".to_string()),
        ];
        assert_eq!(
            format_mpv_http_header_fields(&simple),
            "Referer: https://hr.cnhifi.net/,Cookie: PHPSESSID=abc123; uid=7"
        );

        let with_comma = vec![
            ("Referer".to_string(), "https://hr.cnhifi.net/".to_string()),
            ("Accept-Language".to_string(), "zh-CN,zh;q=0.9".to_string()),
        ];
        let encoded = format_mpv_http_header_fields(&with_comma);
        assert!(encoded.starts_with("%31%Referer: https://hr.cnhifi.net/,"));
        assert!(encoded.contains("Accept-Language: zh-CN,zh;q=0.9"));
    }

    #[test]
    fn test_ffi_sanitize_cstring_strips_interior_nuls_without_panic() {
        assert_eq!(sanitize_cstring("").to_bytes(), b"");
        assert_eq!(
            sanitize_cstring("audio-exclusive").to_bytes(),
            b"audio-exclusive"
        );
        assert_eq!(
            sanitize_cstring("E:\\Music\\01\0Track\0\0HiRes.flac").to_bytes(),
            b"E:\\Music\\01TrackHiRes.flac"
        );
        assert_eq!(sanitize_cstring("\0\0\0").to_bytes(), b"");
        assert_eq!(
            sanitize_cstring("DSD64\0母带\0直通").to_str().ok(),
            Some("DSD64母带直通")
        );

        let headers_with_nul = vec![(
            "User-\0Agent".to_string(),
            "HiResDesk/7.0\0\r\nInjected: bad".to_string(),
        )];
        let cleaned_headers = format_mpv_http_header_fields(&headers_with_nul);
        assert!(!cleaned_headers.contains('\0'));
        assert!(!cleaned_headers.contains('\r'));
        assert!(!cleaned_headers.contains('\n'));
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn test_mpv_c_abi_struct_layout_64bit_alignment() {
        assert_eq!(std::mem::size_of::<MpvEvent>(), 24);
        assert_eq!(std::mem::align_of::<MpvEvent>(), 8);
        assert_eq!(std::mem::offset_of!(MpvEvent, event_id), 0);
        assert_eq!(std::mem::offset_of!(MpvEvent, error), 4);
        assert_eq!(std::mem::offset_of!(MpvEvent, reply_userdata), 8);
        assert_eq!(std::mem::offset_of!(MpvEvent, data), 16);

        assert_eq!(std::mem::size_of::<MpvEventEndFile>(), 32);
        assert_eq!(std::mem::align_of::<MpvEventEndFile>(), 8);
        assert_eq!(std::mem::offset_of!(MpvEventEndFile, reason), 0);
        assert_eq!(std::mem::offset_of!(MpvEventEndFile, error), 4);
        assert_eq!(std::mem::offset_of!(MpvEventEndFile, playlist_entry_id), 8);
        assert_eq!(std::mem::offset_of!(MpvEventEndFile, playlist_insert_id), 16);
        assert_eq!(
            std::mem::offset_of!(MpvEventEndFile, playlist_insert_num_entries),
            24
        );
    }

    #[test]
    fn test_redline_one_bit_perfect_honesty_rejects_downmix_resampling_mute_and_dop_mismatch() {
        // 1. Genuine 24-bit / 96 kHz stereo WASAPI Exclusive 0.0 dB bypass -> bitPerfect = true
        let genuine_pcm = build_audio_signal_path(&SignalPathInput {
            active: true,
            is_dsd: false,
            source_codec: "FLAC",
            source_sample_rate: 96_000,
            source_bit_depth: 24,
            source_channels: 2,
            source_bitrate_kbps: 3100,
            decoder_name: "flac",
            dsp_state: "0.0 dB 源码直通",
            bit_perfect_active: true,
            exclusive_active: true,
            output_device_id: "wasapi/{fiio-k9}",
            output_device_name: "FiiO K9 Pro ESS",
            output_sample_rate: 96_000,
            output_format_raw: "s32",
            output_channels: 2,
        });
        assert!(genuine_pcm.bit_perfect_active);
        assert_eq!(genuine_pcm.quality, "bitPerfect");

        // 2. 5.1 multichannel folded down to 2.0 on WASAPI Exclusive USB DAC -> bitPerfect MUST be false
        let fold_down_51 = build_audio_signal_path(&SignalPathInput {
            active: true,
            is_dsd: false,
            source_codec: "FLAC",
            source_sample_rate: 96_000,
            source_bit_depth: 24,
            source_channels: 6,
            source_bitrate_kbps: 8200,
            decoder_name: "flac",
            dsp_state: "5.1 -> 2.0 立体声折混 (ITU-R BS.775)",
            bit_perfect_active: true,
            exclusive_active: true,
            output_device_id: "wasapi/{fiio-k9}",
            output_device_name: "FiiO K9 Pro ESS",
            output_sample_rate: 96_000,
            output_format_raw: "s32",
            output_channels: 2,
        });
        assert!(!fold_down_51.bit_perfect_active);
        assert_eq!(fold_down_51.quality, "highQualityLossless");
        assert_eq!(fold_down_51.summary_label, "WASAPI 独占 · 多声道折算");

        // 3. Even if dsp_state looked like 0.0 dB passthrough, 7.1 (8ch) -> 2ch channel mismatch MUST reject bitPerfect
        let raw_ch_mismatch_71 = build_audio_signal_path(&SignalPathInput {
            active: true,
            is_dsd: false,
            source_codec: "WAV",
            source_sample_rate: 48_000,
            source_bit_depth: 24,
            source_channels: 8,
            source_bitrate_kbps: 9216,
            decoder_name: "pcm_s24le",
            dsp_state: "0.0 dB 源码直通",
            bit_perfect_active: true,
            exclusive_active: true,
            output_device_id: "wasapi/{topping-d90}",
            output_device_name: "Topping D90 III",
            output_sample_rate: 48_000,
            output_format_raw: "s32",
            output_channels: 2,
        });
        assert!(!raw_ch_mismatch_71.bit_perfect_active);
        assert_eq!(raw_ch_mismatch_71.summary_label, "WASAPI 独占 · 多声道折算");

        // 4. Genuine DSD64 DoP v1.1 at exact 176.4 kHz carrier rate -> bitPerfect = true
        let genuine_dop = build_audio_signal_path(&SignalPathInput {
            active: true,
            is_dsd: true,
            source_codec: "DSD64",
            source_sample_rate: 2_822_400,
            source_bit_depth: 1,
            source_channels: 2,
            source_bitrate_kbps: 5645,
            decoder_name: "pcm_s24le",
            dsp_state: "DoP v1.1 (176.4kHz)",
            bit_perfect_active: true,
            exclusive_active: true,
            output_device_id: "wasapi/{fiio-k9}",
            output_device_name: "FiiO K9 Pro ESS",
            output_sample_rate: 176_400,
            output_format_raw: "s32",
            output_channels: 2,
        });
        assert!(genuine_dop.bit_perfect_active);
        assert_eq!(genuine_dop.quality, "bitPerfect");

        // 5. DSD64 claiming DoP label but hardware output running at wrong rate (48 kHz) -> bitPerfect MUST be false
        let mismatched_dop = build_audio_signal_path(&SignalPathInput {
            active: true,
            is_dsd: true,
            source_codec: "DSD64",
            source_sample_rate: 2_822_400,
            source_bit_depth: 1,
            source_channels: 2,
            source_bitrate_kbps: 5645,
            decoder_name: "pcm_s24le",
            dsp_state: "DoP v1.1 (176.4kHz)",
            bit_perfect_active: true,
            exclusive_active: true,
            output_device_id: "wasapi/{fiio-k9}",
            output_device_name: "FiiO K9 Pro ESS",
            output_sample_rate: 48_000,
            output_format_raw: "s32",
            output_channels: 2,
        });
        assert!(!mismatched_dop.bit_perfect_active);
        assert_eq!(mismatched_dop.quality, "highQualityLossless");

        // 6. Digital mute -> bitPerfect MUST be false
        let muted_path = build_audio_signal_path(&SignalPathInput {
            active: true,
            is_dsd: false,
            source_codec: "FLAC",
            source_sample_rate: 96_000,
            source_bit_depth: 24,
            source_channels: 2,
            source_bitrate_kbps: 3100,
            decoder_name: "flac",
            dsp_state: "已静音",
            bit_perfect_active: false,
            exclusive_active: true,
            output_device_id: "wasapi/{fiio-k9}",
            output_device_name: "FiiO K9 Pro ESS",
            output_sample_rate: 96_000,
            output_format_raw: "s32",
            output_channels: 2,
        });
        assert!(!muted_path.bit_perfect_active);
    }

    #[test]
    fn test_audio_service_idle_release_seek_resume_retains_exact_timestamp_and_os_guard_symmetry() {
        let db = Database::new_in_memory().expect("in-memory db");
        let svc = AudioService::new(db);
        thread::sleep(Duration::from_millis(30));

        // 1. At idle startup, neither Windows sleep block nor MMCSS Pro Audio is held.
        assert!(!svc.shared.sleep_guard.is_active());
        assert!(!svc.shared.pro_audio_elevated.load(Ordering::Acquire));
        assert!(!svc.get_state().pro_audio_active);

        // 2. Simulate an active queue track paused past the idle-release threshold (missing file
        // on disk so failed DAC/file re-acquisition on Resume proves exact timestamp retention!).
        let mock_track = LocalTrack {
            id: "idle-rel-track-1".to_string(),
            album_id: "idle-rel-album".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Symphony No. 9".to_string(),
            artist: "Reference Philharmonic".to_string(),
            file_path: r"E:\__nonexistent_idle_release_test__\01.flac".to_string(),
            cue_path: None,
            start_secs: 12.500_000,
            end_secs: Some(312.500_000),
            duration_secs: 300.0,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 5200,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.playback.queue = vec![mock_track.clone()];
            st.playback.queue_index = 0;
            st.playback.current_track = Some(mock_track.clone());
            st.playback.duration_secs = 300.0;
            st.playback.position_secs = 47.823_456;
            st.playback.idle_exclusive_released = true;
            st.loaded_source = None;
            st.file_loaded = false;
        }
        svc.idle_release.notify_paused(
            1_000,
            &mock_track.file_path,
            47.823_456,
            mock_track.start_secs,
            mock_track.end_secs,
        );
        let released = svc
            .idle_release
            .poll_should_release(5_000, true, false)
            .expect("should release after 3s pause");
        assert!((released.position_secs - 47.823_456).abs() < 1e-9);
        assert!(svc.idle_release.is_released());

        // 3. Seeking while WASAPI Exclusive handle is released updates both state and suspended bookmark.
        assert!(svc.seek(f64::NAN).is_err());
        let after_seek = svc.seek(128.375_625).expect("seek while suspended");
        assert!((after_seek.position_secs - 128.375_625).abs() < 1e-9);

        // 4. Attempting Resume when re-acquisition fails (file/DAC unavailable) MUST restore the
        // bookmark instead of resetting position back to 0.0s, and MUST keep OS sleep/MMCSS released.
        assert!(svc.resume().is_err());
        let after_failed_resume = svc.get_state();
        assert!(
            (after_failed_resume.position_secs - 128.375_625).abs() < 1e-9,
            "failed resume must never reset paused position to 0.0s"
        );
        assert!(svc.idle_release.is_released());
        thread::sleep(Duration::from_millis(30));
        assert!(!svc.shared.sleep_guard.is_active());
        assert!(!svc.shared.pro_audio_elevated.load(Ordering::Acquire));

        let shared_ref = Arc::clone(&svc.shared);
        drop(svc);
        assert!(!shared_ref.sleep_guard.is_active());
        assert!(!shared_ref.pro_audio_elevated.load(Ordering::Acquire));
    }

    #[test]
    fn test_wireless_dap_http_stream_skips_materialization_and_preserves_bit_perfect_signal_path() {
        let lan_track = LocalTrack {
            id: "dap::lan-fiio-m21::lan_track::42::Album/01.flac".to_string(),
            album_id: "dap::lan-fiio-m21::lan_album::7::Album".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Wireless Master".to_string(),
            artist: "Reference Trio".to_string(),
            file_path: "http://192.168.1.50:28920/api/stream?trackId=42&pin=1234".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 245.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3100,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        assert!(is_http_media_url(&lan_track.file_path));
        assert!(is_wireless_dap_stream_track(&lan_track));
        assert!(!track_needs_materialization(&lan_track));

        // MTP pending tracks still require materialization.
        let mut mtp_pending = lan_track.clone();
        mtp_pending.file_path = "dap-pending://obj-99".to_string();
        assert!(!is_wireless_dap_stream_track(&mtp_pending));
        assert!(track_needs_materialization(&mtp_pending));

        // SignalPath stays honest and bit-perfect for wireless LAN FLAC under WASAPI Exclusive.
        let mut inner = AudioStateInner {
            playback: PlaybackState {
                current_track: Some(lan_track.clone()),
                is_playing: true,
                is_audition: false,
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 3100,
                wasapi_exclusive: true,
                bit_perfect_mode: true,
                active_audio_device: "wasapi/{fiio-k9}".to_string(),
                active_device_name: "FiiO K9 Pro ESS".to_string(),
                ..PlaybackState::default()
            },
            online_queue: Vec::new(),
            online_queue_index: 0,
            loaded_source: Some(lan_track.file_path.clone()),
            loaded_disk_source: None,
            file_loaded: true,
            is_network_stream: true,
            stream_started_at: None,
            auto_switch_usb_dac: false,
            dac_lock_delay_ms: 150,
            dsd_target_sample_rate: 176_400,
            anti_pop_drain_enabled: true,
            effective_wasapi_exclusive: true,
            retry_stage: 0,
            dsd_filter_tier: 0,
            last_boundary_advance_at: None,
            pending_restore_position_secs: None,
            pending_seek_on_load_secs: None,
            last_session_saved_at: Instant::now(),
            last_deferred_prefetch_check: None,
            gapless_appended_index: None,
            gapless_target_playlist_pos: None,
            prev_loaded_sample_rate: 96_000,
            prev_loaded_channels: 2,
            prev_loaded_is_dsd: false,
            prev_loaded_dop_active: false,
            dop_fallback_forced_for_track: None,
            channel_guard_forced_for_track: None,
            lan_stream_retry_count: 0,
            last_lan_retry_track_id: None,
            lan_stream_resume_anchor_secs: 0.0,
            dsp_state: "0.0 dB 源码直通".to_string(),
            decoder_name: "flac".to_string(),
            out_sample_rate: 96_000,
            out_format_raw: "s32".to_string(),
            out_channels: 2,
            known_device_ids: HashSet::new(),
            cached_live_devices: Vec::new(),
            saved_device_name: Some("FiiO K9 Pro ESS".to_string()),
            graceful_stop: GracefulStopState::default(),
            rng_state: 0,
        };
        let sp = compute_signal_path(&inner);
        assert_eq!(sp.quality, "bitPerfect");
        assert!(sp.bit_perfect_active);
        assert!(sp.exclusive_active);
        assert_eq!(sp.source_codec, "FLAC");
        assert_eq!(sp.decoder_name, "无线直拉 · FLAC");
        assert_eq!(sp.output_sample_rate, 96_000);
        inner.playback.current_track = None;
    }

    #[test]
    fn test_wireless_lan_transient_disconnect_preserves_wasapi_exclusive_and_resume_pos_up_to_3_attempts()
    {
        let lan_url = "http://192.168.1.50:28920/api/stream?trackId=42&pin=1234";
        let dac_id = "wasapi/{fiio-k9-pro-ess}";

        // Attempts 1, 2, 3 preserve WASAPI Exclusive + USB DAC + exact resume_secs.
        let p1 = decide_lan_stream_reconnect(
            false,
            false,
            Some(lan_url),
            0,
            Some(83.425),
            80.0,
            dac_id,
            true,
        )
        .expect("attempt 1 should reconnect");
        assert_eq!(p1.next_retry_count, 1);
        assert_eq!(p1.target_device, dac_id);
        assert!(p1.target_exclusive);
        assert!((p1.resume_secs - 83.425).abs() < 1e-9);
        assert!(p1.backoff_ms > 0);

        let p2 = decide_lan_stream_reconnect(
            false,
            false,
            Some(lan_url),
            1,
            None, // Falls back to last known position_secs when live time-pos unavailable
            83.425,
            dac_id,
            true,
        )
        .expect("attempt 2 should reconnect");
        assert_eq!(p2.next_retry_count, 2);
        assert_eq!(p2.target_device, dac_id);
        assert!(p2.target_exclusive);
        assert!((p2.resume_secs - 83.425).abs() < 1e-9);
        assert!(p2.backoff_ms > p1.backoff_ms);

        let p3 = decide_lan_stream_reconnect(
            false,
            false,
            Some(lan_url),
            2,
            Some(83.5),
            83.425,
            dac_id,
            true,
        )
        .expect("attempt 3 should reconnect");
        assert_eq!(p3.next_retry_count, 3);
        assert_eq!(p3.target_device, dac_id);
        assert!(p3.target_exclusive);
        assert!((p3.resume_secs - 83.5).abs() < 1e-9);

        // Attempt 4 exceeds max 3 attempts -> returns None so normal error recovery takes over.
        assert!(decide_lan_stream_reconnect(
            false,
            false,
            Some(lan_url),
            3,
            Some(83.5),
            83.425,
            dac_id,
            true,
        )
        .is_none());

        // USB DAC physically unplugged MUST NOT reconnect LAN stream (must pause immediately!).
        assert!(decide_lan_stream_reconnect(
            true,
            false,
            Some(lan_url),
            0,
            Some(83.5),
            83.425,
            dac_id,
            true,
        )
        .is_none());

        // Local file, optical loopback, and lookahead loopback URLs MUST NOT trigger LAN reconnect.
        assert!(decide_lan_stream_reconnect(
            false,
            false,
            Some(r"E:\Music\01.flac"),
            0,
            Some(10.0),
            10.0,
            dac_id,
            true,
        )
        .is_none());
        assert!(decide_lan_stream_reconnect(
            false,
            false,
            Some("http://127.0.0.1:41234/optical/1"),
            0,
            Some(10.0),
            10.0,
            dac_id,
            true,
        )
        .is_none());
        assert!(decide_lan_stream_reconnect(
            false,
            false,
            Some("http://127.0.0.1:41234/lookahead/abc123"),
            0,
            Some(10.0),
            10.0,
            dac_id,
            true,
        )
        .is_none());
    }

    #[test]
    fn slim_playback_state_benchmark_2000_tracks_under_2kb() {
        let queue: Vec<LocalTrack> = (0..2000usize)
            .map(|idx| LocalTrack {
                id: format!("trk-{idx:05}"),
                album_id: format!("alb-{:04}", idx / 10),
                disc_no: 1,
                track_no: ((idx % 10) + 1) as u32,
                title: format!("Symphony No. 9 - Movement {:02}", idx + 1),
                artist: "Berlin Philharmonic".to_string(),
                file_path: format!(
                    r"E:\HiResMusic\Classical\Album_{:04}\{:02} - Master.flac",
                    idx / 10,
                    (idx % 10) + 1
                ),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 312.5,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 5480,
                is_favorite: idx % 7 == 0,
                cover_path: Some(format!(
                    r"E:\HiResMusic\Classical\Album_{:04}\folder.jpg",
                    idx / 10
                )),
                cover_thumb_path: Some(format!(
                    r"C:\AppData\HiResDesk\thumbs_320\{:032x}.jpg",
                    idx / 10
                )),
                composer: "Ludwig van Beethoven".to_string(),
            })
            .collect();

        let first_track = queue[0].clone();
        let mut full = PlaybackState {
            is_playing: true,
            current_track: Some(first_track),
            position_secs: 42.5,
            duration_secs: 312.5,
            volume: 85,
            loop_mode: "list".to_string(),
            codec_info: "FLAC · 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 5480,
            wasapi_exclusive: true,
            bit_perfect_mode: true,
            audio_device: "wasapi/{fiio-k9}".to_string(),
            configured_device_name: "FiiO K9 Pro ESS".to_string(),
            active_audio_device: "wasapi/{fiio-k9}".to_string(),
            active_device_name: "FiiO K9 Pro ESS".to_string(),
            pro_audio_active: true,
            signal_path: AudioSignalPath {
                quality: "bitPerfect".to_string(),
                summary_label: "源码直通 · Bit-Perfect".to_string(),
                source_codec: "FLAC".to_string(),
                source_sample_rate: 192_000,
                source_bit_depth: 24,
                source_channels: 2,
                source_bitrate_kbps: 5480,
                decoder_name: "FFmpeg / FLAC".to_string(),
                dsp_state: "0.0 dB 源码直通".to_string(),
                bit_perfect_active: true,
                exclusive_active: true,
                output_device_id: "wasapi/{fiio-k9}".to_string(),
                output_device_name: "FiiO K9 Pro ESS".to_string(),
                output_sample_rate: 192_000,
                output_format: "s32 (24-bit MSB Zero-Padded)".to_string(),
                output_channels: 2,
            },
            queue,
            queue_index: 0,
            queue_revision: 1,
            queue_total: 2000,
            queue_omitted: false,
            ..PlaybackState::default()
        };

        let t_full = Instant::now();
        let full_cloned = full.clone();
        let full_json = serde_json::to_vec(&full_cloned).expect("serialize full PlaybackState");
        let full_us = t_full.elapsed().as_micros();

        let t_slim = Instant::now();
        let slim = full.slim_without_queue();
        let slim_json = serde_json::to_vec(&slim).expect("serialize slim PlaybackState");
        let slim_us = t_slim.elapsed().as_micros();

        let full_bytes = full_json.len();
        let slim_bytes = slim_json.len();
        let reduction_pct = (1.0 - (slim_bytes as f64 / full_bytes as f64)) * 100.0;
        eprintln!(
            "[v15.0.0 Slim-IPC Benchmark 2000 tracks] full: {} bytes ({} us) -> slim: {} bytes ({} us) | reduction: {:.2}%",
            full_bytes, full_us, slim_bytes, slim_us, reduction_pct
        );

        assert!(
            full_bytes > 400_000,
            "expected full 2000-track JSON > 400,000 bytes, got {}",
            full_bytes
        );
        assert!(
            slim_bytes < 2_048,
            "expected slim JSON < 2,048 bytes, got {}",
            slim_bytes
        );
        assert!(slim.queue.is_empty());
        assert!(slim.queue_omitted);
        assert_eq!(slim.queue_total, 2000);
        assert_eq!(slim.queue_revision, full.queue_revision);

        // Verify emit_state dedup: rev 1 -> full, repeated rev 1 -> slim, rev 2 -> full.
        let db = Database::new_in_memory().expect("in-memory db");
        let svc = AudioService::new(db);
        let captured: Arc<Mutex<Vec<PlaybackState>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured);
        svc.set_state_emitter(Arc::new(move |state| {
            if let Ok(mut guard) = captured_clone.lock() {
                guard.push(state);
            }
        }));

        emit_state(&svc.shared, &full);
        emit_state(&svc.shared, &full);

        let snap_same_rev = snapshot_playback_for_update(&svc.shared, &full);
        assert!(snap_same_rev.queue.is_empty());
        assert!(snap_same_rev.queue_omitted);
        assert_eq!(snap_same_rev.queue_total, 2000);
        assert_eq!(snap_same_rev.queue_revision, 1);

        full.queue_revision = 2;
        emit_state(&svc.shared, &full);

        let emitted = captured.lock().expect("captured lock");
        assert_eq!(emitted.len(), 3);

        assert_eq!(emitted[0].queue.len(), 2000);
        assert!(!emitted[0].queue_omitted);
        assert_eq!(emitted[0].queue_total, 2000);
        assert_eq!(emitted[0].queue_revision, 1);

        assert!(emitted[1].queue.is_empty());
        assert!(emitted[1].queue_omitted);
        assert_eq!(emitted[1].queue_total, 2000);
        assert_eq!(emitted[1].queue_revision, 1);

        assert_eq!(emitted[2].queue.len(), 2000);
        assert!(!emitted[2].queue_omitted);
        assert_eq!(emitted[2].queue_total, 2000);
        assert_eq!(emitted[2].queue_revision, 2);
        drop(emitted);

        // Verify get_state ALWAYS returns full queue even after revision was already emitted.
        {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.playback = full.clone();
        }
        let hydrated = svc.get_state();
        assert_eq!(hydrated.queue.len(), 2000);
        assert!(!hydrated.queue_omitted);
        assert_eq!(hydrated.queue_total, 2000);
        assert_eq!(hydrated.queue_revision, 2);
    }

    #[test]
    fn stop_and_clear_queue_reset_pending_load_seek_offsets() {
        let db = Database::new_in_memory().expect("in-memory db");
        let svc = AudioService::new(db);

        let mock_track = LocalTrack {
            id: "pending-seek-trk-1".to_string(),
            album_id: "pending-seek-alb-1".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Nocturne Op. 9 No. 2".to_string(),
            artist: "Reference Pianist".to_string(),
            file_path: r"E:\__nonexistent_pending_seek__\01.flac".to_string(),
            duration_secs: 270.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            ..Default::default()
        };

        let rev_before_clear = {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.playback.queue = vec![mock_track.clone()];
            st.playback.queue_index = 0;
            st.playback.current_track = Some(mock_track);
            bump_playback_queue_revision(&svc.shared, &mut st);
            st.pending_seek_on_load_secs = Some(42.75);
            st.pending_restore_position_secs = Some(18.5);
            st.playback.queue_revision
        };

        let stopped = svc.stop().expect("stop should succeed");
        assert!(!stopped.is_playing);
        {
            let st = svc.shared.state.lock().expect("state lock");
            assert!(
                st.pending_seek_on_load_secs.is_none(),
                "stop() must reset pending_seek_on_load_secs"
            );
            assert!(
                st.pending_restore_position_secs.is_none(),
                "stop() must reset pending_restore_position_secs"
            );
            assert_eq!(st.playback.queue.len(), 1);
        }

        {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.pending_seek_on_load_secs = Some(91.25);
            st.pending_restore_position_secs = Some(55.0);
        }

        let cleared = svc.clear_queue().expect("clear_queue should succeed");
        assert!(cleared.queue.is_empty());
        assert_eq!(cleared.queue_total, 0);
        assert!(!cleared.queue_omitted);
        assert!(cleared.queue_revision > rev_before_clear);
        {
            let st = svc.shared.state.lock().expect("state lock");
            assert!(
                st.pending_seek_on_load_secs.is_none(),
                "clear_queue() must reset pending_seek_on_load_secs"
            );
            assert!(
                st.pending_restore_position_secs.is_none(),
                "clear_queue() must reset pending_restore_position_secs"
            );
            assert!(st.playback.queue.is_empty());
        }
    }

    #[test]
    fn test_v170_poller_mode_classification_sleep_and_zero_spin_idle() {
        // 1. Exhaustive classification across all 8 `(has_loaded_source, is_playing, file_loaded)` combinations.
        assert_eq!(classify_poller_mode(false, false, false), PollerMode::Idle);
        assert_eq!(classify_poller_mode(false, false, true), PollerMode::Idle);
        assert_eq!(classify_poller_mode(false, true, false), PollerMode::Idle);
        assert_eq!(classify_poller_mode(false, true, true), PollerMode::Idle);
        assert_eq!(classify_poller_mode(true, false, true), PollerMode::Paused);
        assert_eq!(
            classify_poller_mode(true, false, false),
            PollerMode::ActiveOrLoading
        );
        assert_eq!(
            classify_poller_mode(true, true, false),
            PollerMode::ActiveOrLoading
        );
        assert_eq!(
            classify_poller_mode(true, true, true),
            PollerMode::ActiveOrLoading
        );

        // Verify FFI property read budgets per mode.
        assert_eq!(poller_mode_property_ffi_reads(PollerMode::Idle), 0);
        assert_eq!(poller_mode_property_ffi_reads(PollerMode::Paused), 1);
        assert_eq!(
            poller_mode_property_ffi_reads(PollerMode::ActiveOrLoading),
            11
        );

        // 2. Hotplug watch classification.
        assert!(has_pending_hotplug_watch_fields(
            true, "auto", "auto", false, false
        ));
        assert!(!has_pending_hotplug_watch_fields(
            false, "auto", "auto", false, false
        ));
        assert!(!has_pending_hotplug_watch_fields(
            false,
            "wasapi/{dac}",
            "wasapi/{dac}",
            false,
            false
        ));
        assert!(has_pending_hotplug_watch_fields(
            false,
            "wasapi/{dac}",
            "auto",
            false,
            false
        ));
        assert!(has_pending_hotplug_watch_fields(
            false,
            "wasapi/{dac}",
            "wasapi/{dac}",
            true,
            false
        ));
        assert!(has_pending_hotplug_watch_fields(
            false,
            "wasapi/{dac}",
            "wasapi/{dac}",
            false,
            true
        ));

        // 3. Adaptive sleep intervals for Idle / Paused / ActiveOrLoading.
        let idle_sleep =
            compute_idle_or_paused_sleep(PollerMode::Idle, false, false, None).expect("idle sleep");
        assert_eq!(idle_sleep, Duration::from_millis(4_000));

        let idle_hotplug_sleep =
            compute_idle_or_paused_sleep(PollerMode::Idle, true, false, None)
                .expect("idle hotplug sleep");
        assert_eq!(idle_hotplug_sleep, Duration::from_millis(2_000));

        let paused_sleep = compute_idle_or_paused_sleep(PollerMode::Paused, false, false, None)
            .expect("paused sleep");
        assert_eq!(paused_sleep, Duration::from_millis(800));

        // Crisp 3.0s WASAPI Exclusive release countdown clamping: min(800ms, remaining).
        assert_eq!(
            compute_idle_or_paused_sleep(
                PollerMode::Paused,
                false,
                true,
                Some(Duration::from_millis(2_400)),
            ),
            Some(Duration::from_millis(800))
        );
        assert_eq!(
            compute_idle_or_paused_sleep(
                PollerMode::Paused,
                false,
                true,
                Some(Duration::from_millis(320)),
            ),
            Some(Duration::from_millis(320))
        );
        assert_eq!(
            compute_idle_or_paused_sleep(PollerMode::Paused, false, true, Some(Duration::ZERO)),
            Some(Duration::from_millis(PAUSED_RELEASE_MIN_SLEEP_MS))
        );
        assert_eq!(
            compute_idle_or_paused_sleep(PollerMode::ActiveOrLoading, false, false, None),
            None
        );

        // 4. Direct `poll_tick` integration test without requiring `libmpv-2.dll`.
        let db = Database::new_in_memory().expect("in-memory db");
        let svc = AudioService::new(db);
        // Stop background poller thread cleanly so synchronous `poll_tick` calls are deterministic.
        svc.shared.running.store(false, Ordering::SeqCst);
        wake_poller(&svc.shared);
        if let Ok(mut guard) = svc.poller.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }

        let mut last_emit = Instant::now();
        let mut paused_countdown: Option<(u64, Instant)> = None;

        // Idle without hotplug watch -> 4000ms sleep, hotplug skipped, post-stop drain runs at most once.
        {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.loaded_source = None;
            st.auto_switch_usb_dac = false;
            st.playback.audio_device = "auto".to_string();
            st.playback.active_audio_device = "auto".to_string();
            st.playback.standby_device_name = None;
            st.playback.device_fallback_reason = None;
        }
        svc.shared
            .needs_post_stop_drain
            .store(true, Ordering::Release);
        let tick1 = poll_tick(&svc.shared, &mut last_emit, &mut paused_countdown);
        assert_eq!(tick1.next_sleep, Duration::from_millis(4_000));
        assert!(!tick1.should_check_hotplug);
        assert!(
            !svc.shared.needs_post_stop_drain.load(Ordering::Acquire),
            "first idle tick must clear needs_post_stop_drain"
        );

        let tick2 = poll_tick(&svc.shared, &mut last_emit, &mut paused_countdown);
        assert_eq!(tick2.next_sleep, Duration::from_millis(4_000));
        assert!(!tick2.should_check_hotplug);
        assert!(!svc.shared.needs_post_stop_drain.load(Ordering::Acquire));

        // Idle with pending hotplug watch (`auto_switch_usb_dac = true`) -> 2000ms sleep & hotplug enabled.
        {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.auto_switch_usb_dac = true;
        }
        let tick_watch = poll_tick(&svc.shared, &mut last_emit, &mut paused_countdown);
        assert_eq!(tick_watch.next_sleep, Duration::from_millis(2_000));
        assert!(tick_watch.should_check_hotplug);

        // Idle with offline standby DAC -> 2000ms sleep & hotplug enabled.
        {
            let mut st = svc.shared.state.lock().expect("state lock");
            st.auto_switch_usb_dac = false;
            st.playback.audio_device = "wasapi/{fiio-k9}".to_string();
            st.playback.active_audio_device = "auto".to_string();
            st.playback.standby_device_name = Some("FiiO K9".to_string());
        }
        let tick_standby = poll_tick(&svc.shared, &mut last_emit, &mut paused_countdown);
        assert_eq!(tick_standby.next_sleep, Duration::from_millis(2_000));
        assert!(tick_standby.should_check_hotplug);
    }

    #[test]
    fn test_v170_smtc_tray_dedup_and_album_cache_benchmark() {
        struct DedupHarness {
            album_cache: Option<(String, String)>,
            last_fp: Option<SmtcTrayFingerprint>,
            db_queries: usize,
            smtc_updates: usize,
        }

        impl DedupHarness {
            fn dispatch(
                &mut self,
                is_playing: bool,
                album_id: &str,
                title: &str,
                artist: &str,
                cover: Option<&str>,
            ) {
                let album_title = match smtc_album_cache_lookup(&self.album_cache, album_id) {
                    Some(hit) => hit,
                    None => {
                        self.db_queries += 1;
                        let fetched = format!("Album::{album_id}");
                        self.album_cache = Some((album_id.to_string(), fetched.clone()));
                        fetched
                    }
                };
                let fp: SmtcTrayFingerprint = (
                    is_playing,
                    true,
                    title.to_string(),
                    artist.to_string(),
                    album_title,
                    cover.map(str::to_string),
                );
                if smtc_fingerprint_changed(&mut self.last_fp, &fp) {
                    self.smtc_updates += 1;
                }
            }
        }

        let mut harness = DedupHarness {
            album_cache: None,
            last_fp: None,
            db_queries: 0,
            smtc_updates: 0,
        };

        // 100 consecutive volume / loop-mode / RAM-preload state updates on the same track.
        for _ in 0..100 {
            harness.dispatch(
                true,
                "alb-beethoven-9",
                "Symphony No. 9",
                "Berlin Philharmonic",
                Some(r"E:\Music\cover.jpg"),
            );
        }
        assert_eq!(
            harness.db_queries, 1,
            "100 consecutive non-metadata updates must execute exactly 1 DB album query"
        );
        assert_eq!(
            harness.smtc_updates, 1,
            "100 consecutive non-metadata updates must execute exactly 1 SMTC/Tray update"
        );

        let idle_sleep =
            compute_idle_or_paused_sleep(PollerMode::Idle, false, false, None).expect("idle");
        let paused_sleep =
            compute_idle_or_paused_sleep(PollerMode::Paused, false, false, None).expect("paused");
        eprintln!(
            "[BENCH-V17-POLLER] idle_ffi_reads={} (before=11) paused_ffi_reads={} (before=11) idle_sleep_ms={} (before={}) paused_sleep_ms={} (before={}) 100x_updates_db_queries={} (before=100) 100x_updates_smtc_calls={} (before=100)",
            poller_mode_property_ffi_reads(PollerMode::Idle),
            poller_mode_property_ffi_reads(PollerMode::Paused),
            idle_sleep.as_millis(),
            gapless_cue::DEFAULT_POLL_INTERVAL_MS,
            paused_sleep.as_millis(),
            gapless_cue::DEFAULT_POLL_INTERVAL_MS,
            harness.db_queries,
            harness.smtc_updates,
        );

        // Play/pause toggle updates SMTC without any extra DB query (cache hit on same album_id).
        harness.dispatch(
            false,
            "alb-beethoven-9",
            "Symphony No. 9",
            "Berlin Philharmonic",
            Some(r"E:\Music\cover.jpg"),
        );
        assert_eq!(harness.db_queries, 1);
        assert_eq!(harness.smtc_updates, 2);

        // Cover change updates SMTC without any extra DB query.
        harness.dispatch(
            false,
            "alb-beethoven-9",
            "Symphony No. 9",
            "Berlin Philharmonic",
            Some(r"E:\Music\cover_hd.jpg"),
        );
        assert_eq!(harness.db_queries, 1);
        assert_eq!(harness.smtc_updates, 3);

        // Switching to a new album triggers 1 new DB query + 1 SMTC update.
        harness.dispatch(
            true,
            "alb-mahler-5",
            "Symphony No. 5",
            "Vienna Philharmonic",
            None,
        );
        assert_eq!(harness.db_queries, 2);
        assert_eq!(harness.smtc_updates, 4);

        // Virtual / empty album IDs never trigger SQLite lookups.
        assert_eq!(
            smtc_album_cache_lookup(&harness.album_cache, ""),
            Some(String::new())
        );
        assert_eq!(
            smtc_album_cache_lookup(&harness.album_cache, "ext::temp"),
            Some(String::new())
        );
        assert_eq!(
            smtc_album_cache_lookup(&harness.album_cache, "dap::usb::1"),
            Some(String::new())
        );
        assert_eq!(
            smtc_album_cache_lookup(&harness.album_cache, "optical::disc1"),
            Some(String::new())
        );

        // End-to-end check on AudioService + SmtcController::noop().
        let db = Database::new_in_memory().expect("in-memory db");
        let svc = AudioService::new(db);
        svc.attach_smtc(SmtcController::noop());
        let mut pb = PlaybackState {
            is_playing: true,
            current_track: Some(LocalTrack {
                id: "trk-1".to_string(),
                album_id: "alb-dedup-1".to_string(),
                title: "Adagio".to_string(),
                artist: "Chamber Ensemble".to_string(),
                cover_path: Some(r"E:\Music\adagio.jpg".to_string()),
                ..Default::default()
            }),
            ..PlaybackState::default()
        };
        for vol in 0u8..100u8 {
            pb.volume = vol;
            pb.loop_mode = if vol % 2 == 0 {
                "list".to_string()
            } else {
                "one".to_string()
            };
            pb.ram_preload_active = vol % 3 == 0;
            sync_smtc_and_tray_from_state(&svc.shared, &pb);
        }
        {
            let cached = svc
                .shared
                .cached_smtc_album_title
                .lock()
                .expect("album cache lock");
            assert_eq!(
                cached.as_ref().map(|(id, _)| id.as_str()),
                Some("alb-dedup-1")
            );
        }
        {
            let fp = svc
                .shared
                .last_smtc_tray_fingerprint
                .lock()
                .expect("fp lock");
            assert_eq!(
                fp.as_ref(),
                Some(&(
                    true,
                    true,
                    "Adagio".to_string(),
                    "Chamber Ensemble".to_string(),
                    String::new(),
                    Some(r"E:\Music\adagio.jpg".to_string()),
                ))
            );
        }
    }
}
