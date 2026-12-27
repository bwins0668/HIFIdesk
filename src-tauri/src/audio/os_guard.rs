use std::sync::atomic::{AtomicBool, Ordering};

/// RAII guard elevating the current OS thread into the Windows Multimedia Class
/// Scheduler Service (MMCSS) `"Pro Audio"` profile (falling back to `"Audio"`).
///
/// While active, Windows schedules this thread with low-latency multimedia priority
/// so WASAPI Exclusive playback loops and CUE boundary polling avoid scheduling jitter.
/// Dropping the guard on the same thread cleanly reverts the MMCSS registration via
/// `AvRevertMmThreadCharacteristics`.
///
/// Intentionally `!Send` and `!Sync` because Windows requires
/// `AvRevertMmThreadCharacteristics` to run on the same thread that called
/// `AvSetMmThreadCharacteristicsW`.
#[derive(Debug)]
pub struct ProAudioThreadGuard {
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
    #[cfg(not(windows))]
    _not_send: std::marker::PhantomData<*mut ()>,
}

impl ProAudioThreadGuard {
    /// Registers the calling thread with Windows MMCSS `"Pro Audio"` characteristics,
    /// falling back to `"Audio"` if `"Pro Audio"` is unavailable.
    ///
    /// Never panics: if MMCSS elevation fails or on non-Windows platforms, returns an
    /// inactive guard (`is_elevated() == false`).
    pub fn enter() -> Self {
        #[cfg(windows)]
        {
            let mut task_index: u32 = 0;
            // SAFETY: `TASK_PRO_AUDIO_UTF16` is a valid null-terminated UTF-16 string and
            // `task_index` is a valid writable `u32` pointer for the duration of the call.
            let mut handle = unsafe {
                win::AvSetMmThreadCharacteristicsW(
                    win::TASK_PRO_AUDIO_UTF16.as_ptr(),
                    &mut task_index,
                )
            };

            if !handle.is_null() {
                tracing::debug!(
                    "MMCSS elevated audio thread with 'Pro Audio' characteristics (task_index={task_index})"
                );
            } else {
                let pro_err = std::io::Error::last_os_error();
                task_index = 0;
                // SAFETY: `TASK_AUDIO_UTF16` is a valid null-terminated UTF-16 string and
                // `task_index` is a valid writable `u32` pointer for the duration of the call.
                handle = unsafe {
                    win::AvSetMmThreadCharacteristicsW(
                        win::TASK_AUDIO_UTF16.as_ptr(),
                        &mut task_index,
                    )
                };

                if !handle.is_null() {
                    tracing::debug!(
                        "MMCSS 'Pro Audio' unavailable ({pro_err}); elevated audio thread with 'Audio' fallback (task_index={task_index})"
                    );
                } else {
                    tracing::warn!(
                        "MMCSS audio thread elevation failed for 'Pro Audio' ({pro_err}) and 'Audio' ({})",
                        std::io::Error::last_os_error()
                    );
                }
            }

            Self { handle }
        }

        #[cfg(not(windows))]
        {
            Self {
                _not_send: std::marker::PhantomData,
            }
        }
    }

    /// Returns `true` if the calling thread is currently elevated via MMCSS.
    pub fn is_elevated(&self) -> bool {
        #[cfg(windows)]
        {
            !self.handle.is_null()
        }

        #[cfg(not(windows))]
        {
            false
        }
    }
}

impl Drop for ProAudioThreadGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            if !self.handle.is_null() {
                let handle = self.handle;
                self.handle = std::ptr::null_mut();
                // SAFETY: `handle` is a non-null MMCSS task handle returned by
                // `AvSetMmThreadCharacteristicsW` on this thread and has not been reverted.
                let ok = unsafe { win::AvRevertMmThreadCharacteristics(handle) };
                if ok == 0 {
                    tracing::debug!(
                        "AvRevertMmThreadCharacteristics returned FALSE: {}",
                        std::io::Error::last_os_error()
                    );
                }
            }
        }
    }
}

/// Thread-affine MMCSS `"Pro Audio"` lifecycle controller (`!Send`, `!Sync`).
///
/// Guarantees strict acquire/release symmetry on the audio poller thread:
/// - Starts **released** (`is_active() == false`, `is_elevated() == false`) so an idle,
///   paused, or stopped application never holds real-time MMCSS thread elevation.
/// - Acquires [`ProAudioThreadGuard`] only when transitioning into active playback
///   (`set_playing(true)`), and immediately drops/reverts it on the exact same OS thread
///   when paused, stopped, end-of-queue reached, errored, idle-released, or `Drop`ped.
#[derive(Debug)]
pub struct ProAudioThreadController {
    guard: Option<ProAudioThreadGuard>,
    active: bool,
    _not_send: std::marker::PhantomData<*mut ()>,
}

impl ProAudioThreadController {
    /// Creates an inactive `ProAudioThreadController` holding no MMCSS handle.
    pub const fn new() -> Self {
        Self {
            guard: None,
            active: false,
            _not_send: std::marker::PhantomData,
        }
    }

    /// Synchronizes MMCSS `"Pro Audio"` elevation idempotently with `is_playing`.
    ///
    /// Returns `true` when MMCSS thread elevation is currently active on this OS thread.
    pub fn set_playing(&mut self, is_playing: bool) -> bool {
        self.set_playing_with(
            is_playing,
            || Some(ProAudioThreadGuard::enter()),
            |guard| drop(guard),
        )
    }

    /// Returns `true` when the controller is in the active-playback state.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Returns `true` when an underlying OS MMCSS handle is currently elevated.
    pub fn is_elevated(&self) -> bool {
        self.guard.as_ref().is_some_and(ProAudioThreadGuard::is_elevated)
    }

    fn set_playing_with<Acquire, Release>(
        &mut self,
        is_playing: bool,
        acquire: Acquire,
        release: Release,
    ) -> bool
    where
        Acquire: FnOnce() -> Option<ProAudioThreadGuard>,
        Release: FnOnce(Option<ProAudioThreadGuard>),
    {
        if self.active == is_playing {
            return self.is_elevated();
        }
        self.active = is_playing;
        if is_playing {
            self.guard = acquire();
            self.is_elevated()
        } else {
            let prev = self.guard.take();
            release(prev);
            false
        }
    }
}

impl Default for ProAudioThreadController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ProAudioThreadController {
    fn drop(&mut self) {
        let _ = self.set_playing(false);
    }
}

/// Opts the current process out of Windows 10/11 EcoQoS (`ProcessPowerThrottling`)
/// execution-speed throttling.
///
/// This prevents Windows 11 from demoting a minimized or backgrounded HiResDesk process
/// onto power-throttled efficiency cores while WASAPI Exclusive audio is streaming.
///
/// Returns `true` on success, and `false` safely on unsupported older Windows builds
/// or non-Windows platforms. Never panics.
pub fn disable_process_eco_qos() -> bool {
    #[cfg(windows)]
    {
        let mut state = win::ProcessPowerThrottlingState {
            version: win::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: win::PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: 0,
        };
        let state_size = std::mem::size_of::<win::ProcessPowerThrottlingState>() as u32;

        // SAFETY: `GetCurrentProcess` returns a valid pseudo-handle for the current process,
        // and `state` is a valid, properly sized `PROCESS_POWER_THROTTLING_STATE` struct
        // matching `ProcessPowerThrottling` (class 4).
        let ok = unsafe {
            let process = win::GetCurrentProcess();
            win::SetProcessInformation(
                process,
                win::PROCESS_POWER_THROTTLING_CLASS,
                (&mut state as *mut win::ProcessPowerThrottlingState).cast::<std::ffi::c_void>(),
                state_size,
            )
        };

        if ok != 0 {
            tracing::info!("Disabled Windows ProcessPowerThrottling (EcoQoS) for HiResDesk");
            true
        } else {
            tracing::debug!(
                "SetProcessInformation(ProcessPowerThrottling) unavailable or declined: {}",
                std::io::Error::last_os_error()
            );
            false
        }
    }

    #[cfg(not(windows))]
    {
        false
    }
}

/// Thread-safe playback sleep inhibitor backed by Windows `SetThreadExecutionState`.
///
/// While playing, prevents the PC and USB DAC from entering automatic sleep
/// (`ES_CONTINUOUS | ES_SYSTEM_REQUIRED`) while deliberately omitting
/// `ES_DISPLAY_REQUIRED` so the monitor can still turn off naturally in a dark
/// listening room.
///
/// State transitions are tracked via an `AtomicBool` so repeated calls with the
/// same state (e.g., from a 250ms `poll_loop`) perform zero OS syscalls. Dropping
/// the guard guarantees `set_playing(false)` is invoked so execution state never leaks.
#[derive(Debug)]
pub struct PlaybackSleepGuard {
    active: AtomicBool,
}

impl PlaybackSleepGuard {
    /// Creates an inactive `PlaybackSleepGuard`.
    pub const fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
        }
    }

    /// Updates playback sleep inhibition idempotently, invoking `SetThreadExecutionState`
    /// only when transitioning between playing and non-playing states.
    pub fn set_playing(&self, is_playing: bool) {
        self.set_playing_with(is_playing, apply_execution_state);
    }

    /// Returns `true` if sleep inhibition is currently active.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn set_playing_with<F>(&self, is_playing: bool, apply_os_state: F)
    where
        F: FnOnce(bool),
    {
        let prev = self.active.swap(is_playing, Ordering::AcqRel);
        if prev != is_playing {
            apply_os_state(is_playing);
        }
    }
}

impl Default for PlaybackSleepGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PlaybackSleepGuard {
    fn drop(&mut self) {
        self.set_playing(false);
    }
}

fn apply_execution_state(is_playing: bool) {
    #[cfg(windows)]
    {
        let flags = win::execution_state_flags(is_playing);
        // SAFETY: `SetThreadExecutionState` takes a plain `EXECUTION_STATE` bitmask
        // with no pointer arguments and is safe to call from any thread.
        let prev = unsafe { win::SetThreadExecutionState(flags) };
        if prev == 0 {
            tracing::warn!(
                "SetThreadExecutionState(is_playing={is_playing}, flags=0x{flags:08X}) failed: {}",
                std::io::Error::last_os_error()
            );
        } else {
            tracing::debug!(
                "Updated Windows thread execution state (is_playing={is_playing}, flags=0x{flags:08X}, prev=0x{prev:08X})"
            );
        }
    }

    #[cfg(not(windows))]
    {
        let _ = is_playing;
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    /// UTF-16 null-terminated `"Pro Audio"`.
    pub(super) const TASK_PRO_AUDIO_UTF16: &[u16] = &[
        b'P' as u16,
        b'r' as u16,
        b'o' as u16,
        b' ' as u16,
        b'A' as u16,
        b'u' as u16,
        b'd' as u16,
        b'i' as u16,
        b'o' as u16,
        0,
    ];

    /// UTF-16 null-terminated `"Audio"` fallback task name.
    pub(super) const TASK_AUDIO_UTF16: &[u16] = &[
        b'A' as u16,
        b'u' as u16,
        b'd' as u16,
        b'i' as u16,
        b'o' as u16,
        0,
    ];

    /// `PROCESS_INFORMATION_CLASS::ProcessPowerThrottling` (`processthreadsapi.h`).
    pub(super) const PROCESS_POWER_THROTTLING_CLASS: i32 = 4;
    /// `PROCESS_POWER_THROTTLING_CURRENT_VERSION` (`processthreadsapi.h`).
    pub(super) const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
    /// `PROCESS_POWER_THROTTLING_EXECUTION_SPEED` (`processthreadsapi.h`).
    pub(super) const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;

    /// `ES_SYSTEM_REQUIRED` (`winbase.h`).
    pub(super) const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
    /// `ES_DISPLAY_REQUIRED` (`winbase.h`) — intentionally NOT set during playback.
    #[cfg(test)]
    pub(super) const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;
    /// `ES_CONTINUOUS` (`winbase.h`).
    pub(super) const ES_CONTINUOUS: u32 = 0x8000_0000;

    /// `PROCESS_POWER_THROTTLING_STATE` (`processthreadsapi.h`).
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[allow(dead_code)] // Fields are read across the Win32 FFI boundary by SetProcessInformation.
    pub(super) struct ProcessPowerThrottlingState {
        pub version: u32,
        pub control_mask: u32,
        pub state_mask: u32,
    }

    #[link(name = "avrt")]
    extern "system" {
        pub(super) fn AvSetMmThreadCharacteristicsW(
            task_name: *const u16,
            task_index: *mut u32,
        ) -> *mut c_void;

        pub(super) fn AvRevertMmThreadCharacteristics(avrt_handle: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub(super) fn GetCurrentProcess() -> *mut c_void;

        pub(super) fn SetProcessInformation(
            h_process: *mut c_void,
            process_information_class: i32,
            process_information: *mut c_void,
            process_information_size: u32,
        ) -> i32;

        pub(super) fn SetThreadExecutionState(es_flags: u32) -> u32;
    }

    /// Computes the `EXECUTION_STATE` bitmask for a playback state transition.
    ///
    /// Deliberately omits `ES_DISPLAY_REQUIRED` so the monitor can turn off naturally
    /// in a dark listening room while preventing the PC and USB DAC from sleeping.
    pub(super) const fn execution_state_flags(is_playing: bool) -> u32 {
        if is_playing {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn pro_audio_thread_guard_enter_and_drop_lifecycle() {
        let guard = ProAudioThreadGuard::enter();
        let first_elevated = guard.is_elevated();
        #[cfg(not(windows))]
        assert!(!first_elevated);
        drop(guard);

        let second_guard = ProAudioThreadGuard::enter();
        assert_eq!(second_guard.is_elevated(), first_elevated);
        drop(second_guard);
    }

    #[test]
    fn disable_process_eco_qos_never_panics_and_is_repeatable() {
        let first = disable_process_eco_qos();
        let second = disable_process_eco_qos();
        assert_eq!(first, second);
        #[cfg(not(windows))]
        assert!(!first);
    }

    #[test]
    fn playback_sleep_guard_transitions_are_idempotent() {
        let guard = PlaybackSleepGuard::default();
        assert!(!guard.is_active());

        let mut transitions: Vec<bool> = Vec::new();

        guard.set_playing_with(false, |v| transitions.push(v));
        assert!(transitions.is_empty());
        assert!(!guard.is_active());

        guard.set_playing_with(true, |v| transitions.push(v));
        assert_eq!(transitions, vec![true]);
        assert!(guard.is_active());

        // Repeated `true` must not invoke the OS callback again.
        guard.set_playing_with(true, |v| transitions.push(v));
        assert_eq!(transitions, vec![true]);
        assert!(guard.is_active());

        guard.set_playing_with(false, |v| transitions.push(v));
        assert_eq!(transitions, vec![true, false]);
        assert!(!guard.is_active());

        // Repeated `false` must not invoke the OS callback again.
        guard.set_playing_with(false, |v| transitions.push(v));
        assert_eq!(transitions, vec![true, false]);
        assert!(!guard.is_active());
    }

    #[test]
    fn playback_sleep_guard_is_thread_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PlaybackSleepGuard>();

        let guard = Arc::new(PlaybackSleepGuard::new());
        let worker_guard = Arc::clone(&guard);
        let handle = std::thread::spawn(move || {
            worker_guard.set_playing(true);
            assert!(worker_guard.is_active());
        });
        handle.join().expect("worker thread should not panic");

        assert!(guard.is_active());
        guard.set_playing(false);
        assert!(!guard.is_active());
    }

    #[test]
    fn playback_sleep_guard_drop_releases_state() {
        #[cfg(windows)]
        let _ = unsafe { win::SetThreadExecutionState(win::ES_CONTINUOUS) };

        let guard = PlaybackSleepGuard::new();
        assert!(!guard.is_active());
        guard.set_playing(true);
        assert!(guard.is_active());

        #[cfg(windows)]
        {
            let during = unsafe {
                win::SetThreadExecutionState(win::ES_CONTINUOUS | win::ES_SYSTEM_REQUIRED)
            };
            if during != 0 {
                assert_ne!(during & win::ES_SYSTEM_REQUIRED, 0);
                assert_eq!(during & win::ES_DISPLAY_REQUIRED, 0);
            }
        }

        drop(guard);

        #[cfg(windows)]
        {
            let after_drop = unsafe { win::SetThreadExecutionState(win::ES_CONTINUOUS) };
            if after_drop != 0 {
                assert_eq!(after_drop & win::ES_SYSTEM_REQUIRED, 0);
                assert_eq!(after_drop & win::ES_DISPLAY_REQUIRED, 0);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn win_ffi_constants_and_struct_layout_are_exact() {
        assert_eq!(std::mem::size_of::<win::ProcessPowerThrottlingState>(), 12);
        assert_eq!(std::mem::align_of::<win::ProcessPowerThrottlingState>(), 4);
        assert_eq!(win::PROCESS_POWER_THROTTLING_CLASS, 4);
        assert_eq!(win::PROCESS_POWER_THROTTLING_CURRENT_VERSION, 1);
        assert_eq!(win::PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0x1);

        let playing_flags = win::execution_state_flags(true);
        assert_eq!(
            playing_flags,
            win::ES_CONTINUOUS | win::ES_SYSTEM_REQUIRED
        );
        assert_eq!(playing_flags & win::ES_DISPLAY_REQUIRED, 0);
        assert_eq!(win::execution_state_flags(false), win::ES_CONTINUOUS);

        assert_eq!(win::TASK_PRO_AUDIO_UTF16.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&win::TASK_PRO_AUDIO_UTF16[..win::TASK_PRO_AUDIO_UTF16.len() - 1])
                .expect("valid UTF-16"),
            "Pro Audio"
        );

        assert_eq!(win::TASK_AUDIO_UTF16.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&win::TASK_AUDIO_UTF16[..win::TASK_AUDIO_UTF16.len() - 1])
                .expect("valid UTF-16"),
            "Audio"
        );
    }

    #[test]
    fn pro_audio_controller_acquire_release_symmetry_across_all_stop_reasons() {
        let mut ctrl = ProAudioThreadController::new();
        assert!(!ctrl.is_active());
        assert!(!ctrl.is_elevated());

        let events: std::cell::RefCell<Vec<&'static str>> = std::cell::RefCell::new(Vec::new());

        // Idempotent false at idle performs zero acquire/release calls.
        ctrl.set_playing_with(
            false,
            || {
                events.borrow_mut().push("acquire");
                None
            },
            |_| events.borrow_mut().push("release"),
        );
        assert!(events.borrow().is_empty());
        assert!(!ctrl.is_active());

        // Lifecycle transitions: Play -> Pause -> Resume -> IdleRelease -> Resume -> Error -> Play -> EndOfQueue -> Stop
        for reason in ["pause", "idle_release", "playback_error", "end_of_queue", "stop"] {
            let before_len = events.borrow().len();
            ctrl.set_playing(true);
            assert!(ctrl.is_active(), "must acquire on play before {reason}");
            #[cfg(windows)]
            let elevated_during_play = ctrl.is_elevated();
            #[cfg(not(windows))]
            let elevated_during_play = {
                assert!(!ctrl.is_elevated());
                false
            };

            // Repeated set_playing(true) is a no-op
            assert_eq!(ctrl.set_playing(true), elevated_during_play);

            // Release on pause / idle_release / error / end_of_queue / stop
            assert!(!ctrl.set_playing(false), "must release on {reason}");
            assert!(!ctrl.is_active(), "must be inactive after {reason}");
            assert!(!ctrl.is_elevated(), "must not remain elevated after {reason}");

            // Repeated set_playing(false) is a no-op
            ctrl.set_playing_with(
                false,
                || {
                    events.borrow_mut().push("unexpected_acquire");
                    None
                },
                |_| events.borrow_mut().push("unexpected_release"),
            );
            assert_eq!(events.borrow().len(), before_len);
        }

        // Verify Drop releases active MMCSS elevation deterministically
        ctrl.set_playing(true);
        assert!(ctrl.is_active());
        drop(ctrl);
    }

    #[test]
    fn playback_sleep_guard_symmetry_across_pause_stop_eof_error_idle_and_drop() {
        let guard = PlaybackSleepGuard::new();
        let mut os_calls: Vec<bool> = Vec::new();

        for reason in ["pause", "stopped", "end_of_queue", "playback_error", "idle_released"] {
            guard.set_playing_with(true, |s| os_calls.push(s));
            assert!(guard.is_active(), "sleep guard must be active before {reason}");

            guard.set_playing_with(false, |s| os_calls.push(s));
            assert!(
                !guard.is_active(),
                "sleep guard must be released on {reason}"
            );
        }

        assert_eq!(
            os_calls,
            vec![true, false, true, false, true, false, true, false, true, false]
        );
    }
}
