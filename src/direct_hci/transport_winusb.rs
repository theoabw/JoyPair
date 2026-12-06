//! Pure-Rust Windows inbox `WinUSB.sys` Bluetooth Classic HCI transport.
//!
//! Hardware-agnostic: enumerates USB devices via `GUID_DEVINTERFACE_USB_DEVICE`,
//! identifies Bluetooth adapters by either `BTHUSB` service (Windows-owned) or
//! `WinUSB` service + USB-IF Wireless Controller class (`0xE0/0x01/0x01`), and
//! dynamically discovers Interrupt IN (HCI Events), Bulk IN (ACL RX), and Bulk
//! OUT (ACL TX) pipe IDs.

use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows::{
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::{
                DICS_FLAG_GLOBAL, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, DIREG_DEV, HDEVINFO,
                SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
                SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME, SPDRP_SERVICE, SetupDiDestroyDeviceInfoList,
                SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
                SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceInterfaceDetailW,
                SetupDiGetDeviceRegistryPropertyW, SetupDiOpenDevRegKey,
            },
            Usb::{
                AUTO_CLEAR_STALL, PIPE_TRANSFER_TIMEOUT, USB_INTERFACE_DESCRIPTOR, USBD_PIPE_TYPE,
                UsbdPipeTypeBulk, UsbdPipeTypeInterrupt, WINUSB_INTERFACE_HANDLE,
                WINUSB_PIPE_INFORMATION, WINUSB_SETUP_PACKET, WinUsb_AbortPipe,
                WinUsb_ControlTransfer, WinUsb_Free, WinUsb_GetOverlappedResult,
                WinUsb_Initialize, WinUsb_QueryInterfaceSettings, WinUsb_QueryPipe, WinUsb_ReadPipe,
                WinUsb_ResetPipe, WinUsb_SetPipePolicy, WinUsb_WritePipe,
            },
        },
        Foundation::{
            CloseHandle, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_SEM_TIMEOUT,
            GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
            FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            IO::OVERLAPPED,
            Registry::{HKEY, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegQueryValueExW},
            Threading::{
                CreateEventW, GetCurrentThread, ResetEvent, SetThreadPriority,
                THREAD_PRIORITY_ABOVE_NORMAL,
            },
        },
    },
    core::{GUID, PCWSTR},
};

use super::{AdapterInfo, HciInbound, HciTransport};

/// Standard `GUID_DEVINTERFACE_USB_DEVICE` (`{A5DCBF10-6530-11D2-901F-00C04FB951ED}`).
const GUID_DEVINTERFACE_USB_DEVICE: GUID =
    GUID::from_u128(0xa5dcbf10_6530_11d2_901f_00c04fb951ed);

/// Standard `GUID_DEVCLASS_BLUETOOTH` (`{E0CBF06C-CD8B-4647-BB8A-263B43F0F974}`).
const GUID_DEVCLASS_BLUETOOTH: GUID =
    GUID::from_u128(0xe0cbf06c_cd8b_4647_bb8a_263b43f0f974);

/// USB-IF Bluetooth Primary Controller interface class/subclass/protocol.
const USB_CLASS_WIRELESS: u8 = 0xE0;
const USB_SUBCLASS_RF: u8 = 0x01;
const USB_PROTOCOL_BLUETOOTH: u8 = 0x01;

#[derive(Clone, Copy)]
struct WinUsbHandle(WINUSB_INTERFACE_HANDLE);
unsafe impl Send for WinUsbHandle {}
unsafe impl Sync for WinUsbHandle {}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

struct PipeSet {
    event_in: u8,
    acl_in: u8,
    acl_out: u8,
}

/// Enumerate all USB Bluetooth adapters on Windows (both `BTHUSB` and `WinUSB`).
pub fn enumerate_adapters() -> Result<Vec<AdapterInfo>, String> {
    let mut adapters = Vec::new();
    unsafe {
        let dev_info = SetupDiGetClassDevsW(
            Some(&GUID_DEVINTERFACE_USB_DEVICE),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
        .map_err(|e| format!("SetupDiGetClassDevsW failed: {e}"))?;

        let mut index = 0u32;
        loop {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(
                dev_info,
                None,
                &GUID_DEVINTERFACE_USB_DEVICE,
                index,
                &mut iface,
            )
            .is_err()
            {
                break;
            }
            index += 1;

            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };
            let Some(path) = get_interface_path(dev_info, &iface, &mut dev_data) else {
                continue;
            };
            let service = get_reg_string(dev_info, &dev_data, SPDRP_SERVICE).unwrap_or_default();
            let instance_id = get_instance_id(dev_info, &dev_data);
            let (vid, pid) = parse_vid_pid(&path);
            let label = get_reg_string(dev_info, &dev_data, SPDRP_FRIENDLYNAME)
                .or_else(|| get_reg_string(dev_info, &dev_data, SPDRP_DEVICEDESC))
                .unwrap_or_else(|| format!("USB Bluetooth {:04X}:{:04X}", vid, pid));
            let is_external = get_is_removable(dev_info, &dev_data);

            if service.eq_ignore_ascii_case("BTHUSB") {
                adapters.push(AdapterInfo {
                    id: path,
                    instance_id,
                    label,
                    vid,
                    pid,
                    direct_ready: false,
                    is_external,
                    driver_hint: "Windows Bluetooth (BTHUSB)".into(),
                });
            } else if service.eq_ignore_ascii_case("WinUSB") {
                // WinUSB exposes user-mode handles on its DeviceInterfaceGUIDs
                // (not on the USB hub's GUID_DEVINTERFACE_USB_DEVICE). Resolve
                // the device's registered WinUSB interface path(s) first, then
                // also try the raw USB path as a fallback.
                let mut candidates = Vec::new();
                if let Some(inst) = instance_id.as_deref() {
                    for guid in read_device_interface_guids(dev_info, &dev_data) {
                        if let Some(winusb_path) = resolve_interface_path_for_guid(&guid, inst) {
                            candidates.push(winusb_path);
                        }
                    }
                }
                candidates.push(path.clone());

                let mut matched_path = None;
                let mut last_err = None;
                for candidate in candidates {
                    match probe_winusb_bluetooth(&candidate) {
                        Ok(_) => {
                            matched_path = Some(candidate);
                            break;
                        }
                        Err(err) => last_err = Some(err),
                    }
                }

                if let Some(open_path) = matched_path {
                    adapters.push(AdapterInfo {
                        id: open_path,
                        instance_id,
                        label,
                        vid,
                        pid,
                        direct_ready: true,
                        is_external,
                        driver_hint: "WinUSB (Direct HCI ready)".into(),
                    });
                } else if label.to_ascii_lowercase().contains("bluetooth")
                    || instance_id
                        .as_deref()
                        .is_some_and(super::driver_winusb::has_backup_for)
                {
                    // Never strand a WinUSB-bound Bluetooth adapter without a
                    // visible Restore Windows BT button if probing failed.
                    let hint = match last_err {
                        Some(err) => format!("WinUSB (probe failed: {err})"),
                        None => "WinUSB (missing DeviceInterfaceGUIDs)".into(),
                    };
                    adapters.push(AdapterInfo {
                        id: path,
                        instance_id,
                        label,
                        vid,
                        pid,
                        direct_ready: false,
                        is_external,
                        driver_hint: hint,
                    });
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(dev_info);

        // Windows only starts one BTHUSB radio at a time; when a second USB
        // Bluetooth dongle is plugged in, the other BTHUSB adapter enters
        // Code 43 and drops its GUID_DEVINTERFACE_USB_DEVICE interface.
        // Enumerate GUID_DEVCLASS_BLUETOOTH so JoyPair still sees all USB
        // Bluetooth adapters on multi-adapter PCs.
        if let Ok(bt_set) = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_BLUETOOTH),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT,
        ) {
            let mut idx = 0u32;
            loop {
                let mut dev_data = SP_DEVINFO_DATA {
                    cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(bt_set, idx, &mut dev_data).is_err() {
                    break;
                }
                idx += 1;

                let Some(inst) = get_instance_id(bt_set, &dev_data) else {
                    continue;
                };
                if !inst.to_ascii_uppercase().starts_with("USB\\") {
                    continue;
                }
                if adapters.iter().any(|a| {
                    a.instance_id
                        .as_deref()
                        .is_some_and(|existing| existing.eq_ignore_ascii_case(&inst))
                }) {
                    continue;
                }
                let service = get_reg_string(bt_set, &dev_data, SPDRP_SERVICE).unwrap_or_default();
                if !service.eq_ignore_ascii_case("BTHUSB") {
                    continue;
                }
                let (vid, pid) = parse_vid_pid(&inst);
                let label = get_reg_string(bt_set, &dev_data, SPDRP_FRIENDLYNAME)
                    .or_else(|| get_reg_string(bt_set, &dev_data, SPDRP_DEVICEDESC))
                    .unwrap_or_else(|| format!("USB Bluetooth {:04X}:{:04X}", vid, pid));
                let is_external = get_is_removable(bt_set, &dev_data);
                adapters.push(AdapterInfo {
                    id: inst.clone(),
                    instance_id: Some(inst),
                    label,
                    vid,
                    pid,
                    direct_ready: false,
                    is_external,
                    driver_hint: "Windows Bluetooth (standby — another BT radio is active)".into(),
                });
            }
            let _ = SetupDiDestroyDeviceInfoList(bt_set);
        }
    }
    super::sort_adapters(&mut adapters);
    Ok(adapters)
}

unsafe fn get_is_removable(
    dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
) -> Option<bool> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SPDRP_CAPABILITIES, SetupDiGetDeviceRegistryPropertyW,
    };
    const CM_DEVCAP_REMOVABLE: u32 = 0x0000_0004;
    let mut caps = [0u8; 4];
    let mut required = 0u32;
    let ok = unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            dev_info,
            dev_data,
            SPDRP_CAPABILITIES,
            None,
            Some(&mut caps),
            Some(&mut required),
        )
        .is_ok()
    };
    if ok && required >= 4 {
        Some((u32::from_le_bytes(caps) & CM_DEVCAP_REMOVABLE) != 0)
    } else {
        None
    }
}

unsafe fn get_interface_path(
    dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    iface: &SP_DEVICE_INTERFACE_DATA,
    dev_data: &mut SP_DEVINFO_DATA,
) -> Option<String> {
    let mut required = 0u32;
    let _ = unsafe {
        SetupDiGetDeviceInterfaceDetailW(dev_info, iface, None, 0, Some(&mut required), None)
    };
    if required == 0 {
        return None;
    }
    let mut buf = vec![0u8; required as usize];
    let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
    unsafe {
        (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        if SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            iface,
            Some(detail),
            required,
            None,
            Some(dev_data),
        )
        .is_err()
        {
            return None;
        }
        let path_ptr = (*detail).DevicePath.as_ptr();
        let mut len = 0usize;
        while *path_ptr.add(len) != 0 {
            len += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(
            path_ptr, len,
        )))
    }
}

unsafe fn get_reg_string(
    dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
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

unsafe fn get_instance_id(
    dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut required = 0u32;
    unsafe {
        if SetupDiGetDeviceInstanceIdW(dev_info, dev_data, Some(&mut buf), Some(&mut required))
            .is_err()
        {
            return None;
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if len == 0 {
        None
    } else {
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

unsafe fn read_device_interface_guids(dev_info: HDEVINFO, dev_data: &SP_DEVINFO_DATA) -> Vec<GUID> {
    let Ok(hkey) = (unsafe {
        SetupDiOpenDevRegKey(
            dev_info,
            dev_data,
            DICS_FLAG_GLOBAL.0,
            0,
            DIREG_DEV,
            KEY_READ.0,
        )
    }) else {
        return Vec::new();
    };

    let mut strings = query_reg_strings(hkey, "DeviceInterfaceGUIDs");
    if strings.is_empty() {
        strings = query_reg_strings(hkey, "DeviceInterfaceGUID");
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    strings.into_iter().filter_map(|s| parse_guid(&s)).collect()
}

fn query_reg_strings(hkey: HKEY, name: &str) -> Vec<String> {
    let name_w: Vec<u16> = OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut ty = REG_VALUE_TYPE(0);
    let mut len = 0u32;
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut len),
        )
    };
    if ok.is_err() || len < 2 {
        return Vec::new();
    }
    let mut buf = vec![0u8; len as usize];
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if ok.is_err() {
        return Vec::new();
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

fn parse_guid(text: &str) -> Option<GUID> {
    let hex: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return None;
    }
    let d1 = u32::from_str_radix(&hex[0..8], 16).ok()?;
    let d2 = u16::from_str_radix(&hex[8..12], 16).ok()?;
    let d3 = u16::from_str_radix(&hex[12..16], 16).ok()?;
    let mut d4 = [0u8; 8];
    for (i, slot) in d4.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[16 + i * 2..18 + i * 2], 16).ok()?;
    }
    Some(GUID::from_values(d1, d2, d3, d4))
}

unsafe fn resolve_interface_path_for_guid(guid: &GUID, instance_id: &str) -> Option<String> {
    let inst_w: Vec<u16> = OsStr::new(instance_id)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let set = unsafe {
        SetupDiGetClassDevsW(
            Some(guid),
            PCWSTR(inst_w.as_ptr()),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }
    .ok()?;

    let mut iface = SP_DEVICE_INTERFACE_DATA {
        cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
        ..Default::default()
    };
    let mut dev_data = SP_DEVINFO_DATA {
        cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    };
    let path = if unsafe { SetupDiEnumDeviceInterfaces(set, None, guid, 0, &mut iface) }.is_ok() {
        unsafe { get_interface_path(set, &iface, &mut dev_data) }
    } else {
        None
    };
    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    path
}

fn parse_vid_pid(path: &str) -> (u16, u16) {
    let upper = path.to_ascii_uppercase();
    let vid = upper
        .find("VID_")
        .and_then(|i| upper.get(i + 4..i + 8))
        .and_then(|h| u16::from_str_radix(h, 16).ok())
        .unwrap_or(0);
    let pid = upper
        .find("PID_")
        .and_then(|i| upper.get(i + 4..i + 8))
        .and_then(|h| u16::from_str_radix(h, 16).ok())
        .unwrap_or(0);
    (vid, pid)
}

fn open_raw_device(path: &str) -> Result<HANDLE, String> {
    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
            None,
        )
        .map_err(|e| format!("CreateFileW failed on {path}: {e}"))?;
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("INVALID_HANDLE_VALUE opening {path}"));
        }
        Ok(handle)
    }
}

fn discover_bluetooth_pipes(winusb: WINUSB_INTERFACE_HANDLE) -> Result<PipeSet, String> {
    let mut desc = USB_INTERFACE_DESCRIPTOR::default();
    unsafe {
        WinUsb_QueryInterfaceSettings(winusb, 0, &mut desc)
            .map_err(|e| format!("WinUsb_QueryInterfaceSettings failed: {e}"))?;
    }
    if desc.bInterfaceClass != USB_CLASS_WIRELESS
        || desc.bInterfaceSubClass != USB_SUBCLASS_RF
        || desc.bInterfaceProtocol != USB_PROTOCOL_BLUETOOTH
    {
        return Err(format!(
            "Not a Bluetooth HCI USB interface (class=0x{:02X}/{:02X}/{:02X})",
            desc.bInterfaceClass, desc.bInterfaceSubClass, desc.bInterfaceProtocol
        ));
    }
    let mut event_in = None;
    let mut acl_in = None;
    let mut acl_out = None;
    for i in 0..desc.bNumEndpoints {
        let mut pipe = WINUSB_PIPE_INFORMATION::default();
        if unsafe { WinUsb_QueryPipe(winusb, 0, i, &mut pipe) }.is_err() {
            continue;
        }
        let is_in = (pipe.PipeId & 0x80) != 0;
        let pt: USBD_PIPE_TYPE = pipe.PipeType;
        if pt == UsbdPipeTypeInterrupt && is_in && event_in.is_none() {
            event_in = Some(pipe.PipeId);
        } else if pt == UsbdPipeTypeBulk && is_in && acl_in.is_none() {
            acl_in = Some(pipe.PipeId);
        } else if pt == UsbdPipeTypeBulk && !is_in && acl_out.is_none() {
            acl_out = Some(pipe.PipeId);
        }
    }
    match (event_in, acl_in, acl_out) {
        (Some(event_in), Some(acl_in), Some(acl_out)) => Ok(PipeSet {
            event_in,
            acl_in,
            acl_out,
        }),
        _ => Err("Missing standard Bluetooth HCI pipes (Interrupt IN / Bulk IN / Bulk OUT).".into()),
    }
}

fn probe_winusb_bluetooth(path: &str) -> Result<PipeSet, String> {
    let handle = open_raw_device(path)?;
    let mut winusb = WINUSB_INTERFACE_HANDLE::default();
    let init = unsafe { WinUsb_Initialize(handle, &mut winusb) };
    if let Err(e) = init {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(format!("WinUsb_Initialize failed: {e}"));
    }
    let result = discover_bluetooth_pipes(winusb);
    unsafe {
        let _ = WinUsb_Free(winusb);
        let _ = CloseHandle(handle);
    }
    result
}

pub struct WinUsbHciTransport {
    file_handle: SendHandle,
    winusb: WinUsbHandle,
    event_in_pipe: u8,
    acl_in_pipe: u8,
    acl_out_pipe: u8,
    cmd_event: SendHandle,
    acl_out_event: SendHandle,
    tx_lock: Mutex<()>,
    rx: Receiver<HciInbound>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl WinUsbHciTransport {
    pub fn open(adapter_id: Option<&str>) -> Result<(Self, AdapterInfo), String> {
        let adapters = enumerate_adapters()?;
        let chosen = if let Some(wanted) = adapter_id {
            adapters
                .into_iter()
                .find(|a| {
                    a.id.eq_ignore_ascii_case(wanted)
                        || a.id.to_ascii_lowercase().contains(&wanted.to_ascii_lowercase())
                        || format!("{:04x}:{:04x}", a.vid, a.pid)
                            .eq_ignore_ascii_case(wanted)
                })
                .ok_or_else(|| format!("No Bluetooth adapter matching '{wanted}' found."))?
        } else {
            adapters
                .into_iter()
                .find(|a| a.direct_ready)
                .ok_or_else(|| {
                    "No WinUSB-bound Bluetooth adapter found. Bind a dedicated USB Bluetooth dongle to WinUSB (recommended) or run `joypair-cli direct adapters` to inspect available radios."
                        .to_string()
                })?
        };
        if !chosen.direct_ready {
            return Err(format!(
                "Adapter '{}' ({:04X}:{:04X}) is currently owned by {}. Bind it to WinUSB before starting Direct HCI.",
                chosen.label, chosen.vid, chosen.pid, chosen.driver_hint
            ));
        }

        let file_handle = open_raw_device(&chosen.id)?;
        let mut winusb = WINUSB_INTERFACE_HANDLE::default();
        unsafe {
            if let Err(e) = WinUsb_Initialize(file_handle, &mut winusb) {
                let _ = CloseHandle(file_handle);
                return Err(format!("WinUsb_Initialize failed: {e}"));
            }
        }
        let pipes = match discover_bluetooth_pipes(winusb) {
            Ok(p) => p,
            Err(e) => {
                unsafe {
                    let _ = WinUsb_Free(winusb);
                    let _ = CloseHandle(file_handle);
                }
                return Err(e);
            }
        };

        // Set 150ms transfer timeout on pipes so reader threads exit cleanly on Drop,
        // and enable AUTO_CLEAR_STALL so a transient USB STALL never wedges ACL/Event RX.
        let timeout_ms: u32 = 150;
        let auto_clear: u8 = 1;
        unsafe {
            for pipe_id in [pipes.event_in, pipes.acl_in, pipes.acl_out] {
                let _ = WinUsb_SetPipePolicy(
                    winusb,
                    pipe_id,
                    PIPE_TRANSFER_TIMEOUT,
                    std::mem::size_of::<u32>() as u32,
                    &timeout_ms as *const u32 as *const _,
                );
                let _ = WinUsb_SetPipePolicy(
                    winusb,
                    pipe_id,
                    AUTO_CLEAR_STALL,
                    std::mem::size_of::<u8>() as u32,
                    &auto_clear as *const u8 as *const _,
                );
            }
        }

        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let wrapped = WinUsbHandle(winusb);

        let cmd_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW(cmd) failed: {e}"))?;
        let acl_out_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| format!("CreateEventW(acl_out) failed: {e}"))?;

        // Interrupt IN reader (HCI Events) — uses dedicated OVERLAPPED event so
        // concurrent control/bulk transfers never serialize or starve.
        let evt_thread = {
            let tx = tx.clone();
            let stop = stop.clone();
            let pipe = pipes.event_in;
            let usb = wrapped;
            thread::Builder::new()
                .name("joypair-hci-evt".into())
                .spawn(move || {
                    let usb = usb;
                    let Ok(evt_handle) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) })
                    else {
                        return;
                    };
                    let mut buf = [0u8; 512];
                    let mut accum: Vec<u8> = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let read = match overlapped_read_pipe(usb.0, pipe, &mut buf, evt_handle) {
                            Ok(n) => n,
                            Err(err)
                                if err == ERROR_SEM_TIMEOUT || err == ERROR_OPERATION_ABORTED =>
                            {
                                accum.clear();
                                continue;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    pipe = format_args!("0x{pipe:02X}"),
                                    error = err.0,
                                    "WinUSB HCI event pipe read failed; resetting pipe"
                                );
                                accum.clear();
                                unsafe {
                                    let _ = WinUsb_ResetPipe(usb.0, pipe);
                                }
                                thread::sleep(Duration::from_millis(5));
                                continue;
                            }
                        };
                        if read > 0 {
                            accum.extend_from_slice(&buf[..read as usize]);
                            while accum.len() >= 2 {
                                let total = 2 + accum[1] as usize;
                                if accum.len() < total {
                                    break;
                                }
                                let pkt: Vec<u8> = accum.drain(..total).collect();
                                if tx.send(HciInbound::Event(pkt)).is_err() {
                                    unsafe {
                                        let _ = CloseHandle(evt_handle);
                                    }
                                    return;
                                }
                            }
                        }
                    }
                    unsafe {
                        let _ = CloseHandle(evt_handle);
                    }
                })
                .map_err(|e| format!("Failed to spawn HCI event reader: {e}"))?
        };

        // Bulk IN reader (HCI ACL Data) — uses its own dedicated OVERLAPPED event.
        let acl_thread = {
            let stop = stop.clone();
            let pipe = pipes.acl_in;
            let usb = wrapped;
            thread::Builder::new()
                .name("joypair-hci-acl".into())
                .spawn(move || {
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                    }
                    let usb = usb;
                    let Ok(acl_handle) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) })
                    else {
                        return;
                    };
                    let mut buf = [0u8; 2048];
                    let mut accum: Vec<u8> = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let read = match overlapped_read_pipe(usb.0, pipe, &mut buf, acl_handle) {
                            Ok(n) => n,
                            Err(err)
                                if err == ERROR_SEM_TIMEOUT || err == ERROR_OPERATION_ABORTED =>
                            {
                                accum.clear();
                                continue;
                            }
                            Err(err) => {
                                tracing::warn!(
                                    pipe = format_args!("0x{pipe:02X}"),
                                    error = err.0,
                                    "WinUSB HCI ACL pipe read failed; resetting pipe"
                                );
                                accum.clear();
                                unsafe {
                                    let _ = WinUsb_ResetPipe(usb.0, pipe);
                                }
                                thread::sleep(Duration::from_millis(5));
                                continue;
                            }
                        };
                        if read > 0 {
                            accum.extend_from_slice(&buf[..read as usize]);
                            while accum.len() >= 4 {
                                let len = u16::from_le_bytes([accum[2], accum[3]]) as usize;
                                // Bluetooth Classic ACL payloads are bounded well below 1024 bytes;
                                // discard corrupt/desynced framing so the pipe can never wedge.
                                if len > 1024 {
                                    tracing::warn!(
                                        len,
                                        "WinUSB HCI ACL framing desync; clearing accumulator"
                                    );
                                    accum.clear();
                                    break;
                                }
                                let total = 4 + len;
                                if accum.len() < total {
                                    break;
                                }
                                let pkt: Vec<u8> = accum.drain(..total).collect();
                                if tx.send(HciInbound::Acl(pkt)).is_err() {
                                    unsafe {
                                        let _ = CloseHandle(acl_handle);
                                    }
                                    return;
                                }
                            }
                        }
                    }
                    unsafe {
                        let _ = CloseHandle(acl_handle);
                    }
                })
                .map_err(|e| format!("Failed to spawn HCI ACL reader: {e}"))?
        };

        Ok((
            Self {
                file_handle: SendHandle(file_handle),
                winusb: wrapped,
                event_in_pipe: pipes.event_in,
                acl_in_pipe: pipes.acl_in,
                acl_out_pipe: pipes.acl_out,
                cmd_event: SendHandle(cmd_event),
                acl_out_event: SendHandle(acl_out_event),
                tx_lock: Mutex::new(()),
                rx,
                stop,
                threads: vec![evt_thread, acl_thread],
            },
            chosen,
        ))
    }
}

fn overlapped_read_pipe(
    winusb: WINUSB_INTERFACE_HANDLE,
    pipe: u8,
    buf: &mut [u8],
    event: HANDLE,
) -> Result<u32, windows::Win32::Foundation::WIN32_ERROR> {
    unsafe {
        let _ = ResetEvent(event);
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut transferred = 0u32;
        if WinUsb_ReadPipe(winusb, pipe, Some(buf), None, Some(&mut ov)).is_ok() {
            let _ = WinUsb_GetOverlappedResult(winusb, &ov, &mut transferred, true);
            return Ok(transferred);
        }
        let err = GetLastError();
        if err != ERROR_IO_PENDING {
            return Err(err);
        }
        if WinUsb_GetOverlappedResult(winusb, &ov, &mut transferred, true).is_ok() {
            Ok(transferred)
        } else {
            Err(GetLastError())
        }
    }
}

impl HciTransport for WinUsbHciTransport {
    fn send_cmd(&mut self, opcode: u16, params: &[u8]) -> Result<(), String> {
        if params.len() > 255 {
            return Err("HCI command parameters exceed 255 bytes.".into());
        }
        let mut cmd = Vec::with_capacity(3 + params.len());
        cmd.extend_from_slice(&opcode.to_le_bytes());
        cmd.push(params.len() as u8);
        cmd.extend_from_slice(params);

        let setup = WINUSB_SETUP_PACKET {
            RequestType: 0x20, // Host-to-device | Class | Device
            Request: 0x00,
            Value: 0x0000,
            Index: 0x0000,
            Length: cmd.len() as u16,
        };
        let _guard = self.tx_lock.lock().map_err(|_| "TX lock poisoned")?;
        let mut transferred = 0u32;
        unsafe {
            let _ = ResetEvent(self.cmd_event.0);
            let mut ov = OVERLAPPED {
                hEvent: self.cmd_event.0,
                ..Default::default()
            };
            if let Err(e) = WinUsb_ControlTransfer(
                self.winusb.0,
                setup,
                Some(&mut cmd),
                None,
                Some(&mut ov),
            ) {
                if GetLastError() != ERROR_IO_PENDING {
                    return Err(format!("WinUsb_ControlTransfer (0x{opcode:04X}) failed: {e}"));
                }
            }
            WinUsb_GetOverlappedResult(self.winusb.0, &ov, &mut transferred, true)
                .map_err(|e| format!("WinUsb_ControlTransfer (0x{opcode:04X}) wait failed: {e}"))?;
        }
        Ok(())
    }

    fn send_acl(&mut self, handle: u16, pb_flag: u8, payload: &[u8]) -> Result<(), String> {
        let mut pkt = Vec::with_capacity(4 + payload.len());
        let hdr = (handle & 0x0FFF) | (((pb_flag as u16) & 0x03) << 12);
        pkt.extend_from_slice(&hdr.to_le_bytes());
        pkt.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        pkt.extend_from_slice(payload);

        let _guard = self.tx_lock.lock().map_err(|_| "TX lock poisoned")?;
        let mut written = 0u32;
        unsafe {
            let _ = ResetEvent(self.acl_out_event.0);
            let mut ov = OVERLAPPED {
                hEvent: self.acl_out_event.0,
                ..Default::default()
            };
            if let Err(e) = WinUsb_WritePipe(
                self.winusb.0,
                self.acl_out_pipe,
                &pkt,
                None,
                Some(&mut ov),
            ) {
                if GetLastError() != ERROR_IO_PENDING {
                    return Err(format!("WinUsb_WritePipe (ACL) failed: {e}"));
                }
            }
            WinUsb_GetOverlappedResult(self.winusb.0, &ov, &mut written, true)
                .map_err(|e| format!("WinUsb_WritePipe (ACL) wait failed: {e}"))?;
        }
        Ok(())
    }

    fn poll_packet(&mut self, timeout_ms: u32) -> Result<Option<HciInbound>, String> {
        if timeout_ms == 0 {
            return match self.rx.try_recv() {
                Ok(pkt) => Ok(Some(pkt)),
                Err(mpsc::TryRecvError::Empty) => Ok(None),
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("WinUSB HCI reader threads disconnected.".into())
                }
            };
        }
        match self.rx.recv_timeout(Duration::from_millis(timeout_ms as u64)) {
            Ok(pkt) => Ok(Some(pkt)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err("WinUSB HCI reader threads disconnected.".into())
            }
        }
    }
}

impl Drop for WinUsbHciTransport {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        unsafe {
            let _ = WinUsb_AbortPipe(self.winusb.0, self.event_in_pipe);
            let _ = WinUsb_AbortPipe(self.winusb.0, self.acl_in_pipe);
            let _ = WinUsb_AbortPipe(self.winusb.0, self.acl_out_pipe);
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        unsafe {
            let _ = CloseHandle(self.cmd_event.0);
            let _ = CloseHandle(self.acl_out_event.0);
            let _ = WinUsb_Free(self.winusb.0);
            let _ = CloseHandle(self.file_handle.0);
        }
    }
}
