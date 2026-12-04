//! Read-only experiment: report remembered Classic Joy-Cons without inquiry or pairing.
#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use windows::Win32::Devices::Bluetooth::{
        BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BluetoothFindDeviceClose,
        BluetoothFindFirstDevice, BluetoothFindNextDevice, HBLUETOOTH_DEVICE_FIND,
    };
    use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;

    struct Search(HBLUETOOTH_DEVICE_FIND);
    impl Drop for Search {
        fn drop(&mut self) {
            // SAFETY: this handle came from BluetoothFindFirstDevice and is closed once.
            let _ = unsafe { BluetoothFindDeviceClose(self.0) };
        }
    }
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        fReturnUnknown: true.into(),
        fReturnConnected: true.into(),
        // No radio inquiry, connection, authentication or removal is initiated.
        fIssueInquiry: false.into(),
        ..Default::default()
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: std::mem::size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: both pointers reference initialized, correctly sized Win32 structures.
    let search = match unsafe { BluetoothFindFirstDevice(&params, &mut info) } {
        Ok(handle) => Search(handle),
        Err(error) if error.code() == windows::core::HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) => {
            println!("No cached Classic Bluetooth devices were returned.");
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut found = 0;
    loop {
        let end = info
            .szName
            .iter()
            .position(|ch| *ch == 0)
            .unwrap_or(info.szName.len());
        let name = String::from_utf16_lossy(&info.szName[..end]);
        if matches!(name.as_str(), "Joy-Con (L)" | "Joy-Con (R)") {
            // SAFETY: ullLong is the documented Bluetooth-address union representation.
            let address = unsafe { info.Address.Anonymous.ullLong };
            println!(
                "name={name:?} address={address:012X} remembered={} authenticated={} connected={}",
                info.fRemembered.as_bool(),
                info.fAuthenticated.as_bool(),
                info.fConnected.as_bool()
            );
            found += 1;
        }
        // SAFETY: the search remains valid and info has the required dwSize.
        match unsafe { BluetoothFindNextDevice(search.0, &mut info) } {
            Ok(()) => {}
            Err(error)
                if error.code() == windows::core::HRESULT::from_win32(ERROR_NO_MORE_ITEMS.0) =>
            {
                break;
            }
            Err(error) => return Err(error),
        }
    }
    println!("Cached Joy-Cons: {found}. Read-only inspection; no pairings were changed.");
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This read-only Classic Bluetooth experiment requires Windows.");
    std::process::exit(1);
}
