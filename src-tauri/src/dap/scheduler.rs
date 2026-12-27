use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{AppError, AppResult};

const BACKGROUND_YIELD_SLICE: Duration = Duration::from_millis(15);
const BACKGROUND_MAX_WAIT: Duration = Duration::from_secs(5);
const LARGE_TRACK_PREFETCH_THRESHOLD_BYTES: u64 = 80 * 1024 * 1024;
const LARGE_TRACK_PREFETCH_MIN_PROGRESS: f64 = 0.55;

struct ForegroundWaitGuard<'a> {
    counter: &'a AtomicU32,
}

impl<'a> ForegroundWaitGuard<'a> {
    fn new(counter: &'a AtomicU32) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for ForegroundWaitGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Two-tier priority preemptive WPD/MTP I/O scheduler.
///
/// Foreground playback operations (`acquire_foreground`) register in `foreground_waiters`
/// before blocking on `io_lock`. Background batch tasks (`acquire_background_slice`) and
/// periodic hot-plug polling (`try_acquire_hotplug`) observe pending foreground waiters
/// and yield so track materialization wins the next I/O slice without starvation.
#[derive(Debug)]
pub struct DapIoScheduler {
    io_lock: Arc<Mutex<()>>,
    foreground_waiters: AtomicU32,
    junk_cancel_flag: AtomicBool,
}

impl DapIoScheduler {
    pub fn new(io_lock: Arc<Mutex<()>>) -> Self {
        Self {
            io_lock,
            foreground_waiters: AtomicU32::new(0),
            junk_cancel_flag: AtomicBool::new(false),
        }
    }

    pub fn raw_lock(&self) -> &Arc<Mutex<()>> {
        &self.io_lock
    }

    pub fn has_foreground_waiters(&self) -> bool {
        self.foreground_waiters.load(Ordering::Acquire) > 0
    }

    /// Acquire the WPD/MTP I/O lock with foreground priority.
    ///
    /// Registers an RAII waiter guard before locking so background workers yield their
    /// next slice, and automatically decrements the waiter count once the lock is acquired
    /// or if locking fails / unwinds.
    pub fn acquire_foreground(&self) -> AppResult<MutexGuard<'_, ()>> {
        let _wait_guard = ForegroundWaitGuard::new(&self.foreground_waiters);
        self.io_lock
            .lock()
            .map_err(|_| AppError::Internal("DAP I/O lock poisoned".to_string()))
    }

    /// Acquire a background I/O slice (junk cleanup, metadata enrichment, prefetch).
    ///
    /// Yields in 15ms intervals (bounded to 5s) while any foreground waiter is pending
    /// so foreground track materialization wins lock handoff promptly.
    pub fn acquire_background_slice(&self) -> AppResult<MutexGuard<'_, ()>> {
        if self.has_foreground_waiters() {
            let started = Instant::now();
            while self.has_foreground_waiters() && started.elapsed() < BACKGROUND_MAX_WAIT {
                thread::sleep(BACKGROUND_YIELD_SLICE);
            }
        }
        self.io_lock
            .lock()
            .map_err(|_| AppError::Internal("DAP I/O lock poisoned".to_string()))
    }

    /// Non-blocking lock acquisition for periodic hot-plug polling.
    ///
    /// Immediately returns `None` if a foreground waiter is queued or the lock is busy.
    pub fn try_acquire_hotplug(&self) -> Option<MutexGuard<'_, ()>> {
        if self.has_foreground_waiters() {
            return None;
        }
        self.io_lock.try_lock().ok()
    }

    pub fn reset_junk_cancel(&self) {
        self.junk_cancel_flag.store(false, Ordering::Release);
    }

    pub fn request_junk_cancel(&self) {
        self.junk_cancel_flag.store(true, Ordering::Release);
    }

    pub fn is_junk_cancelled(&self) -> bool {
        self.junk_cancel_flag.load(Ordering::Acquire)
    }
}

/// Decide whether background prefetching of the next DAP track should proceed.
///
/// Always defers when foreground I/O waiters are queued. For large lossless/DSD tracks
/// (> 80 MiB), waits until current track playback reaches at least 55% progress so a
/// multi-second MTP transfer does not tie up the bus immediately after playback starts.
pub fn should_prefetch_next_dap_track(
    next_size_bytes: u64,
    current_pos_secs: f64,
    current_dur_secs: f64,
    has_fg_waiters: bool,
) -> bool {
    if has_fg_waiters {
        return false;
    }
    if next_size_bytes > LARGE_TRACK_PREFETCH_THRESHOLD_BYTES {
        current_dur_secs.is_finite()
            && current_pos_secs.is_finite()
            && current_dur_secs > 0.0
            && (current_pos_secs / current_dur_secs) >= LARGE_TRACK_PREFETCH_MIN_PROGRESS
    } else {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotplug_yields_when_foreground_is_waiting_or_lock_busy() {
        let lock = Arc::new(Mutex::new(()));
        let scheduler = Arc::new(DapIoScheduler::new(Arc::clone(&lock)));

        assert!(Arc::ptr_eq(scheduler.raw_lock(), &lock));

        {
            let hotplug_guard = scheduler.try_acquire_hotplug();
            assert!(hotplug_guard.is_some());
        }

        let held = lock.lock().unwrap();
        assert!(scheduler.try_acquire_hotplug().is_none());

        let fg_sched = Arc::clone(&scheduler);
        let fg_handle = thread::spawn(move || {
            let _guard = fg_sched.acquire_foreground().expect("fg lock");
        });

        let wait_start = Instant::now();
        while !scheduler.has_foreground_waiters() {
            assert!(
                wait_start.elapsed() < Duration::from_secs(2),
                "foreground thread did not register as waiter in time"
            );
            thread::sleep(Duration::from_millis(2));
        }
        assert!(scheduler.try_acquire_hotplug().is_none());

        drop(held);
        fg_handle.join().expect("fg thread panicked");
        assert!(!scheduler.has_foreground_waiters());
        assert!(scheduler.try_acquire_hotplug().is_some());
    }

    #[test]
    fn hotplug_skips_when_foreground_waiter_present_even_if_lock_free() {
        let scheduler = DapIoScheduler::new(Arc::new(Mutex::new(())));
        scheduler.foreground_waiters.store(1, Ordering::Release);
        assert!(scheduler.has_foreground_waiters());
        assert!(scheduler.try_acquire_hotplug().is_none());

        scheduler.foreground_waiters.store(0, Ordering::Release);
        assert!(!scheduler.has_foreground_waiters());
        assert!(scheduler.try_acquire_hotplug().is_some());
    }

    #[test]
    fn background_slice_yields_so_foreground_wins_promptly() {
        let scheduler = Arc::new(DapIoScheduler::new(Arc::new(Mutex::new(()))));
        let order = Arc::new(Mutex::new(Vec::new()));

        let bg1 = scheduler.acquire_background_slice().expect("bg1 lock");
        order.lock().unwrap().push("bg1");

        let fg_sched = Arc::clone(&scheduler);
        let fg_order = Arc::clone(&order);
        let fg_handle = thread::spawn(move || {
            let _fg_guard = fg_sched.acquire_foreground().expect("fg lock");
            fg_order.lock().unwrap().push("fg");
            thread::sleep(Duration::from_millis(25));
        });

        let wait_start = Instant::now();
        while !scheduler.has_foreground_waiters() {
            assert!(
                wait_start.elapsed() < Duration::from_secs(2),
                "foreground thread did not register as waiter in time"
            );
            thread::sleep(Duration::from_millis(2));
        }

        drop(bg1);
        let bg2 = scheduler.acquire_background_slice().expect("bg2 lock");
        order.lock().unwrap().push("bg2");
        drop(bg2);

        fg_handle.join().expect("fg thread panicked");
        assert_eq!(*order.lock().unwrap(), vec!["bg1", "fg", "bg2"]);
        assert!(!scheduler.has_foreground_waiters());
    }

    #[test]
    fn foreground_waiter_guard_decrements_on_poison_error() {
        let lock = Arc::new(Mutex::new(()));
        let poison_lock = Arc::clone(&lock);
        let _ = thread::spawn(move || {
            let _guard = poison_lock.lock().unwrap();
            panic!("intentional poison for test");
        })
        .join();

        let scheduler = DapIoScheduler::new(lock);
        assert!(matches!(
            scheduler.acquire_foreground(),
            Err(AppError::Internal(_))
        ));
        assert!(!scheduler.has_foreground_waiters());
        assert!(matches!(
            scheduler.acquire_background_slice(),
            Err(AppError::Internal(_))
        ));
        assert!(scheduler.try_acquire_hotplug().is_none());
    }

    #[test]
    fn junk_cancel_flag_lifecycle() {
        let scheduler = DapIoScheduler::new(Arc::new(Mutex::new(())));
        assert!(!scheduler.is_junk_cancelled());

        scheduler.request_junk_cancel();
        assert!(scheduler.is_junk_cancelled());

        scheduler.reset_junk_cancel();
        assert!(!scheduler.is_junk_cancelled());
    }

    #[test]
    fn prefetch_policy_respects_foreground_waiters_and_large_track_threshold() {
        let eighty_mib = 80 * 1024 * 1024_u64;
        let dsd64_size = 150 * 1024 * 1024_u64;

        assert!(!should_prefetch_next_dap_track(
            10 * 1024 * 1024,
            90.0,
            100.0,
            true
        ));
        assert!(!should_prefetch_next_dap_track(
            dsd64_size,
            95.0,
            100.0,
            true
        ));

        assert!(should_prefetch_next_dap_track(
            10 * 1024 * 1024,
            0.0,
            240.0,
            false
        ));
        assert!(should_prefetch_next_dap_track(eighty_mib, 0.0, 0.0, false));

        assert!(!should_prefetch_next_dap_track(
            eighty_mib + 1,
            54.9,
            100.0,
            false
        ));
        assert!(should_prefetch_next_dap_track(
            eighty_mib + 1,
            55.0,
            100.0,
            false
        ));
        assert!(!should_prefetch_next_dap_track(
            dsd64_size,
            10.0,
            240.0,
            false
        ));
        assert!(should_prefetch_next_dap_track(
            dsd64_size,
            132.0,
            240.0,
            false
        ));
        assert!(!should_prefetch_next_dap_track(
            dsd64_size,
            100.0,
            0.0,
            false
        ));
        assert!(!should_prefetch_next_dap_track(
            dsd64_size,
            100.0,
            -10.0,
            false
        ));
        assert!(!should_prefetch_next_dap_track(
            dsd64_size,
            f64::NAN,
            100.0,
            false
        ));
        assert!(!should_prefetch_next_dap_track(
            dsd64_size,
            80.0,
            f64::NAN,
            false
        ));
    }
}
