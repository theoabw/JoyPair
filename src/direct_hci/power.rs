//! System sleep/resume detection for Direct HCI adapter recovery.
//!
//! When a PC enters sleep or hibernation, USB Bluetooth adapters (especially
//! RAM-patched Realtek chips like RTL8851B/RTL8761B) can lose their volatile
//! firmware patch and reset HCI state (Page Scan, Event Mask, Simple Pairing)
//! without closing the host's WinUSB handle. Re-opening the transport and
//! re-running firmware + HCI initialization after resume restores both
//! normal-button wakes and SYNC pairing.

use std::time::{Duration, Instant, SystemTime};

/// Default gap threshold for clock-based sleep detection when an OS power
/// broadcast is not delivered (Windows Modern Standby / Linux suspend).
pub const DEFAULT_SLEEP_GAP_THRESHOLD: Duration = Duration::from_secs(10);

/// Cross-platform sleep/resume gap detector.
///
/// Tracks both monotonic (`Instant`) and wall-clock (`SystemTime`) progress on
/// each worker tick:
/// - On Windows, `Instant` (`QueryPerformanceCounter`) keeps advancing during
///   S3 sleep and Modern Standby, so the worker loop sees a large `monotonic_gap`
///   on the first tick after wake.
/// - On Linux, `Instant` (`CLOCK_MONOTONIC`) pauses during suspend while
///   `SystemTime` (`CLOCK_REALTIME`) advances, so `wall_gap - monotonic_gap`
///   jumps by the suspend duration.
pub struct SleepDetector {
    threshold: Duration,
    last_instant: Instant,
    last_system: SystemTime,
}

impl SleepDetector {
    pub fn new(threshold: Duration) -> Self {
        Self {
            threshold,
            last_instant: Instant::now(),
            last_system: SystemTime::now(),
        }
    }

    /// Record the current time and return the detected sleep duration if a
    /// suspend/resume gap occurred since the previous poll.
    pub fn poll(&mut self) -> Option<Duration> {
        let now_instant = Instant::now();
        let now_system = SystemTime::now();
        let gap = detect_sleep_gap(
            self.last_instant,
            now_instant,
            self.last_system,
            now_system,
            self.threshold,
        );
        self.last_instant = now_instant;
        self.last_system = now_system;
        gap
    }

    /// Reset the baseline timestamps after a recovery or idle period.
    pub fn reset(&mut self) {
        self.last_instant = Instant::now();
        self.last_system = SystemTime::now();
    }
}

fn detect_sleep_gap(
    prev_instant: Instant,
    now_instant: Instant,
    prev_system: SystemTime,
    now_system: SystemTime,
    threshold: Duration,
) -> Option<Duration> {
    let monotonic_gap = now_instant.saturating_duration_since(prev_instant);
    if monotonic_gap >= threshold {
        return Some(monotonic_gap);
    }
    let wall_gap = now_system.duration_since(prev_system).unwrap_or_default();
    let suspend_delta = wall_gap.saturating_sub(monotonic_gap);
    if wall_gap >= threshold && suspend_delta >= threshold {
        return Some(suspend_delta);
    }
    None
}

/// OS-native system resume watcher.
///
/// On Windows, runs a hidden top-level window on a lightweight background thread
/// to receive `WM_POWERBROADCAST` (`PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`).
/// On other platforms, this is a zero-cost no-op and `SleepDetector` handles
/// suspend/resume detection.
pub struct ResumeWatcher {
    #[cfg(windows)]
    last_seen_generation: u64,
    #[cfg(windows)]
    hwnd: isize,
    #[cfg(windows)]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ResumeWatcher {
    pub fn start() -> Self {
        #[cfg(windows)]
        {
            win32::start_watcher()
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }

    /// Returns `true` once if the OS has reported a resume from sleep since the
    /// last call.
    pub fn take_resumed(&mut self) -> bool {
        #[cfg(windows)]
        {
            win32::take_resumed(&mut self.last_seen_generation)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

#[cfg(windows)]
impl Drop for ResumeWatcher {
    fn drop(&mut self) {
        win32::stop_watcher(self.hwnd, self.thread.take());
    }
}

#[cfg(windows)]
mod win32 {
    use std::sync::{
        Once,
        atomic::{AtomicU64, Ordering},
        mpsc,
    };
    use std::thread::{self, JoinHandle};

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
        PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW, PostQuitMessage,
        RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_POWERBROADCAST,
        WNDCLASSW, WS_OVERLAPPED,
    };
    use windows::core::w;

    use super::ResumeWatcher;

    static REGISTER_CLASS: Once = Once::new();
    static RESUME_GENERATION: AtomicU64 = AtomicU64::new(0);

    pub(super) fn start_watcher() -> ResumeWatcher {
        let initial_gen = RESUME_GENERATION.load(Ordering::Acquire);
        let (tx, rx) = mpsc::sync_channel::<isize>(1);
        let thread = thread::Builder::new()
            .name("joypair-power-watch".into())
            .spawn(move || run_message_loop(tx))
            .ok();

        let hwnd = if thread.is_some() {
            rx.recv().unwrap_or(0)
        } else {
            0
        };

        ResumeWatcher {
            last_seen_generation: initial_gen,
            hwnd,
            thread,
        }
    }

    pub(super) fn take_resumed(last_seen: &mut u64) -> bool {
        let current = RESUME_GENERATION.load(Ordering::Acquire);
        if current != *last_seen {
            *last_seen = current;
            true
        } else {
            false
        }
    }

    pub(super) fn stop_watcher(hwnd: isize, thread: Option<JoinHandle<()>>) {
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(handle) = thread {
            let _ = handle.join();
        }
    }

    fn run_message_loop(ready_tx: mpsc::SyncSender<isize>) {
        let class_name = w!("JoyPairPowerWatch");
        REGISTER_CLASS.call_once(|| unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: HINSTANCE::default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        // Must be a top-level window (parent = None, not HWND_MESSAGE) so
        // Windows delivers WM_POWERBROADCAST notifications to it.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                w!("JoyPair Power Watcher"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
        };

        let Ok(hwnd) = hwnd else {
            let _ = ready_tx.send(0);
            return;
        };

        let _ = ready_tx.send(hwnd.0 as isize);

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_POWERBROADCAST => {
                let event = wparam.0 as u32;
                if event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND {
                    RESUME_GENERATION.fetch_add(1, Ordering::Release);
                }
                LRESULT(1)
            }
            WM_CLOSE => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_tick_does_not_trigger_sleep_detection() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(25);
        let s0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let s1 = s0 + Duration::from_millis(25);
        assert_eq!(
            detect_sleep_gap(t0, t1, s0, s1, DEFAULT_SLEEP_GAP_THRESHOLD),
            None
        );
    }

    #[test]
    fn monotonic_jump_detects_windows_sleep_or_modern_standby() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(45);
        let s0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let s1 = s0 + Duration::from_secs(45);
        assert_eq!(
            detect_sleep_gap(t0, t1, s0, s1, DEFAULT_SLEEP_GAP_THRESHOLD),
            Some(Duration::from_secs(45))
        );
    }

    #[test]
    fn wall_clock_jump_with_paused_monotonic_detects_linux_suspend() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(15);
        let s0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let s1 = s0 + Duration::from_secs(120);
        let gap = detect_sleep_gap(t0, t1, s0, s1, DEFAULT_SLEEP_GAP_THRESHOLD);
        assert_eq!(gap, Some(Duration::from_secs(120) - Duration::from_millis(15)));
    }

    #[test]
    fn backward_wall_clock_step_is_ignored() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(20);
        let s0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let s1 = s0 - Duration::from_secs(300);
        assert_eq!(
            detect_sleep_gap(t0, t1, s0, s1, DEFAULT_SLEEP_GAP_THRESHOLD),
            None
        );
    }

    #[test]
    fn jitter_below_threshold_is_ignored() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(9);
        let s0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let s1 = s0 + Duration::from_secs(9);
        assert_eq!(
            detect_sleep_gap(t0, t1, s0, s1, DEFAULT_SLEEP_GAP_THRESHOLD),
            None
        );
    }

    #[test]
    fn resume_watcher_starts_and_stops_cleanly() {
        let mut watcher = ResumeWatcher::start();
        assert!(!watcher.take_resumed());
        drop(watcher);
    }
}
