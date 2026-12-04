#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    if let Some(code) = joypair::direct_hci::driver_winusb::maybe_handle_internal_cli_args() {
        std::process::exit(code);
    }

    let start_minimized = std::env::args().any(|arg| arg == "--minimized");

    #[cfg(windows)]
    let _single_instance_guard = match acquire_single_instance_mutex() {
        Some(guard) => guard,
        None => {
            if !start_minimized {
                focus_existing_joypair_window();
            }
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
