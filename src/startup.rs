//! OS login auto-start registration (zero admin rights required).
//!
//! - Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\JoyPair`
//! - Linux: `$XDG_CONFIG_HOME/autostart/joypair.desktop`

/// Register or unregister JoyPair to start automatically at user login
/// (launched with `--minimized` so it runs quietly in the tray).
pub fn set_start_with_os(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        set_windows_run_key(enabled)
    }
    #[cfg(target_os = "linux")]
    {
        set_linux_autostart(enabled)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = enabled;
        Err("Start at login is supported on Windows and Linux.".into())
    }
}

/// Check whether JoyPair is currently registered to start at user login.
pub fn is_start_with_os_enabled() -> bool {
    #[cfg(windows)]
    {
        is_windows_run_key_present()
    }
    #[cfg(target_os = "linux")]
    {
        linux_autostart_path().is_some_and(|p| p.exists())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

#[cfg(windows)]
fn set_windows_run_key(enabled: bool) -> Result<(), String> {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
    use windows::{
        Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
            RegOpenKeyExW, RegSetValueExW,
        },
        core::PCWSTR,
    };

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "JoyPair";

    let subkey_w: Vec<u16> = OsStr::new(RUN_SUBKEY)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let name_w: Vec<u16> = OsStr::new(VALUE_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Err(format!("Couldn't open Windows Run registry key: {status:?}"));
        }

        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Couldn't locate JoyPair executable: {e}"))?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let bytes: Vec<u8> = OsStr::new(&cmd)
                .encode_wide()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect();
            let set = RegSetValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                Some(0),
                REG_SZ,
                Some(&bytes),
            );
            if set.is_err() {
                Err(format!("Couldn't write Windows Run registry value: {set:?}"))
            } else {
                Ok(())
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

#[cfg(windows)]
fn is_windows_run_key_present() -> bool {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt};
    use windows::{
        Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
            RegQueryValueExW,
        },
        core::PCWSTR,
    };

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "JoyPair";

    let subkey_w: Vec<u16> = OsStr::new(RUN_SUBKEY)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let name_w: Vec<u16> = OsStr::new(VALUE_NAME)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut ty = REG_VALUE_TYPE(0);
        let mut len = 0u32;
        let present = RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut len),
        )
        .is_ok()
            && len >= 2;
        let _ = RegCloseKey(hkey);
        present
    }
}

#[cfg(target_os = "linux")]
fn linux_autostart_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("joypair.desktop"))
}

#[cfg(target_os = "linux")]
fn set_linux_autostart(enabled: bool) -> Result<(), String> {
    let path = linux_autostart_path().ok_or("Could not determine XDG autostart directory.")?;
    if !enabled {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Couldn't create autostart folder: {e}"))?;
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("Couldn't locate JoyPair executable: {e}"))?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=JoyPair\nExec=\"{}\" --minimized\nX-GNOME-Autostart-enabled=true\n",
        exe.display()
    );
    std::fs::write(&path, entry).map_err(|e| format!("Couldn't write autostart entry: {e}"))
}
