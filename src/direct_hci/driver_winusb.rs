//! Non-destructive Windows inbox `WinUSB.sys` bind and restore helper.
//!
//! Uses Microsoft's inbox-signed `%SystemRoot%\INF\winusb.inf` (`USB\MS_COMP_WINUSB`)
//! via Win32 `SetupDi` + `DiInstallDevice`:
//! - Never deletes the OEM Bluetooth driver package from Windows DriverStore.
//! - Never requires Zadig, unsigned generated INFs, test-signing, or paid certs.
//! - Saves the device's original service and `LowerFilters` (e.g. `RtkBtFilter`)
//!   before switching, clears `LowerFilters` so OEM Bluetooth filters don't sit
//!   below `WinUSB.sys`, and restores the OEM driver cleanly via PnP.
//! - If JoyPair is running unprivileged, spawns an elevated one-shot helper via
//!   `ShellExecuteExW("runas")` so only the 2-second driver switch requests UAC.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            DI_ENUMSINGLEINF, DI_FLAGSEX_ALLOWEXCLUDEDDRVS, DICS_FLAG_GLOBAL, DICS_PROPCHANGE,
            DIF_PROPERTYCHANGE, DIINSTALLDEVICE_FLAGS, DIREG_DEV, DiInstallDevice, HDEVINFO,
            SP_CLASSINSTALL_HEADER, SP_DEVINFO_DATA, SP_DEVINSTALL_PARAMS_W, SP_DRVINFO_DATA_V2_W,
            SP_DRVINFO_DETAIL_DATA_W, SP_PROPCHANGE_PARAMS, SPDIT_CLASSDRIVER, SPDRP_CLASSGUID,
            SPDRP_LOWERFILTERS, SPDRP_SERVICE, SetupDiBuildDriverInfoList,
            SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiDestroyDeviceInfoList,
            SetupDiEnumDriverInfoW, SetupDiGetDeviceInstallParamsW,
            SetupDiGetDeviceRegistryPropertyW, SetupDiGetDriverInfoDetailW,
            SetupDiOpenDevRegKey, SetupDiOpenDeviceInfoW, SetupDiSetClassInstallParamsW,
            SetupDiSetDeviceInstallParamsW, SetupDiSetDeviceRegistryPropertyW,
            SetupDiSetSelectedDriverW,
        },
        Foundation::{CloseHandle, GetLastError, HANDLE, WAIT_OBJECT_0},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{
            Registry::{
                KEY_READ, KEY_WRITE, REG_MULTI_SZ, REG_VALUE_TYPE, RegCloseKey, RegQueryValueExW,
                RegSetValueExW,
            },
            Threading::{
                GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
            },
        },
        UI::{
            Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
            WindowsAndMessaging::SW_HIDE,
        },
    },
    core::{BOOL, PCWSTR},
};

use crate::config::data_dir;

/// Internal CLI flag used when JoyPair self-elevates a one-shot driver switch.
pub const INTERNAL_DRIVER_OP_FLAG: &str = "--direct-driver-op";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverOp {
    BindWinUsb,
    RestoreWindowsBluetooth,
}

impl DriverOp {
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::BindWinUsb => "bind",
            Self::RestoreWindowsBluetooth => "restore",
        }
    }

    pub fn parse_arg(s: &str) -> Option<Self> {
        match s {
            "bind" => Some(Self::BindWinUsb),
            "restore" => Some(Self::RestoreWindowsBluetooth),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverOpResult {
    pub message: String,
    pub reboot_required: bool,
}

/// Standard Windows `USBDevice` setup class GUID used by inbox `winusb.inf`.
const USBDEVICE_CLASS_GUID_STR: &str = "{88BAE032-5A81-49F0-BC3D-A4FF138216D6}";

/// Dedicated WinUSB user-mode device interface GUID written to `DeviceInterfaceGUIDs`
/// if a device bound to inbox `winusb.inf` does not already have one.
const JOYPAIR_WINUSB_INTERFACE_GUID_STR: &str = "{7C8D5B3E-4A2F-49C1-9E6A-1B3D5F7A9C2E}";

/// Returns true if JoyPair has previously saved a non-destructive OEM driver
/// backup for this PnP instance ID.
pub fn has_backup_for(instance_id: &str) -> bool {
    load_backup(instance_id).is_some()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BackupRecord {
    service: String,
    lower_filters: Vec<String>,
    class_guid: String,
}

/// Check if the current process is already running with Administrator elevation.
pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// Execute a bind or restore operation. Runs directly in-process if already
/// elevated, otherwise requests a one-shot UAC elevation via `ShellExecuteExW`.
pub fn run_driver_op(op: DriverOp, instance_id: &str) -> Result<DriverOpResult, String> {
    if is_elevated() {
        execute_driver_op_elevated(op, instance_id)
    } else {
        run_driver_op_via_uac(op, instance_id)
    }
}

/// Handle `joypair.exe --direct-driver-op <bind|restore> <instance_id> <result_file>`
/// before starting the GPUI event loop. Returns `Some(exit_code)` if handled.
pub fn maybe_handle_internal_cli_args() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 || args[1] != INTERNAL_DRIVER_OP_FLAG {
        return None;
    }
    let op = match DriverOp::parse_arg(&args[2]) {
        Some(op) => op,
        None => {
            let _ = fs::write(&args[4], format!("ERR\nUnknown driver operation: {}", args[2]));
            return Some(2);
        }
    };
    let instance_id = &args[3];
    let result_path = Path::new(&args[4]);
    match execute_driver_op_elevated(op, instance_id) {
        Ok(res) => {
            let reboot = if res.reboot_required { "1" } else { "0" };
            let _ = fs::write(result_path, format!("OK\n{reboot}\n{}", res.message));
            Some(0)
        }
        Err(err) => {
            let _ = fs::write(result_path, format!("ERR\n{err}"));
            Some(1)
        }
    }
}

fn run_driver_op_via_uac(op: DriverOp, instance_id: &str) -> Result<DriverOpResult, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Couldn't locate JoyPair executable for elevation: {e}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let result_path = std::env::temp_dir().join(format!(
        "joypair-driver-op-{}-{stamp}.txt",
        std::process::id()
    ));

    let params = format!(
        "{INTERNAL_DRIVER_OP_FLAG} {} \"{}\" \"{}\"",
        op.as_arg(),
        instance_id.replace('"', ""),
        result_path.display()
    );

    let verb_w = to_wide("runas");
    let file_w = to_wide(&exe.to_string_lossy());
    let params_w = to_wide(&params);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    unsafe {
        if let Err(err) = ShellExecuteExW(&mut sei) {
            return Err(format!(
                "Administrator permission is required to switch the USB driver (UAC cancelled or failed: {err})."
            ));
        }
        let process = sei.hProcess;
        if !process.is_invalid() {
            let wait = WaitForSingleObject(process, 45_000);
            let mut exit_code = 1u32;
            let _ = GetExitCodeProcess(process, &mut exit_code);
            let _ = CloseHandle(process);
            if wait != WAIT_OBJECT_0 {
                let _ = fs::remove_file(&result_path);
                return Err("Timed out waiting for the elevated driver operation.".into());
            }
            let content = fs::read_to_string(&result_path).ok();
            let _ = fs::remove_file(&result_path);
            if let Some(text) = content {
                let mut lines = text.lines();
                match lines.next() {
                    Some("OK") => {
                        let reboot_required = lines.next() == Some("1");
                        let message = lines.collect::<Vec<_>>().join("\n");
                        return Ok(DriverOpResult {
                            message,
                            reboot_required,
                        });
                    }
                    Some("ERR") => {
                        let message = lines.collect::<Vec<_>>().join("\n");
                        return Err(message);
                    }
                    _ => {}
                }
            }
            if exit_code != 0 {
                return Err(format!(
                    "Elevated driver operation exited with code {exit_code}."
                ));
            }
        }
    }

    Ok(DriverOpResult {
        message: "Driver operation completed.".into(),
        reboot_required: false,
    })
}

/// Perform the actual `SetupDi` + `DiInstallDevice` operation (must be elevated).
pub fn execute_driver_op_elevated(
    op: DriverOp,
    instance_id: &str,
) -> Result<DriverOpResult, String> {
    if !is_elevated() {
        return Err("Administrator privileges are required to change USB drivers.".into());
    }
    match op {
        DriverOp::BindWinUsb => bind_winusb_elevated(instance_id),
        DriverOp::RestoreWindowsBluetooth => restore_bluetooth_elevated(instance_id),
    }
}

fn bind_winusb_elevated(instance_id: &str) -> Result<DriverOpResult, String> {
    let winusb_inf = winusb_inf_path()?;

    // 1. Inspect current OEM state and save rollback backup before modifying anything.
    let (original_service, original_lower_filters, original_class_guid) = {
        let (dev_info, dev_data) = open_device_instance(instance_id)?;
        let service =
            unsafe { get_reg_string(dev_info, &dev_data, SPDRP_SERVICE) }.unwrap_or_default();
        let filters = unsafe { get_reg_multi_sz(dev_info, &dev_data, SPDRP_LOWERFILTERS) };
        let class_guid =
            unsafe { get_reg_string(dev_info, &dev_data, SPDRP_CLASSGUID) }.unwrap_or_default();
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }
        (service, filters, class_guid)
    };

    if original_service.eq_ignore_ascii_case("WinUSB") {
        return Ok(DriverOpResult {
            message: format!("{instance_id} is already bound to WinUSB."),
            reboot_required: false,
        });
    }

    let backup = BackupRecord {
        service: original_service.clone(),
        lower_filters: original_lower_filters.clone(),
        class_guid: original_class_guid.clone(),
    };
    let existing_has_bt_class = load_backup(instance_id)
        .is_some_and(|b| !b.class_guid.is_empty() && !b.class_guid.eq_ignore_ascii_case(USBDEVICE_CLASS_GUID_STR));
    if !existing_has_bt_class || !original_class_guid.eq_ignore_ascii_case(USBDEVICE_CLASS_GUID_STR)
    {
        save_backup(instance_id, &backup)?;
    }

    // Stop Bluetooth helper services (RtkBtManServ, bthserv) and disable the
    // device node first so BTHUSB.sys unloads cleanly instead of hanging
    // DiInstallDevice on "Reset Device: Resetting device configuration".
    stop_vendor_bt_services();
    if !run_hidden_with_timeout(
        "pnputil.exe",
        &["/disable-device", instance_id],
        Duration::from_secs(8),
    ) {
        start_vendor_bt_services();
        return Err(
            "Windows couldn't unload the current Bluetooth driver on this adapter within 8 seconds \
             (the adapter may be unresponsive or held open by Windows). Unplug and replug a USB \
             dongle — or fully shut down and power back on for an internal M.2 adapter — then try again."
                .into(),
        );
    }
    std::thread::sleep(Duration::from_millis(300));

    // 2. Switch the device's setup class to USBDevice ({88BAE032-...}) and clear
    //    OEM Bluetooth LowerFilters (e.g. RtkBtFilter) so SetupAPI accepts inbox
    //    winusb.inf in the device's own SPDIT_CLASSDRIVER list and no Bluetooth
    //    filter remains stacked underneath WinUSB.sys.
    {
        let (dev_info, mut dev_data) = open_device_instance(instance_id)?;
        let guid_bytes = encode_sz(USBDEVICE_CLASS_GUID_STR);
        let set_class_res = unsafe {
            SetupDiSetDeviceRegistryPropertyW(
                dev_info,
                &mut dev_data,
                SPDRP_CLASSGUID,
                Some(&guid_bytes),
            )
        };
        if !original_lower_filters.is_empty() {
            unsafe {
                let _ = SetupDiSetDeviceRegistryPropertyW(
                    dev_info,
                    &mut dev_data,
                    SPDRP_LOWERFILTERS,
                    None,
                );
            }
        }
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }
        if let Err(e) = set_class_res {
            rollback_device_properties(instance_id, &backup);
            return Err(format!("Couldn't switch device setup class to USBDevice: {e}"));
        }
    }

    // 3. Re-open the device (now in USBDevice class), build winusb.inf's class
    //    driver list directly on dev_data, select USB\MS_COMP_WINUSB, and install.
    let (dev_info, mut dev_data) = match open_device_instance(instance_id) {
        Ok(pair) => pair,
        Err(e) => {
            rollback_device_properties(instance_id, &backup);
            return Err(e);
        }
    };

    let res = (|| -> Result<DriverOpResult, String> {
        let mut drv_info = build_and_find_winusb(dev_info, Some(&mut dev_data), &winusb_inf)?;
        unsafe {
            SetupDiSetSelectedDriverW(dev_info, Some(&mut dev_data), Some(&mut drv_info))
                .map_err(|e| format!("SetupDiSetSelectedDriverW(winusb.inf) failed: {e}"))?;
        }

        let mut need_reboot = BOOL(0);
        unsafe {
            DiInstallDevice(
                None,
                dev_info,
                &dev_data,
                Some(&drv_info),
                DIINSTALLDEVICE_FLAGS(0),
                Some(&mut need_reboot),
            )
            .map_err(|e| format!("DiInstallDevice(winusb.inf) failed: {e}"))?;
        }

        let after_service =
            unsafe { get_reg_string(dev_info, &dev_data, SPDRP_SERVICE) }.unwrap_or_default();
        if !after_service.eq_ignore_ascii_case("WinUSB") {
            return Err(format!(
                "WinUSB installation completed, but device service is '{after_service}' instead of WinUSB."
            ));
        }

        // Inbox winusb.inf does not add DeviceInterfaceGUIDs by itself; ensure
        // the hardware key has one, then enable the device node so WinUSB.sys
        // starts cleanly and publishes the user-mode interface immediately.
        let _ = ensure_winusb_interface_guid(dev_info, &dev_data);
        let _ = Command::new("pnputil.exe")
            .args(["/enable-device", instance_id])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        restart_device_node(dev_info, &mut dev_data);

        // If this was a secondary dongle, trigger a PnP rescan and start vendor
        // Bluetooth helper services so the user's built-in Windows Bluetooth
        // radio comes back online automatically.
        let _ = Command::new("pnputil.exe")
            .args(["/scan-devices"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        start_vendor_bt_services();

        let reboot_required = need_reboot.as_bool();
        let message = if reboot_required {
            format!(
                "Bound {instance_id} to inbox WinUSB.sys (reboot recommended before opening Direct HCI)."
            )
        } else {
            format!("Bound {instance_id} to inbox WinUSB.sys. OEM Bluetooth driver kept intact in DriverStore.")
        };
        Ok(DriverOpResult {
            message,
            reboot_required,
        })
    })();

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    if res.is_err() {
        rollback_device_properties(instance_id, &backup);
    }
    res
}

fn ensure_winusb_interface_guid(dev_info: HDEVINFO, dev_data: &SP_DEVINFO_DATA) -> bool {
    let Ok(hkey) = (unsafe {
        SetupDiOpenDevRegKey(
            dev_info,
            dev_data,
            DICS_FLAG_GLOBAL.0,
            0,
            DIREG_DEV,
            (KEY_READ | KEY_WRITE).0,
        )
    }) else {
        return false;
    };

    let name_w = to_wide("DeviceInterfaceGUIDs");
    let mut ty = REG_VALUE_TYPE(0);
    let mut len = 0u32;
    let exists = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut len),
        )
        .is_ok()
            && len >= 4
    };

    let wrote = if exists {
        false
    } else {
        let bytes = encode_multi_sz(&[JOYPAIR_WINUSB_INTERFACE_GUID_STR.to_string()]);
        unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(name_w.as_ptr()),
                Some(0),
                REG_MULTI_SZ,
                Some(&bytes),
            )
            .is_ok()
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    wrote
}

fn restart_device_node(dev_info: HDEVINFO, dev_data: &mut SP_DEVINFO_DATA) {
    let params = SP_PROPCHANGE_PARAMS {
        ClassInstallHeader: SP_CLASSINSTALL_HEADER {
            cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
            InstallFunction: DIF_PROPERTYCHANGE,
        },
        StateChange: DICS_PROPCHANGE,
        Scope: DICS_FLAG_GLOBAL,
        HwProfile: 0,
    };
    unsafe {
        if SetupDiSetClassInstallParamsW(
            dev_info,
            Some(dev_data),
            Some(&params.ClassInstallHeader),
            std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32,
        )
        .is_ok()
        {
            let _ = SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, dev_info, Some(dev_data));
        }
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Spawn a hidden child process and wait up to `timeout`. Kills the child and
/// returns `false` if it hangs (e.g. a wedged Bluetooth USB PDO blocking PnP).
fn run_hidden_with_timeout(program: &str, args: &[&str], timeout: Duration) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                return false;
            }
        }
    }
}

fn stop_vendor_bt_services() {
    for svc in ["RtkBtManServ", "bthserv"] {
        let _ = Command::new("sc.exe")
            .args(["stop", svc])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    std::thread::sleep(Duration::from_millis(400));
}

fn start_vendor_bt_services() {
    for svc in ["bthserv", "RtkBtManServ"] {
        let _ = Command::new("sc.exe")
            .args(["start", svc])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

fn rollback_device_properties(instance_id: &str, backup: &BackupRecord) {
    let Ok((dev_info, mut dev_data)) = open_device_instance(instance_id) else {
        return;
    };
    if !backup.class_guid.is_empty() {
        let bytes = encode_sz(&backup.class_guid);
        unsafe {
            let _ = SetupDiSetDeviceRegistryPropertyW(
                dev_info,
                &mut dev_data,
                SPDRP_CLASSGUID,
                Some(&bytes),
            );
        }
    }
    if !backup.lower_filters.is_empty() {
        let bytes = encode_multi_sz(&backup.lower_filters);
        unsafe {
            let _ = SetupDiSetDeviceRegistryPropertyW(
                dev_info,
                &mut dev_data,
                SPDRP_LOWERFILTERS,
                Some(&bytes),
            );
        }
    }
    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    let _ = Command::new("pnputil.exe")
        .args(["/enable-device", instance_id])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    start_vendor_bt_services();
}

fn restore_bluetooth_elevated(instance_id: &str) -> Result<DriverOpResult, String> {
    let backup = load_backup(instance_id);
    if let Some(record) = &backup
        && !record.class_guid.is_empty()
    {
        // Restore original setup class (e.g. Bluetooth) before asking PnP to pick
        // the best compatible OEM driver from DriverStore.
        if let Ok((dev_info, mut dev_data)) = open_device_instance(instance_id) {
            let bytes = encode_sz(&record.class_guid);
            unsafe {
                let _ = SetupDiSetDeviceRegistryPropertyW(
                    dev_info,
                    &mut dev_data,
                    SPDRP_CLASSGUID,
                    Some(&bytes),
                );
                let _ = SetupDiDestroyDeviceInfoList(dev_info);
            }
        }
    }

    let (dev_info, mut dev_data) = open_device_instance(instance_id)?;

    let res = (|| -> Result<DriverOpResult, String> {
        // Passing DriverInfoData = None tells Windows PnP to reinstall the
        // highest-ranked matching driver from DriverStore (the original OEM
        // Bluetooth driver, which we never deleted).
        let mut need_reboot = BOOL(0);
        unsafe {
            DiInstallDevice(
                None,
                dev_info,
                &dev_data,
                None,
                DIINSTALLDEVICE_FLAGS(0),
                Some(&mut need_reboot),
            )
            .map_err(|e| format!("DiInstallDevice(restore OEM Bluetooth) failed: {e}"))?;
        }

        // If the OEM INF didn't repopulate LowerFilters, restore the saved list.
        if let Some(record) = &backup
            && !record.lower_filters.is_empty()
        {
            let current_filters =
                unsafe { get_reg_multi_sz(dev_info, &dev_data, SPDRP_LOWERFILTERS) };
            if current_filters.is_empty() {
                let bytes = encode_multi_sz(&record.lower_filters);
                unsafe {
                    let _ = SetupDiSetDeviceRegistryPropertyW(
                        dev_info,
                        &mut dev_data,
                        SPDRP_LOWERFILTERS,
                        Some(&bytes),
                    );
                }
            }
        }

        let after_service =
            unsafe { get_reg_string(dev_info, &dev_data, SPDRP_SERVICE) }.unwrap_or_default();
        if after_service.eq_ignore_ascii_case("WinUSB") {
            return Err(format!(
                "Restore did not replace WinUSB on {instance_id}. Open Device Manager -> Update Driver -> Search automatically."
            ));
        }

        let reboot_required = need_reboot.as_bool();
        if !reboot_required {
            start_vendor_bt_services();
        }
        let message = if reboot_required {
            format!(
                "Restored Windows Bluetooth ({after_service}) on {instance_id}. A reboot is recommended."
            )
        } else {
            format!("Restored Windows Bluetooth ({after_service}) on {instance_id}.")
        };
        Ok(DriverOpResult {
            message,
            reboot_required,
        })
    })();

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    res
}

fn open_device_instance(instance_id: &str) -> Result<(HDEVINFO, SP_DEVINFO_DATA), String> {
    unsafe {
        let dev_info = SetupDiCreateDeviceInfoList(None, None)
            .map_err(|e| format!("SetupDiCreateDeviceInfoList failed: {e}"))?;
        let mut dev_data = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let id_w = to_wide(instance_id);
        if let Err(e) = SetupDiOpenDeviceInfoW(
            dev_info,
            PCWSTR(id_w.as_ptr()),
            None,
            0,
            Some(&mut dev_data),
        ) {
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
            return Err(format!(
                "Couldn't open PnP device instance '{instance_id}': {e}"
            ));
        }
        Ok((dev_info, dev_data))
    }
}

fn build_and_find_winusb(
    dev_info: HDEVINFO,
    mut dev_data: Option<&mut SP_DEVINFO_DATA>,
    inf_path: &Path,
) -> Result<SP_DRVINFO_DATA_V2_W, String> {
    let inf_str = inf_path.to_string_lossy();
    let inf_w = to_wide(&inf_str);
    unsafe {
        let mut params = SP_DEVINSTALL_PARAMS_W {
            cbSize: std::mem::size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
            ..Default::default()
        };
        SetupDiGetDeviceInstallParamsW(
            dev_info,
            dev_data.as_deref().map(|d| d as *const SP_DEVINFO_DATA),
            &mut params,
        )
        .map_err(|e| format!("SetupDiGetDeviceInstallParamsW failed: {e}"))?;

        params.Flags |= DI_ENUMSINGLEINF;
        params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
        params.DriverPath.fill(0);
        let copy_len = inf_w.len().min(params.DriverPath.len());
        params.DriverPath[..copy_len].copy_from_slice(&inf_w[..copy_len]);

        SetupDiSetDeviceInstallParamsW(
            dev_info,
            dev_data.as_deref().map(|d| d as *const SP_DEVINFO_DATA),
            &params,
        )
        .map_err(|e| format!("SetupDiSetDeviceInstallParamsW failed: {e}"))?;

        SetupDiBuildDriverInfoList(
            dev_info,
            dev_data.as_deref_mut().map(|d| d as *mut SP_DEVINFO_DATA),
            SPDIT_CLASSDRIVER,
        )
        .map_err(|e| format!("SetupDiBuildDriverInfoList(winusb.inf) failed: {e}"))?;

        let mut index = 0u32;
        let mut fallback = None;
        loop {
            let mut drv = SP_DRVINFO_DATA_V2_W {
                cbSize: std::mem::size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDriverInfoW(
                dev_info,
                dev_data.as_deref().map(|d| d as *const SP_DEVINFO_DATA),
                SPDIT_CLASSDRIVER,
                index,
                &mut drv,
            )
            .is_err()
            {
                break;
            }
            index += 1;

            let hw_id = get_driver_hardware_id(
                dev_info,
                dev_data.as_deref(),
                &drv,
            )
            .unwrap_or_default();
            if hw_id.eq_ignore_ascii_case("USB\\MS_COMP_WINUSB") {
                return Ok(drv);
            }
            let desc = wide_slice_to_string(&drv.Description);
            if desc.eq_ignore_ascii_case("WinUsb Device") && fallback.is_none() {
                fallback = Some(drv);
            }
        }

        fallback.ok_or_else(|| {
            let err = GetLastError();
            format!(
                "Could not find the generic WinUsb Device driver inside {} (last error {:?}).",
                inf_path.display(),
                err
            )
        })
    }
}

unsafe fn get_driver_hardware_id(
    dev_info: HDEVINFO,
    dev_data: Option<&SP_DEVINFO_DATA>,
    drv: &SP_DRVINFO_DATA_V2_W,
) -> Option<String> {
    let mut required = 0u32;
    let _ = unsafe {
        SetupDiGetDriverInfoDetailW(
            dev_info,
            dev_data.map(|d| d as *const SP_DEVINFO_DATA),
            drv,
            None,
            0,
            Some(&mut required),
        )
    };
    let size = required.max(std::mem::size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32) as usize;
    let mut buf = vec![0u8; size];
    let detail = buf.as_mut_ptr() as *mut SP_DRVINFO_DETAIL_DATA_W;
    unsafe {
        (*detail).cbSize = std::mem::size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
        if SetupDiGetDriverInfoDetailW(
            dev_info,
            dev_data.map(|d| d as *const SP_DEVINFO_DATA),
            drv,
            Some(detail),
            size as u32,
            None,
        )
        .is_err()
        {
            // ERROR_INSUFFICIENT_BUFFER still fills HardwareID up to CompatIDsOffset.
        }
        let hw_ptr = (*detail).HardwareID.as_ptr();
        let mut len = 0usize;
        let max_chars = (size - (hw_ptr as usize - detail as usize)) / 2;
        while len < max_chars && *hw_ptr.add(len) != 0 {
            len += 1;
        }
        if len == 0 {
            None
        } else {
            Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                hw_ptr, len,
            )))
        }
    }
}

fn winusb_inf_path() -> Result<PathBuf, String> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let path = root.join("INF").join("winusb.inf");
    if !path.exists() {
        return Err(format!(
            "Microsoft inbox winusb.inf was not found at {}.",
            path.display()
        ));
    }
    Ok(path)
}

fn backup_file_path() -> PathBuf {
    data_dir().join("direct-hci").join("driver-backups.ini")
}

fn save_backup(instance_id: &str, record: &BackupRecord) -> Result<(), String> {
    let path = backup_file_path();
    let mut map = read_backups(&path);
    let key = instance_id.to_ascii_uppercase();
    // Preserve an earlier backup's LowerFilters if a retry sees them already cleared.
    let mut merged = record.clone();
    if let Some(existing) = map.get(&key) {
        if merged.lower_filters.is_empty() && !existing.lower_filters.is_empty() {
            merged.lower_filters = existing.lower_filters.clone();
        }
        if merged.class_guid.is_empty() && !existing.class_guid.is_empty() {
            merged.class_guid = existing.class_guid.clone();
        }
    }
    map.insert(key, merged);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Couldn't create Direct HCI backup folder: {e}"))?;
    }
    let mut out = String::from("# JoyPair Direct HCI non-destructive driver backup\n");
    for (id, rec) in map {
        out.push_str(&format!(
            "{id}|{}|{}|{}\n",
            rec.service,
            rec.lower_filters.join(","),
            rec.class_guid
        ));
    }
    fs::write(&path, out).map_err(|e| format!("Couldn't write driver backup: {e}"))
}

fn load_backup(instance_id: &str) -> Option<BackupRecord> {
    let map = read_backups(&backup_file_path());
    map.get(&instance_id.to_ascii_uppercase()).cloned()
}

fn read_backups(path: &Path) -> BTreeMap<String, BackupRecord> {
    let mut map = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(4, '|');
        let (Some(id), Some(service), Some(filters)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let class_guid = parts.next().unwrap_or_default().trim().to_string();
        let lower_filters = filters
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        map.insert(
            id.to_ascii_uppercase(),
            BackupRecord {
                service: service.to_string(),
                lower_filters,
                class_guid,
            },
        );
    }
    map
}

unsafe fn get_reg_string(
    dev_info: HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
    prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> Option<String> {
    let mut required = 0u32;
    let _ = unsafe {
        SetupDiGetDeviceRegistryPropertyW(dev_info, dev_data, prop, None, None, Some(&mut required))
    };
    if required < 2 {
        return None;
    }
    let mut buf = vec![0u8; required as usize];
    unsafe {
        if SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            prop,
            None,
            Some(&mut buf),
            None,
        )
        .is_err()
        {
            return None;
        }
    }
    let wide: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .collect();
    if wide.is_empty() {
        None
    } else {
        Some(String::from_utf16_lossy(&wide))
    }
}

unsafe fn get_reg_multi_sz(
    dev_info: HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
    prop: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> Vec<String> {
    let mut required = 0u32;
    let _ = unsafe {
        SetupDiGetDeviceRegistryPropertyW(dev_info, dev_data, prop, None, None, Some(&mut required))
    };
    if required < 2 {
        return Vec::new();
    }
    let mut buf = vec![0u8; required as usize];
    unsafe {
        if SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            prop,
            None,
            Some(&mut buf),
            None,
        )
        .is_err()
        {
            return Vec::new();
        }
    }
    let wide: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    wide.split(|&w| w == 0)
        .filter(|slice| !slice.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

fn encode_sz(value: &str) -> Vec<u8> {
    to_wide(value)
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn encode_multi_sz(values: &[String]) -> Vec<u8> {
    let mut wide: Vec<u16> = Vec::new();
    for val in values {
        wide.extend(OsStr::new(val).encode_wide());
        wide.push(0);
    }
    wide.push(0);
    wide.into_iter().flat_map(u16::to_le_bytes).collect()
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn wide_slice_to_string(slice: &[u16]) -> String {
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_sz_encoding_terminates_with_double_nul() {
        let bytes = encode_multi_sz(&["RtkBtFilter".into()]);
        assert!(bytes.ends_with(&[0, 0, 0, 0]));
    }

    #[test]
    fn backup_round_trips() {
        let path = std::env::temp_dir().join(format!(
            "joypair-drv-backup-{}.ini",
            std::process::id()
        ));
        let mut map = BTreeMap::new();
        map.insert(
            "USB\\VID_0BDA&PID_B850\\00E04C000001".to_string(),
            BackupRecord {
                service: "BTHUSB".into(),
                lower_filters: vec!["RtkBtFilter".into()],
                class_guid: "{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}".into(),
            },
        );
        let mut out = String::new();
        for (id, rec) in &map {
            out.push_str(&format!(
                "{id}|{}|{}|{}\n",
                rec.service,
                rec.lower_filters.join(","),
                rec.class_guid
            ));
        }
        fs::write(&path, out).unwrap();
        let parsed = read_backups(&path);
        assert_eq!(parsed, map);
        let _ = fs::remove_file(&path);
    }
}
