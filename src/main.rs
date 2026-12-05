#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    if let Some(code) = joypair::updater::handle_helper(acquire_single_instance_mutex) {
        std::process::exit(code);
    }

    #[cfg(windows)]
    if let Some(code) = joypair::direct_hci::driver_winusb::maybe_handle_internal_cli_args() {
        std::process::exit(code);
    }
    #[cfg(target_os = "linux")]
    if let Some(code) = joypair::direct_hci::transport_linux::maybe_handle_internal_cli_args() {
        std::process::exit(code);
    }

    let start_minimized = std::env::args().any(|arg| arg == "--minimized");
    #[cfg(target_os = "linux")]
    let is_relaunch = std::env::args().any(|arg| arg == "--relaunch");

    #[cfg(windows)]
    let update_relaunch = std::env::args_os().any(|arg| arg == joypair::updater::RELAUNCH_ARG);

    #[cfg(windows)]
    let _single_instance_guard = match acquire_windows_instance(update_relaunch) {
        Some(guard) => guard,
        None => {
            if !start_minimized {
                focus_existing_joypair_window();
            }
            return;
        }
    };

    #[cfg(windows)]
    if update_relaunch {
        joypair::updater::cleanup_after_restart();
    }

    #[cfg(target_os = "linux")]
    let _single_instance_guard = match acquire_linux_single_instance_lock(is_relaunch) {
        Some(guard) => guard,
        None => {
            eprintln!("JoyPair is already running.");
            return;
        }
    };

    let logging = joypair::diagnostics::init();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), start_minimized, "Starting JoyPair");
    if let Err(error) = joypair::ui::run_with_options(start_minimized) {
        tracing::error!(%error, "Could not open the pairing window");
        let message = format!(
            "JoyPair couldn't open its window.\n\n{error}\n\nDiagnostic log: {}",
            logging
                .path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "unavailable".into())
        );
        #[cfg(windows)]
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
            let _ = MessageBoxW(
                None,
                &windows::core::HSTRING::from(&message),
                windows::core::w!("JoyPair startup error"),
                MB_OK | MB_ICONERROR,
            );
        }
        #[cfg(not(windows))]
        eprintln!("{message}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn acquire_windows_instance(wait_for_previous: bool) -> Option<SingleInstanceGuard> {
    let attempts = if wait_for_previous { 60 } else { 1 };
    for attempt in 0..attempts {
        if let Some(guard) = acquire_single_instance_mutex() {
            return Some(guard);
        }
        if attempt + 1 < attempts {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    None
}

#[cfg(windows)]
fn acquire_single_instance_mutex() -> Option<SingleInstanceGuard> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;

    unsafe {
        let Ok(handle) = CreateMutexW(None, false, windows::core::w!("Local\\JoyPairSingleInstance"))
        else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

#[cfg(windows)]
fn focus_existing_joypair_window() {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, windows::core::w!("JoyPair")) {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(target_os = "linux")]
struct LinuxInstanceGuard(#[allow(dead_code)] std::fs::File);

#[cfg(target_os = "linux")]
fn acquire_linux_single_instance_lock(wait_for_previous: bool) -> Option<LinuxInstanceGuard> {
    use std::{fs::OpenOptions, os::fd::AsRawFd, path::PathBuf, time::Duration};

    let lock_path = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("joypair-{}.lock", unsafe { libc::getuid() }));

    let Ok(file) = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
    else {
        // Don't block startup if the runtime dir isn't writable.
        return Some(LinuxInstanceGuard(
            OpenOptions::new().read(true).open("/dev/null").ok()?,
        ));
    };

    let attempts = if wait_for_previous { 60 } else { 1 };
    for attempt in 0..attempts {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Some(LinuxInstanceGuard(file));
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    None
}
