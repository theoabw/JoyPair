//! Console companion for diagnosis and repeatable hardware experiments.
use joypair::bluetooth::{BluetoothService, Command, Event, Snapshot};
use std::time::{Duration, Instant};

const HELP: &str = "JoyPair CLI\n\n  joypair-cli scan [--seconds 15]\n  joypair-cli watch\n  joypair-cli pair \"<device-id>\" [--seconds 60]\n  joypair-cli remove \"<device-id>\" --confirm [--seconds 60]\n  joypair-cli input [--seconds 30] [--virtual] [--virtual-kind switch|xbox360|ds4] [--dsu]\n  joypair-cli direct adapters\n  joypair-cli direct bind [--adapter <id-or-vid:pid>]\n  joypair-cli direct restore [--adapter <id-or-vid:pid>]\n  joypair-cli direct run [--pair] [--virtual] [--virtual-kind switch|xbox360|ds4] [--dsu] [--seconds 0] [--adapter <id>] [--sleep-on-exit]\n\nHold the controller's small SYNC button until its LEDs cycle, then scan.\nCopy the full device ID printed by scan.\nRemove forgets the saved pairing and requires --confirm.\ninput reads live HID reports; --virtual also creates a virtual controller.\ndirect runs the pure-Rust WinUSB (Windows) / HCI_CHANNEL_USER (Linux) host\n  for fast (~270 ms) normal-button Joy-Con wakes.\nOn Linux, --virtual defaults to native Switch HID (/dev/uhid) for real Steam/SDL\n  Joy-Con detection and raw HD Rumble; use --virtual-kind xbox360 or ds4 as needed.\n";

#[derive(Debug, PartialEq, Eq)]
struct Options {
    action: String,
    id: Option<String>,
    seconds: u64,
    virtual_gamepad: bool,
    virtual_kind: joypair::config::VirtualGamepadKind,
    dsu_server: bool,
    direct_subaction: Option<String>,
    direct_pair: bool,
    direct_sleep_on_exit: bool,
    adapter: Option<String>,
}

fn parse(args: &[String]) -> Result<Option<Options>, String> {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        return Ok(None);
    }
    let action = args[0].clone();
    if !matches!(
        action.as_str(),
        "scan" | "watch" | "pair" | "remove" | "input" | "direct"
    ) {
        return Err(format!("Unknown command: {action}"));
    }

    if action == "direct" {
        let Some(sub) = args.get(1) else {
            return Err("direct requires a subcommand: `adapters`, `bind`, `restore`, or `run`.".into());
        };
        if !matches!(sub.as_str(), "adapters" | "bind" | "restore" | "run") {
            return Err(format!("Unknown direct subcommand: {sub}"));
        }
        let mut seconds = 0u64; // 0 = run until Ctrl+C
        let mut virtual_gamepad = false;
        let mut virtual_kind = joypair::config::VirtualGamepadKind::default();
        let mut dsu_server = false;
        let mut direct_pair = false;
        let mut direct_sleep_on_exit = false;
        let mut adapter = None;
        let mut index = 2;
        while index < args.len() {
            match args[index].as_str() {
                "--pair" if sub == "run" => direct_pair = true,
                "--virtual" if sub == "run" => virtual_gamepad = true,
                "--dsu" if sub == "run" => dsu_server = true,
                "--virtual-kind" if sub == "run" => {
                    index += 1;
                    let value = args
                        .get(index)
                        .ok_or("--virtual-kind requires `switch`, `xbox360`, or `ds4`.")?;
                    virtual_kind = joypair::config::VirtualGamepadKind::parse(value)
                        .ok_or("Invalid --virtual-kind (use `switch`, `xbox360`, or `ds4`).")?;
                    virtual_gamepad = true;
                }
                "--sleep-on-exit" if sub == "run" => direct_sleep_on_exit = true,
                "--adapter" if matches!(sub.as_str(), "run" | "bind" | "restore") => {
                    index += 1;
                    let value = args
                        .get(index)
                        .filter(|v| !v.is_empty())
                        .ok_or("--adapter requires an adapter ID, path fragment, or VID:PID.")?;
                    adapter = Some(value.clone());
                }
                "--seconds" if sub == "run" => {
                    index += 1;
                    seconds = args
                        .get(index)
                        .ok_or("--seconds requires a number.")?
                        .parse::<u64>()
                        .map_err(|_| "Invalid --seconds value.")?;
                }
                other => return Err(format!("Unexpected argument: {other}")),
            }
            index += 1;
        }
        return Ok(Some(Options {
            action,
            id: None,
            seconds,
            virtual_gamepad,
            virtual_kind,
            dsu_server,
            direct_subaction: Some(sub.clone()),
            direct_pair,
            direct_sleep_on_exit,
            adapter,
        }));
    }

    let needs_id = matches!(action.as_str(), "pair" | "remove");
    let mut index = 1;
    let id = if needs_id {
        let value = args
            .get(index)
            .filter(|v| !v.starts_with('-') && !v.is_empty())
            .ok_or("This command requires the full device ID from scan.")?
            .clone();
        index += 1;
        Some(value)
    } else {
        None
    };
    let mut seconds = match action.as_str() {
        "scan" => 15,
        "input" => 30,
        _ => 60,
    };
    let mut confirmed = false;
    let mut virtual_gamepad = false;
    let mut virtual_kind = joypair::config::VirtualGamepadKind::default();
    let mut dsu_server = false;
    while index < args.len() {
        match args[index].as_str() {
            "--seconds" if action != "watch" => {
                index += 1;
                seconds = args
                    .get(index)
                    .ok_or("--seconds requires a number.")?
                    .parse::<u64>()
                    .map_err(|_| "Invalid --seconds value.")?;
                if !(1..=300).contains(&seconds) {
                    return Err("--seconds must be between 1 and 300.".into());
                }
            }
            "--confirm" if action == "remove" => confirmed = true,
            "--virtual" if action == "input" => virtual_gamepad = true,
            "--dsu" if action == "input" => dsu_server = true,
            "--virtual-kind" if action == "input" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or("--virtual-kind requires `switch`, `xbox360`, or `ds4`.")?;
                virtual_kind = joypair::config::VirtualGamepadKind::parse(value)
                    .ok_or("Invalid --virtual-kind (use `switch`, `xbox360`, or `ds4`).")?;
                virtual_gamepad = true;
            }
            other => return Err(format!("Unexpected argument: {other}")),
        }
        index += 1;
    }
    if action == "remove" && !confirmed {
        return Err(
            "Removal forgets the saved pairing. Add --confirm to explicitly authorize it.".into(),
        );
    }
    Ok(Some(Options {
        action,
        id,
        seconds,
        virtual_gamepad,
        virtual_kind,
        dsu_server,
        direct_subaction: None,
        direct_pair: false,
        direct_sleep_on_exit: false,
        adapter: None,
    }))
}

fn run_input(options: Options) -> Result<(), String> {
    use joypair::input::{InputService, InputSettings};

    let settings = InputSettings {
        monitoring: true,
        virtual_gamepad: options.virtual_gamepad,
        virtual_gamepad_kind: options.virtual_kind,
        dsu_server: options.dsu_server,
        ..InputSettings::default()
    };
    let service = InputService::start(settings);
    println!(
        "JoyPair {}. Reading controller input. Press Ctrl+C to stop.",
        env!("CARGO_PKG_VERSION")
    );
    let start = Instant::now();
    let mut last_print = Instant::now() - Duration::from_secs(1);
    while start.elapsed() < Duration::from_secs(options.seconds) {
        if last_print.elapsed() >= Duration::from_secs(1) {
            print_input_snapshot(&service.snapshot());
            last_print = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn print_input_snapshot(snapshot: &joypair::input::InputSnapshot) {
    if !snapshot.supported {
        println!(
            "Input monitoring is unavailable: {}",
            snapshot.error.as_deref().unwrap_or("Windows required")
        );
        return;
    }
    println!(
        "\nmonitoring={} virtual={} driver={} controllers={} outputs={}",
        snapshot.monitoring,
        snapshot.virtual_gamepad,
        snapshot.driver_available,
        snapshot.controllers.len(),
        snapshot.outputs.len()
    );
    if let Some(error) = &snapshot.error {
        println!("error: {error}");
    }
    for controller in &snapshot.controllers {
        let pressed = controller.buttons.pressed();
        println!(
            "{} | {} | battery {}/8{} | stick L({:+.2},{:+.2}) R({:+.2},{:+.2}) | buttons: {}",
            controller.kind.label(),
            controller.link.label(),
            controller.battery,
            if controller.charging { " charging" } else { "" },
            controller.left_stick.x,
            controller.left_stick.y,
            controller.right_stick.x,
            controller.right_stick.y,
            if pressed.is_empty() {
                "none".to_string()
            } else {
                pressed.join(", ")
            }
        );
        if let Some(imu) = controller.imu {
            println!(
                "  imu accel={:?} gyro={:?} (uncalibrated)",
                imu.accel, imu.gyro
            );
        }
    }
    for output in &snapshot.outputs {
        println!(
            "gamepad: {} ({}): {}",
            output.label,
            if output.plugged {
                "plugged"
            } else {
                "not plugged"
            },
            output.detail.as_deref().unwrap_or("")
        );
    }
}

fn print_snapshot(snapshot: &Snapshot) {
    println!("Bluetooth adapter: {}", snapshot.adapter);
    println!(
        "\nScanning: {} | pending operation: {} | devices: {}",
        snapshot.scanning,
        snapshot.busy.as_deref().unwrap_or("none"),
        snapshot.devices.len()
    );
    for device in &snapshot.devices {
        let link = match device.bluetooth_connected {
            Some(true) => "Bluetooth link: connected",
            Some(false) => "Bluetooth link: disconnected",
            None => "Bluetooth link: unknown",
        };
        println!(
            "{} | {} | {} | {}\n  ID: {}",
            device.name,
            if device.paired {
                "paired"
            } else {
                "not paired"
            },
            link,
            device.hid_status,
            device.id
        );
    }
    println!("HID availability is interface evidence, not proof of live input reports.");
}

fn run_direct(options: Options) -> Result<(), String> {
    use joypair::direct_hci::{self, DirectHciEvent, firmware, hci::HciHost};
    use joypair::input::{
        ControllerInput, InputSettings, Link, VirtualGamepadSink, apply_parsed_report,
    };
    use std::collections::BTreeMap;

    match options.direct_subaction.as_deref() {
        Some("adapters") => {
            let adapters = direct_hci::list_adapters()?;
            if adapters.is_empty() {
                println!("No USB/HCI Bluetooth adapters detected.");
                return Ok(());
            }
            println!("Detected Bluetooth adapters ({}):", adapters.len());
            for (i, a) in adapters.iter().enumerate() {
                let kind_tag = match a.is_external {
                    Some(true) => " [external]",
                    Some(false) => " [built-in]",
                    None => "",
                };
                println!(
                    "  [{}] {}{} | {:04X}:{:04X} | ready={} | {}\n      id: {}",
                    i, a.label, kind_tag, a.vid, a.pid, a.direct_ready, a.driver_hint, a.id
                );
                if let Some(inst) = &a.instance_id {
                    println!("      instance: {inst}");
                }
            }
            if cfg!(windows) && adapters.len() == 1 && !adapters[0].direct_ready {
                println!(
                    "\nTip: Only one Bluetooth adapter is present. For best UX, plug in a dedicated\nUSB Bluetooth dongle and bind only that dongle to WinUSB so your built-in\nWindows Bluetooth (headphones, mice, keyboards) stays untouched."
                );
            }
            Ok(())
        }
        Some("bind") | Some("restore") => {
            #[cfg(windows)]
            {
                let bind = options.direct_subaction.as_deref() == Some("bind");
                let adapters = direct_hci::list_adapters()?;
                let chosen = if let Some(wanted) = options.adapter.as_deref() {
                    adapters
                        .into_iter()
                        .find(|a| {
                            a.id.to_ascii_lowercase().contains(&wanted.to_ascii_lowercase())
                                || a.instance_id
                                    .as_deref()
                                    .is_some_and(|i| i.eq_ignore_ascii_case(wanted))
                                || format!("{:04x}:{:04x}", a.vid, a.pid)
                                    .eq_ignore_ascii_case(wanted)
                        })
                        .ok_or_else(|| format!("No Bluetooth adapter matching '{wanted}' found."))?
                } else {
                    adapters
                        .into_iter()
                        .find(|a| if bind { !a.direct_ready } else { a.direct_ready })
                        .ok_or_else(|| {
                            if bind {
                                "No Windows Bluetooth (BTHUSB) adapter available to bind.".to_string()
                            } else {
                                "No WinUSB-bound Bluetooth adapter found to restore.".to_string()
                            }
                        })?
                };
                let instance_id = chosen
                    .instance_id
                    .as_deref()
                    .ok_or("Selected adapter does not expose a Windows PnP instance ID.")?;
                let op = if bind {
                    direct_hci::driver_winusb::DriverOp::BindWinUsb
                } else {
                    direct_hci::driver_winusb::DriverOp::RestoreWindowsBluetooth
                };
                let res = direct_hci::driver_winusb::run_driver_op(op, instance_id)?;
                println!("{}", res.message);
                Ok(())
            }
            #[cfg(target_os = "linux")]
            {
                let bind = options.direct_subaction.as_deref() == Some("bind");
                let adapters = direct_hci::list_adapters()?;
                let chosen = if let Some(wanted) = options.adapter.as_deref() {
                    adapters
                        .into_iter()
                        .find(|a| {
                            a.id.eq_ignore_ascii_case(wanted)
                                || format!("{:04x}:{:04x}", a.vid, a.pid)
                                    .eq_ignore_ascii_case(wanted)
                        })
                        .ok_or_else(|| format!("No Linux Bluetooth adapter matching '{wanted}' found."))?
                } else {
                    adapters
                        .into_iter()
                        .next()
                        .ok_or_else(|| "No Linux Bluetooth adapters found under /sys/class/bluetooth.".to_string())?
                };
                let msg = direct_hci::transport_linux::set_adapter_power(&chosen.id, !bind)?;
                println!("{msg}");
                Ok(())
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                Err("`direct bind` and `direct restore` are supported on Windows and Linux.".into())
            }
        }
        Some("run") => {
            use joypair::input::encode_hd_rumble;

            let (mut transport, info) = direct_hci::open_transport(options.adapter.as_deref())?;
            println!(
                "Direct HCI opened: {} ({:04X}:{:04X})",
                info.label, info.vid, info.pid
            );
            let fw_note = firmware::ensure_adapter_firmware(transport.as_mut(), &info, &[])?;
            println!("{fw_note}");

            let mut host = HciHost::new(options.direct_pair);
            host.start(transport.as_mut())?;

            let settings = InputSettings {
                monitoring: true,
                virtual_gamepad: options.virtual_gamepad,
                virtual_gamepad_kind: options.virtual_kind,
                dsu_server: options.dsu_server,
                ..InputSettings::default()
            };
            let mut pads = VirtualGamepadSink::new();
            if options.virtual_gamepad
                && !pads.driver_available()
                && let Some(err) = pads.error()
            {
                println!("Warning: {err}");
            }
            let mut controllers: BTreeMap<direct_hci::BdAddr, ControllerInput> = BTreeMap::new();
            let start = Instant::now();
            let mut last_print = Instant::now() - Duration::from_secs(1);

            loop {
                host.step(transport.as_mut(), 10)?;
                let events: Vec<_> = host.drain_events().collect();
                for event in events {
                    match event {
                        DirectHciEvent::AdapterReady { local_addr } => {
                            println!(
                                "Direct HCI ready on {local_addr} (saved controllers: {}, pairing={}).",
                                host.store().len(),
                                options.direct_pair
                            );
                            if options.direct_pair {
                                println!("Hold SYNC on a Joy-Con to pair, or press a normal button on an already-paired Joy-Con.");
                            } else {
                                println!("Passive Page Scan active. Press a normal button on a paired Joy-Con to wake.");
                            }
                        }
                        DirectHciEvent::ControllerConnected {
                            addr,
                            kind,
                            reconnect_ms,
                        } => {
                            if let Some(ms) = reconnect_ms {
                                println!("Connected: {} ({addr}) in {ms} ms.", kind.label());
                            } else {
                                println!("Connected: {} ({addr}).", kind.label());
                            }
                            controllers.entry(addr).or_insert_with(|| ControllerInput {
                                key: format!("direct-hci:{addr}"),
                                kind,
                                link: Link::Bluetooth,
                                battery: 0,
                                charging: false,
                                buttons: Default::default(),
                                left_stick: Default::default(),
                                right_stick: Default::default(),
                                imu: None,
                            });
                        }
                        DirectHciEvent::ControllerIdentified { addr, kind } => {
                            if let Some(entry) = controllers.get_mut(&addr) {
                                entry.kind = kind;
                            }
                        }
                        DirectHciEvent::SetupComplete { .. } => {}
                        DirectHciEvent::ControllerDisconnected { addr, reason } => {
                            println!("Disconnected: {addr} (reason=0x{reason:02X}).");
                            controllers.remove(&addr);
                        }
                        DirectHciEvent::PairingStored { addr, .. } => {
                            println!("Saved link key for {addr} (persists across reboots).");
                        }
                        DirectHciEvent::InputReport { addr, kind, report } => {
                            let entry = controllers.entry(addr).or_insert_with(|| ControllerInput {
                                key: format!("direct-hci:{addr}"),
                                kind,
                                link: Link::Bluetooth,
                                battery: 0,
                                charging: false,
                                buttons: Default::default(),
                                left_stick: Default::default(),
                                right_stick: Default::default(),
                                imu: None,
                            });
                            entry.kind = kind;
                            apply_parsed_report(entry, report);
                        }
                        DirectHciEvent::RawHidReport { addr, kind, report } => {
                            if options.virtual_gamepad {
                                let key = format!("direct-hci:{addr}");
                                let uniq = addr.to_string();
                                pads.push_raw_hid_report(
                                    true,
                                    settings.virtual_gamepad_kind,
                                    &key,
                                    kind,
                                    &uniq,
                                    &report,
                                );
                            }
                        }
                        DirectHciEvent::Log(msg) => println!("{msg}"),
                    }
                }

                let list: Vec<ControllerInput> = controllers.values().cloned().collect();
                pads.sync(options.virtual_gamepad, &settings, &list);

                for (key, motors) in pads.take_rumble_updates() {
                    if let Some(addr_str) = key.strip_prefix("direct-hci:")
                        && let Some(addr) = direct_hci::BdAddr::parse(addr_str)
                    {
                        let _ = host.send_rumble(transport.as_mut(), addr, encode_hd_rumble(motors));
                    }
                }
                for (key, report) in pads.take_raw_hid_outputs() {
                    if let Some(addr_str) = key.strip_prefix("direct-hci:")
                        && let Some(addr) = direct_hci::BdAddr::parse(addr_str)
                    {
                        let _ = host.send_raw_hid_output(transport.as_mut(), addr, &report);
                    }
                }

                if !list.is_empty() && last_print.elapsed() >= Duration::from_secs(1) {
                    last_print = Instant::now();
                    for c in &list {
                        let pressed = c.buttons.pressed();
                        println!(
                            "{} | batt {}/8 | L({:+.2},{:+.2}) R({:+.2},{:+.2}) | buttons: {}",
                            c.kind.label(),
                            c.battery,
                            c.left_stick.x,
                            c.left_stick.y,
                            c.right_stick.x,
                            c.right_stick.y,
                            if pressed.is_empty() {
                                "none".to_string()
                            } else {
                                pressed.join(", ")
                            }
                        );
                    }
                }

                if options.seconds > 0 && start.elapsed() >= Duration::from_secs(options.seconds) {
                    if options.direct_sleep_on_exit {
                        let _ = host.sleep_all(transport.as_mut());
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    break;
                }
            }
            Ok(())
        }
        _ => Err("direct requires `adapters` or `run`.".into()),
    }
}

fn execute(options: Options) -> Result<(), String> {
    if options.action == "direct" {
        return run_direct(options);
    }
    if !cfg!(any(windows, target_os = "linux")) {
        return Err("JoyPair Bluetooth operations require Windows 11 or Linux.".into());
    }
    if options.action == "input" {
        return run_input(options);
    }
    let service = BluetoothService::start();
    let command = match options.action.as_str() {
        "pair" => Some(Command::Pair(options.id.clone().unwrap())),
        "remove" => Some(Command::Unpair(options.id.clone().unwrap())),
        _ => None,
    };
    let operation = command.is_some();
    // Let discovery publish the requested ID before issuing a mutating command.
    let mut command = command;
    let mut operation_started = false;
    let start = Instant::now();
    let mut last = None;
    println!(
        "JoyPair {}. Press Ctrl+C to stop.",
        env!("CARGO_PKG_VERSION")
    );
    loop {
        for event in service.drain_events() {
            match event {
                Event::Snapshot(snapshot) => {
                    if !snapshot.supported {
                        return Err("Bluetooth backend is unavailable.".into());
                    }
                    if command.is_some()
                        && snapshot
                            .devices
                            .iter()
                            .any(|d| Some(&d.id) == options.id.as_ref())
                    {
                        service.send(command.take().unwrap())?;
                    }
                    if snapshot.busy.is_some() {
                        operation_started = true;
                    }
                    let completed = operation_started && snapshot.busy.is_none();
                    let reached_state = options.id.as_ref().is_some_and(|id| {
                        snapshot.devices.iter().any(|d| {
                            &d.id == id
                                && if options.action == "pair" {
                                    d.paired
                                } else {
                                    !d.paired
                                }
                        })
                    });
                    if last.as_ref() != Some(&snapshot) {
                        print_snapshot(&snapshot);
                        last = Some(snapshot);
                    }
                    if operation && completed {
                        return if reached_state {
                            Ok(())
                        } else {
                            Err("Operation finished but the requested pairing state wasn't observed. Check the log and scan again.".into())
                        };
                    }
                }
                Event::Error(error) => return Err(error),
                Event::Notice(message) => println!("{message}"),
                #[cfg(target_os = "linux")]
                Event::BluezBondRemoved(address) => println!("Removed old BlueZ pairing for {address}."),
                #[cfg(target_os = "linux")]
                Event::NewBluezPairing(_) => {}
            }
        }
        if options.action != "watch" && start.elapsed() >= Duration::from_secs(options.seconds) {
            return if operation {
                Err(if command.is_some() {
                    "The requested controller wasn't discovered before the deadline. Wake it, scan again, and copy its current full ID.".into()
                } else {
                    "The CLI observation deadline expired. Pairing outcome may still be pending; scan again before retrying. No pairing was automatically removed.".into()
                })
            } else {
                Ok(())
            };
        }
        // This drains a local event channel, not Bluetooth enumeration.
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    if let Some(code) = joypair::direct_hci::driver_winusb::maybe_handle_internal_cli_args() {
        return std::process::ExitCode::from(code as u8);
    }
    #[cfg(target_os = "linux")]
    if let Some(code) = joypair::direct_hci::transport_linux::maybe_handle_internal_cli_args() {
        return std::process::ExitCode::from(code as u8);
    }

    let _logging = joypair::diagnostics::init();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match parse(&args) {
        Ok(None) => {
            print!("{HELP}");
            std::process::ExitCode::SUCCESS
        }
        Ok(Some(options)) => match execute(options) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("Error: {error}");
                tracing::error!(%error, "CLI command failed");
                std::process::ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("Error: {error}\n\n{HELP}");
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn removal_requires_explicit_confirmation() {
        assert!(parse(&args(&["remove", "id"])).is_err());
        assert!(parse(&args(&["remove", "id", "--confirm"])).is_ok());
        assert!(parse(&args(&["pair", "id", "--confirm"])).is_err());
    }
    #[test]
    fn rejects_bad_deadlines_and_unknown_arguments() {
        for value in ["0", "301", "no", "-1"] {
            assert!(parse(&args(&["scan", "--seconds", value])).is_err());
        }
        assert!(parse(&args(&["scan", "--seconds"])).is_err());
        assert!(parse(&args(&["watch", "--seconds", "5"])).is_err());
        assert!(parse(&args(&["connect", "id"])).is_err());
        assert!(parse(&args(&["pair", "id", "--virtual"])).is_err());
        assert!(parse(&args(&["input", "--virtual", "--seconds", "5"])).is_ok());
        assert!(parse(&args(&["input", "--confirm"])).is_err());
    }
    #[test]
    fn parses_quoted_id_and_help() {
        assert_eq!(
            parse(&args(&["pair", "Bluetooth id", "--seconds", "90"])).unwrap(),
            Some(Options {
                action: "pair".into(),
                id: Some("Bluetooth id".into()),
                seconds: 90,
                virtual_gamepad: false,
                virtual_kind: joypair::config::VirtualGamepadKind::default(),
                dsu_server: false,
                direct_subaction: None,
                direct_pair: false,
                direct_sleep_on_exit: false,
                adapter: None,
            })
        );
        assert_eq!(parse(&[]).unwrap(), None);
    }
    #[test]
    fn parses_direct_subcommands() {
        let adapters = parse(&args(&["direct", "adapters"])).unwrap().unwrap();
        assert_eq!(adapters.action, "direct");
        assert_eq!(adapters.direct_subaction.as_deref(), Some("adapters"));

        let run = parse(&args(&[
            "direct",
            "run",
            "--pair",
            "--virtual",
            "--seconds",
            "15",
            "--adapter",
            "0bda:b850",
            "--sleep-on-exit",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(run.direct_subaction.as_deref(), Some("run"));
        assert!(run.direct_pair);
        assert!(run.virtual_gamepad);
        assert!(run.direct_sleep_on_exit);
        assert_eq!(run.seconds, 15);
        assert_eq!(run.adapter.as_deref(), Some("0bda:b850"));

        assert!(parse(&args(&["direct"])).is_err());
        assert!(parse(&args(&["direct", "adapters", "--pair"])).is_err());
    }
}
