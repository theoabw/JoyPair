//! Read-mostly experiment: inspect cached Bluetooth devices and optionally
//! enable the HID service on one already-paired device.
//!
//! `enable-hid` is a mutation of Windows service state for that device. It does
//! not pair, unpair, or remove a link key. Use it only with explicit intent.
//!
//!   hid-service list
//!   hid-service enable-hid <12 hex digits>

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use windows::Win32::Devices::Bluetooth::{
        BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BLUETOOTH_SERVICE_ENABLE,
        BluetoothFindDeviceClose, BluetoothFindFirstDevice, BluetoothFindNextDevice,
        BluetoothGetDeviceInfo, BluetoothSetServiceState, HBLUETOOTH_DEVICE_FIND,
    };
    use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
    use windows::core::GUID;

    // HID over Bluetooth Classic service class.
    const HID_SERVICE: GUID = GUID::from_u128(0x0000_1124_0000_1000_8000_0080_5f9b_34fb);

    struct Search(HBLUETOOTH_DEVICE_FIND);
    impl Drop for Search {
        fn drop(&mut self) {
            // SAFETY: created by BluetoothFindFirstDevice, closed once.
            let _ = unsafe { BluetoothFindDeviceClose(self.0) };
        }
    }

    fn remembered() -> windows::core::Result<Vec<BLUETOOTH_DEVICE_INFO>> {
        search(false, 0)
    }

    fn search(inquiry: bool, multiplier: u8) -> windows::core::Result<Vec<BLUETOOTH_DEVICE_INFO>> {
        let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
            dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
            fReturnAuthenticated: true.into(),
            fReturnRemembered: true.into(),
            fReturnUnknown: inquiry.into(),
            fReturnConnected: true.into(),
            fIssueInquiry: inquiry.into(),
            cTimeoutMultiplier: multiplier,
            ..Default::default()
        };
        let mut info = BLUETOOTH_DEVICE_INFO {
            dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
            ..Default::default()
        };
        // SAFETY: pointers reference initialized, correctly sized structures.
        let search = match unsafe { BluetoothFindFirstDevice(&params, &mut info) } {
            Ok(handle) => Search(handle),
            Err(error)
                if error.code() == windows::core::HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) =>
            {
                return Ok(Vec::new());
            }
            Err(error) => return Err(error),
        };
        let mut found = Vec::new();
        loop {
            found.push(info);
            // SAFETY: search handle is live and info has the required dwSize.
            match unsafe { BluetoothFindNextDevice(search.0, &mut info) } {
                Ok(()) => {}
                Err(error)
                    if error.code()
                        == windows::core::HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) =>
                {
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(found)
    }

    fn name(info: &BLUETOOTH_DEVICE_INFO) -> String {
        let end = info
            .szName
            .iter()
            .position(|ch| *ch == 0)
            .unwrap_or(info.szName.len());
        String::from_utf16_lossy(&info.szName[..end])
    }
    fn address(info: &BLUETOOTH_DEVICE_INFO) -> u64 {
        // SAFETY: ullLong is the documented address representation.
        unsafe { info.Address.Anonymous.ullLong }
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let devices = remembered()?;
    match args.first().map(String::as_str) {
        Some("status") => {
            use windows::Win32::Devices::Bluetooth::{
                BLUETOOTH_FIND_RADIO_PARAMS, BLUETOOTH_RADIO_INFO, BluetoothFindFirstRadio,
                BluetoothFindRadioClose, BluetoothGetRadioInfo, BluetoothIsConnectable,
                BluetoothIsDiscoverable,
            };
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            let params = BLUETOOTH_FIND_RADIO_PARAMS {
                dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
            };
            let mut radio = HANDLE::default();
            // SAFETY: parameters are correctly sized; radio receives the handle.
            let find = unsafe { BluetoothFindFirstRadio(&params, &mut radio) }?;
            // SAFETY: radio is a live local-radio handle.
            let connectable = unsafe { BluetoothIsConnectable(Some(radio)) }.as_bool();
            // SAFETY: same handle.
            let discoverable = unsafe { BluetoothIsDiscoverable(Some(radio)) }.as_bool();
            let mut info = BLUETOOTH_RADIO_INFO {
                dwSize: std::mem::size_of::<BLUETOOTH_RADIO_INFO>() as u32,
                ..Default::default()
            };
            // SAFETY: info has the required size and radio is live.
            let _ = unsafe { BluetoothGetRadioInfo(radio, &mut info) };
            println!(
                "local radio: {} accepts incoming connections={} discoverable={}",
                String::from_utf16_lossy(
                    &info.szName[..info
                        .szName
                        .iter()
                        .position(|c| *c == 0)
                        .unwrap_or(info.szName.len())]
                ),
                connectable,
                discoverable
            );
            let _ = unsafe { BluetoothFindRadioClose(find) };
            let _ = unsafe { CloseHandle(radio) };
            println!("This check is read-only; no radio setting was changed.");
        }
        Some("inquiry") => {
            let multiplier = args
                .get(1)
                .and_then(|value| value.parse::<u8>().ok())
                .unwrap_or(8)
                .min(48);
            println!(
                "Performing a {multiplier} unit inquiry (about {}s).",
                (multiplier as u32 * 1280) / 1000
            );
            let found = search(true, multiplier)?;
            for info in &found {
                println!(
                    "{} address={:012X} remembered={} authenticated={} connected={}",
                    name(info),
                    address(info),
                    info.fRemembered.as_bool(),
                    info.fAuthenticated.as_bool(),
                    info.fConnected.as_bool()
                );
            }
            println!(
                "{} device(s) responded. No pairing state was changed.",
                found.len()
            );
        }
        Some("list") | None => {
            for info in &devices {
                println!(
                    "{} address={:012X} remembered={} authenticated={} connected={}",
                    name(info),
                    address(info),
                    info.fRemembered.as_bool(),
                    info.fAuthenticated.as_bool(),
                    info.fConnected.as_bool()
                );
            }
            println!(
                "{} cached device(s). No service state was changed.",
                devices.len()
            );
        }
        Some("enable-hid") => {
            let wanted = args.get(1).ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80070057u32 as i32),
                    "usage: enable-hid <12 hex digits>",
                )
            })?;
            let wanted =
                u64::from_str_radix(wanted.trim_start_matches("0x"), 16).map_err(|_| {
                    windows::core::Error::new(
                        windows::core::HRESULT(0x80070057u32 as i32),
                        "address must be 12 hexadecimal digits",
                    )
                })?;
            let Some(info) = devices.iter().find(|info| address(info) == wanted) else {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(0x80070490u32 as i32),
                    "that address is not a cached Bluetooth device",
                ));
            };
            println!("target: {} {:012X}", name(info), wanted);
            println!(
                "before: connected={} remembered={}",
                info.fConnected.as_bool(),
                info.fRemembered.as_bool()
            );

            // BluetoothSetServiceState requires a radio handle. Find the first
            // local radio and close both handles before returning.
            use windows::Win32::Devices::Bluetooth::{
                BLUETOOTH_FIND_RADIO_PARAMS, BluetoothFindFirstRadio, BluetoothFindRadioClose,
            };
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            let radio_params = BLUETOOTH_FIND_RADIO_PARAMS {
                dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
            };
            let mut radio = HANDLE::default();
            // SAFETY: parameters are correctly sized; radio receives the handle.
            let find = unsafe { BluetoothFindFirstRadio(&radio_params, &mut radio) }?;
            // SAFETY: info is a valid cached device and radio is a live handle.
            let result = unsafe {
                BluetoothSetServiceState(Some(radio), info, &HID_SERVICE, BLUETOOTH_SERVICE_ENABLE)
            };
            let _ = unsafe { BluetoothFindRadioClose(find) };
            let _ = unsafe { CloseHandle(radio) };
            println!("BluetoothSetServiceState(enable HID) returned {result} (0x{result:08X})");
            for second in 0..20 {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let mut current = *info;
                // SAFETY: current has the required dwSize and valid address.
                let error = unsafe { BluetoothGetDeviceInfo(None, &mut current) };
                if error == 0 && current.fConnected.as_bool() != info.fConnected.as_bool() {
                    println!(
                        "t+{second}s connected={} (changed)",
                        current.fConnected.as_bool()
                    );
                }
                if current.fConnected.as_bool() {
                    println!("link is reported connected after {second}s");
                    break;
                }
            }
            println!("No pairing, link key, or driver was removed by this experiment.");
        }
        Some("services") => {
            // Queries the remote SDP record. For a powered controller this is a
            // documented host-initiated page; it is read-only on the device.
            use windows::Win32::Devices::Bluetooth::{
                BLUETOOTH_FIND_RADIO_PARAMS, BluetoothEnumerateInstalledServices,
                BluetoothFindFirstRadio, BluetoothFindRadioClose, BluetoothGetDeviceInfo,
            };
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            let wanted = args.get(1).ok_or_else(|| {
                windows::core::Error::new(
                    windows::core::HRESULT(0x80070057u32 as i32),
                    "usage: services <12 hex digits> [seconds]",
                )
            })?;
            let wanted =
                u64::from_str_radix(wanted.trim_start_matches("0x"), 16).map_err(|_| {
                    windows::core::Error::new(
                        windows::core::HRESULT(0x80070057u32 as i32),
                        "address must be 12 hexadecimal digits",
                    )
                })?;
            let seconds = args
                .get(2)
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(1)
                .max(1);
            let Some(info) = devices.iter().find(|info| address(info) == wanted) else {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(0x80070490u32 as i32),
                    "that address is not a cached Bluetooth device",
                ));
            };
            let params = BLUETOOTH_FIND_RADIO_PARAMS {
                dwSize: std::mem::size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32,
            };
            let mut radio = HANDLE::default();
            // SAFETY: parameters are correctly sized; radio receives the handle.
            let find = unsafe { BluetoothFindFirstRadio(&params, &mut radio) }?;
            let start = std::time::Instant::now();
            let mut connected = false;
            // Ask once per second so a button press during the window is caught.
            for attempt in 0..seconds {
                let mut current = *info;
                // SAFETY: current has the required size and radio is live.
                let _ = unsafe { BluetoothGetDeviceInfo(Some(radio), &mut current) };
                if current.fConnected.as_bool() {
                    connected = true;
                    println!(
                        "target: {} {:012X} connected=true after {}s",
                        name(&current),
                        wanted,
                        start.elapsed().as_secs()
                    );
                    break;
                }
                let mut count = 0u32;
                // SAFETY: a null GUID buffer with count 0 asks only for the count;
                // the call performs SDP and may establish the ACL link.
                let result = unsafe {
                    BluetoothEnumerateInstalledServices(Some(radio), &current, &mut count, None)
                };
                println!(
                    "attempt {attempt} t={}s: result={result} (0x{result:08X}) services={count} connected=false",
                    start.elapsed().as_secs()
                );
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            if !connected {
                println!("No link was reported during the window.");
            }
            let _ = unsafe { BluetoothFindRadioClose(find) };
            let _ = unsafe { CloseHandle(radio) };
            println!("No pairing, link key, or driver was changed by this experiment.");
        }
        Some(other) => {
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x80070057u32 as i32),
                format!("unknown command {other}; use list, status, services, or enable-hid"),
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This experiment requires Windows.");
    std::process::exit(1);
}
