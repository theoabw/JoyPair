//! Linux Standard Bluetooth backend using BlueZ (`org.bluez`) over system D-Bus
//! and `/sys/class/hidraw` correlation. Leaves adapters and drivers untouched.

use std::{
    collections::{HashMap, HashSet},
    fs,
    sync::mpsc::{Receiver, Sender, TryRecvError},
    time::{Duration, Instant},
};

use zbus::{
    blocking::{Connection, Proxy},
    interface,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

use super::{
    AdapterState, AutoRepairPhase, Command, Device, Event, HidStatus, Snapshot,
    aggregate_adapter_states,
    auto_repair::{AutoRepair, Observation, Step},
    joycon_side, normalize_address,
};

const POLL_INTERVAL: Duration = Duration::from_millis(400);
const SCAN_DURATION: Duration = Duration::from_secs(12);

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

struct BluezState {
    adapter: AdapterState,
    powered_adapter_path: Option<String>,
    adapter_paths_by_address: HashMap<String, String>,
    powered_adapters: Vec<String>,
    discovering: bool,
    devices: Vec<Device>,
    device_addresses: HashMap<String, String>,
    device_adapters: HashMap<String, String>,
    live_rssi_devices: HashSet<String>,
}

pub(super) fn run(commands: Receiver<Command>, events: Sender<Event>, _auto_scan: bool) {
    let conn = match Connection::system() {
        Ok(conn) => conn,
        Err(err) => {
            let snap = Snapshot {
                supported: true,
                adapter: AdapterState::Unknown(format!("Couldn't connect to system D-Bus: {err}")),
                ..Snapshot::default()
            };
            let _ = events.send(Event::Snapshot(snap));
            let _ = events.send(Event::Error(format!(
                "Couldn't connect to Linux system D-Bus for BlueZ: {err}"
            )));
            return;
        }
    };

    let mut auto_repair = AutoRepair::new();
    let mut busy: Option<String> = None;
    let mut scan_until: Option<Instant> = None;
    let mut pairing_deadline: Option<Instant> = None;
    let mut pairing_adapter = None;
    let mut pause_discovery_until: Option<Instant> = None;
    let mut window_pair_attempts: HashMap<String, Instant> = HashMap::new();
    let mut started_discovery_on: Option<String> = None;
    let mut last_snapshot: Option<Snapshot> = None;
    let mut last_poll = Instant::now() - POLL_INTERVAL;
    let mut last_fast_wake_attempt: Option<Instant> = None;
    let mut deferred_bond_removals: HashSet<(String, String)> = HashSet::new();

    // On Linux BlueZ, GetManagedObjects already lists all paired controllers
    // immediately without running active BR/EDR inquiry on startup (which could
    // contend with waking Joy-Cons). Discovery only runs on "+ Pair Joy-Con" or Scan.

    'worker: loop {
        let mut should_poll = last_poll.elapsed() >= POLL_INTERVAL;

        loop {
            match commands.try_recv() {
                Ok(cmd) => {
                    should_poll = true;
                    match cmd {
                        Command::Shutdown => break 'worker,
                        Command::RemoveBondAfterDirectPairing { controller, adapter } => {
                            let controller = controller.filename_token().replace('-', "");
                            let adapter = adapter.filename_token().replace('-', "");
                            if let Ok(state) = query_bluez(&conn) {
                                for (address, path) in &state.adapter_paths_by_address {
                                    if state.devices.iter().any(|device| {
                                        device.paired
                                            && state.device_addresses.get(&device.id) == Some(&controller)
                                            && state.device_adapters.get(&device.id) == Some(path)
                                    }) {
                                        deferred_bond_removals.insert((address.clone(), controller.clone()));
                                    }
                                }
                            }
                            // The Direct HCI adapter may be absent from BlueZ until released.
                            deferred_bond_removals.insert((adapter, controller));
                        }
                        Command::DisconnectForDirectHci(ids, reply) => {
                            let mut failures = Vec::new();
                            for id in ids {
                                if let Err(error) = disconnect_device(&conn, &id) {
                                    failures.push(error);
                                }
                            }
                            let result = if failures.is_empty() {
                                Ok(())
                            } else {
                                Err(failures.join(" "))
                            };
                            let _ = reply.send(result);
                        }
                        Command::Scan => {
                            if pairing_deadline.is_some() {
                                continue;
                            }
                            match query_bluez(&conn) {
                                Ok(state) => {
                                    if let Some(adapter_path) = state.powered_adapter_path {
                                        if let Err(err) = start_discovery(&conn, &adapter_path) {
                                            let _ = events.send(Event::Error(err));
                                        } else {
                                            started_discovery_on = Some(adapter_path);
                                            scan_until = Some(Instant::now() + SCAN_DURATION);
                                        }
                                    } else {
                                        let _ = events.send(Event::Notice(
                                            "Bluetooth is off or unavailable. Turn on Bluetooth in KDE/system settings, then scan again.".into(),
                                        ));
                                    }
                                }
                                Err(err) => {
                                    let _ = events.send(Event::Error(err));
                                }
                            }
                        }
                        Command::BeginPairingWindow(secs) => {
                            let duration = Duration::from_secs(secs.max(10));
                            if pairing_deadline.is_some() {
                                pairing_deadline = Some(Instant::now() + duration);
                                continue;
                            }
                            let result = (|| {
                                let adapter_path = query_bluez(&conn)?
                                    .powered_adapter_path
                                    .ok_or("Bluetooth is off or unavailable. Turn on Bluetooth in system settings, then try again.")?;
                                let adapter = Proxy::new(
                                    &conn, "org.bluez", adapter_path.as_str(), "org.bluez.Adapter1",
                                ).map_err(|e| format!("Couldn't open BlueZ adapter: {e}"))?;
                                let pairable = adapter.get_property::<bool>("Pairable")
                                    .map_err(|e| format!("Couldn't read BlueZ pairable state: {e}"))?;
                                let _ = adapter.set_property("Connectable", true);
                                if !pairable {
                                    adapter.set_property("Pairable", true)
                                        .map_err(|error| format!("Couldn't enable BlueZ pairing: {error}"))?;
                                }
                                drop(adapter);
                                if let Err(error) = start_discovery(&conn, &adapter_path) {
                                    restore_pairable(&conn, Some((adapter_path, pairable)), &events);
                                    return Err(error);
                                }
                                started_discovery_on = Some(adapter_path.clone());
                                pairing_adapter = Some((adapter_path, pairable));
                                pairing_deadline = Some(Instant::now() + duration);
                                window_pair_attempts.clear();
                                pause_discovery_until = None;
                                Ok(())
                            })();
                            let _ = events.send(match result {
                                Ok(()) => Event::Notice("Hold the small SYNC button on your Joy-Con's rail until the lights cycle.".into()),
                                Err(error) => Event::Error(error),
                            });
                        }
                        Command::CancelPairingWindow => {
                            pairing_deadline = None;
                            window_pair_attempts.clear();
                            if let Some(adapter_path) = started_discovery_on.take() {
                                let _ = stop_discovery(&conn, &adapter_path);
                            }
                            restore_pairable(&conn, pairing_adapter.take(), &events);
                            tracing::info!("BlueZ pairing window cancelled");
                            let _ = events.send(Event::Notice("Pairing window ended.".into()));
                        }
                        Command::SetAutoRepair(enabled) => {
                            auto_repair.set_enabled(enabled);
                        }
                        Command::SetAutoPairAny(enabled) => {
                            auto_repair.set_auto_pair_any(enabled);
                        }
                        Command::Pair(id) => {
                            busy = Some(id.clone());
                            emit_busy(&conn, &mut last_snapshot, &auto_repair, &busy, pairing_deadline, &events);
                            if let Err(err) = pair_and_connect(&conn, &id, &events) {
                                tracing::error!(device = %id, error = %err, "BlueZ manual Pair failed");
                                let _ = events.send(Event::Error(err));
                            } else {
                                tracing::info!(device = %id, "BlueZ manual Pair succeeded");
                                let _ = events.send(Event::Notice("Joy-Con paired, bonded, and connected in BlueZ.".into()));
                            }
                            busy = None;
                        }
                        Command::Disconnect(id) => {
                            busy = Some(id.clone());
                            emit_busy(&conn, &mut last_snapshot, &auto_repair, &busy, pairing_deadline, &events);
                            if let Err(err) = disconnect_device(&conn, &id) {
                                tracing::error!(device = %id, error = %err, "BlueZ Disconnect failed");
                                let _ = events.send(Event::Error(err));
                            } else {
                                tracing::info!(device = %id, "BlueZ Disconnect succeeded");
                                let _ = events.send(Event::Notice("Disconnected controller (put Joy-Con to sleep).".into()));
                            }
                            busy = None;
                        }
                        Command::Unpair(id) => {
                            busy = Some(id.clone());
                            emit_busy(&conn, &mut last_snapshot, &auto_repair, &busy, pairing_deadline, &events);
                            if let Err(err) = remove_device(&conn, &id) {
                                tracing::error!(device = %id, error = %err, "BlueZ RemoveDevice failed");
                                let _ = events.send(Event::Error(err));
                            } else {
                                tracing::info!(device = %id, "BlueZ RemoveDevice succeeded");
                                let _ = events.send(Event::Notice("Removed controller pairing from BlueZ.".into()));
                            }
                            busy = None;
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'worker,
            }
        }

        if let Some(deadline) = pairing_deadline
            && Instant::now() >= deadline
        {
            pairing_deadline = None;
            window_pair_attempts.clear();
            if let Some(adapter_path) = started_discovery_on.take() {
                let _ = stop_discovery(&conn, &adapter_path);
            }
            restore_pairable(&conn, pairing_adapter.take(), &events);
            let _ = events.send(Event::Notice("Pairing window ended.".into()));
            should_poll = true;
        }

        if let Some(deadline) = scan_until
            && Instant::now() >= deadline
        {
            scan_until = None;
            if pairing_deadline.is_none()
                && let Some(adapter_path) = started_discovery_on.take()
            {
                let _ = stop_discovery(&conn, &adapter_path);
            }
            should_poll = true;
        }

        if should_poll {
            last_poll = Instant::now();
            match query_bluez(&conn) {
                Ok(mut state) => {
                    deferred_bond_removals.retain(|(adapter, controller)| {
                        let Some(path) = state.adapter_paths_by_address.get(adapter).cloned() else {
                            return true;
                        };
                        if !state.powered_adapters.contains(&path) {
                            return true;
                        }
                        remove_bond_after_direct_pairing(
                            &conn, &mut state, controller, &path, &events,
                        )
                    });
                    // On BlueZ 5.8x, Adapter1.Connectable can default to false, which turns
                    // Page Scan off and blocks sleeping Joy-Cons from waking on a button press.
                    // Ensure Connectable=true whenever at least one Joy-Con is paired.
                    if state.devices.iter().any(|d| d.paired)
                        && let Some(adapter_path) = state.powered_adapter_path.as_deref()
                        && let Ok(adapter) = Proxy::new(
                            &conn,
                            "org.bluez",
                            adapter_path,
                            "org.bluez.Adapter1",
                        )
                        && adapter.get_property::<bool>("Connectable").ok() == Some(false)
                        && adapter.set_property("Connectable", true).is_ok()
                    {
                        tracing::info!(adapter = %adapter_path, "Enabled BlueZ Adapter1.Connectable=true for Joy-Con wakes");
                    }

                    // Keep discovery active while the bounded "+ Pair Joy-Con" window is open,
                    // except during the brief post-pair quiet window so hid-nintendo finishes
                    // reading SPI calibration without inquiry contention.
                    let discovery_paused = pause_discovery_until
                        .is_some_and(|until| Instant::now() < until);
                    if pairing_deadline.is_some()
                        && !discovery_paused
                        && !state.discovering
                        && busy.is_none()
                        && let Some((adapter_path, _)) = pairing_adapter.as_ref()
                        && start_discovery(&conn, adapter_path).is_ok()
                    {
                        started_discovery_on = Some(adapter_path.to_string());
                    }

                    // Check Linux Bluetooth Management API for Interlaced Fast Page Scan
                    // (`fast-connectable`) + `connectable`. Without `fast-connectable`, Realtek
                    // and similar adapters often miss sleeping Joy-Cons' short wake page bursts.
                    let mut bluez_fast_connectable = last_snapshot
                        .as_ref()
                        .and_then(|s| s.bluez_fast_connectable);
                    if let Some(adapter_path) = state.powered_adapter_path.as_deref()
                        && let Some(hci_idx) =
                            crate::direct_hci::transport_linux::parse_hci_index(adapter_path)
                    {
                        match crate::direct_hci::transport_linux::read_mgmt_settings(hci_idx) {
                            Ok((supported, current))
                                if (supported
                                    & crate::direct_hci::transport_linux::MGMT_SETTING_FAST_CONNECTABLE)
                                    != 0 =>
                            {
                                let mut enabled = (current
                                    & crate::direct_hci::transport_linux::MGMT_SETTING_FAST_CONNECTABLE)
                                    != 0
                                    && (current
                                        & crate::direct_hci::transport_linux::MGMT_SETTING_CONNECTABLE)
                                        != 0;
                                if !enabled
                                    && crate::direct_hci::transport_linux::has_cap_net_admin()
                                    && last_fast_wake_attempt
                                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
                                {
                                    last_fast_wake_attempt = Some(Instant::now());
                                    match crate::direct_hci::transport_linux::enable_bluez_fast_connectable(
                                        hci_idx,
                                    ) {
                                        Ok(()) => {
                                            tracing::info!(
                                                adapter = %adapter_path,
                                                "Enabled BlueZ connectable + fast-connectable (Interlaced Fast Page Scan)"
                                            );
                                            enabled = true;
                                        }
                                        Err(err) => {
                                            tracing::warn!(
                                                adapter = %adapter_path,
                                                error = %err,
                                                "Couldn't enable BlueZ fast-connectable"
                                            );
                                        }
                                    }
                                }
                                bluez_fast_connectable = Some(enabled);
                            }
                            Ok(_) => {
                                bluez_fast_connectable = None;
                            }
                            Err(_) => {}
                        }
                    } else {
                        bluez_fast_connectable = None;
                    }

                    let pairing_seconds_left = pairing_deadline.map(|d| {
                        d.saturating_duration_since(Instant::now()).as_secs() as u32
                    });
                    let observations: Vec<Observation> = state
                        .devices
                        .iter()
                        .map(|d| Observation {
                            device: d.clone(),
                            address: state.device_addresses.get(&d.id).cloned(),
                            present: Some(true),
                        })
                        .collect();
                    let mut snapshot = Snapshot {
                        devices: state.devices,
                        scanning: state.discovering || scan_until.is_some() || pairing_deadline.is_some(),
                        supported: true,
                        adapter: state.adapter,
                        auto_repair: auto_repair.enabled(),
                        auto_pair_any: auto_repair.auto_pair_any(),
                        auto_repair_phase: auto_repair.phase().clone(),
                        busy: busy.clone(),
                        pairing_seconds_left,
                        bluez_fast_connectable,
                    };

                    // Bounded "+ Pair Joy-Con" window: auto-pair any unpaired Joy-Con actively
                    // responding to inquiry (live RSSI) so stale cached entries don't timeout.
                    if pairing_deadline.is_some()
                        && busy.is_none()
                        && snapshot.adapter.allows_mutation()
                    {
                        let now = Instant::now();
                        if let Some(candidate) = snapshot.devices.iter().find(|d| {
                            !d.paired
                                && d.can_pair
                                && state.live_rssi_devices.contains(&d.id)
                                && pairing_adapter.as_ref().is_some_and(|(path, _)| {
                                    state.device_adapters.get(&d.id) == Some(path)
                                })
                                && window_pair_attempts
                                    .get(&d.id)
                                    .is_none_or(|t| now.duration_since(*t) >= Duration::from_secs(10))
                        }) {
                            let id = candidate.id.clone();
                            let name = candidate.name.clone();
                            tracing::info!(device = %id, name = %name, "Auto-pairing discovered BlueZ Joy-Con");
                            window_pair_attempts.insert(id.clone(), now);
                            busy = Some(id.clone());
                            snapshot.busy = busy.clone();
                            publish(&mut last_snapshot, snapshot.clone(), &events);
                            let res = pair_and_connect(&conn, &id, &events);
                            busy = None;
                            match res {
                                Ok(()) => {
                                    tracing::info!(device = %id, name = %name, "Auto-paired BlueZ Joy-Con");
                                    // Give hid-nintendo ~2.2s without active inquiry to complete SPI probe.
                                    if let Some(adapter_path) = started_discovery_on.take() {
                                        let _ = stop_discovery(&conn, &adapter_path);
                                    }
                                    pause_discovery_until = Some(Instant::now() + Duration::from_millis(2200));
                                    let _ = events.send(Event::Notice(format!(
                                        "Paired {name}! Hold SYNC on another controller or click Done pairing."
                                    )));
                                }
                                Err(err) => {
                                    tracing::error!(device = %id, name = %name, error = %err, "BlueZ auto-pair failed");
                                    let _ = events.send(Event::Error(err));
                                }
                            }
                            continue;
                        }
                    }

                    if let Some(req) = auto_repair.next(
                        &observations,
                        snapshot.adapter.allows_mutation(),
                        busy.is_some(),
                        Instant::now(),
                    ) {
                        busy = Some(req.id.clone());
                        snapshot.busy = busy.clone();
                        snapshot.auto_repair_phase = auto_repair.phase().clone();
                        publish(&mut last_snapshot, snapshot.clone(), &events);
                        let res = match AutoRepair::token_step(req.token) {
                            Step::Remove => remove_device(&conn, &req.id),
                            Step::Pair => pair_and_connect(&conn, &req.id, &events),
                        };
                        busy = None;
                        auto_repair.complete(req.token, res.is_ok());
                        if let Err(err) = res {
                            let _ = events.send(Event::Error(err));
                        }
                        continue;
                    }
                    snapshot.auto_repair_phase = auto_repair.phase().clone();
                    publish(&mut last_snapshot, snapshot, &events);
                }
                Err(err) => {
                    let snap = Snapshot {
                        devices: Vec::new(),
                        scanning: false,
                        supported: true,
                        adapter: AdapterState::Unknown(err),
                        auto_repair: auto_repair.enabled(),
                        auto_pair_any: auto_repair.auto_pair_any(),
                        auto_repair_phase: AutoRepairPhase::Off,
                        busy: None,
                        pairing_seconds_left: None,
                        bluez_fast_connectable: None,
                    };
                    publish(&mut last_snapshot, snap, &events);
                }
            }
        }

        std::thread::sleep(Duration::from_millis(50));
    }

    restore_pairable(&conn, pairing_adapter, &events);
    if let Some(adapter_path) = started_discovery_on {
        let _ = stop_discovery(&conn, &adapter_path);
    }
}

fn emit_busy(
    conn: &Connection,
    last_snapshot: &mut Option<Snapshot>,
    auto_repair: &AutoRepair,
    busy: &Option<String>,
    pairing_deadline: Option<Instant>,
    events: &Sender<Event>,
) {
    if let Ok(state) = query_bluez(conn) {
        let pairing_seconds_left = pairing_deadline
            .map(|d| d.saturating_duration_since(Instant::now()).as_secs() as u32);
        let snap = Snapshot {
            devices: state.devices,
            scanning: state.discovering || pairing_deadline.is_some(),
            supported: true,
            adapter: state.adapter,
            auto_repair: auto_repair.enabled(),
            auto_pair_any: auto_repair.auto_pair_any(),
            auto_repair_phase: auto_repair.phase().clone(),
            busy: busy.clone(),
            pairing_seconds_left,
            bluez_fast_connectable: last_snapshot.as_ref().and_then(|s| s.bluez_fast_connectable),
        };
        publish(last_snapshot, snap, events);
    }
}

fn publish(last_snapshot: &mut Option<Snapshot>, snapshot: Snapshot, events: &Sender<Event>) {
    if last_snapshot.as_ref() != Some(&snapshot) {
        *last_snapshot = Some(snapshot.clone());
        let _ = events.send(Event::Snapshot(snapshot));
    }
}

fn query_bluez(conn: &Connection) -> Result<BluezState, String> {
    let proxy = Proxy::new(
        conn,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .map_err(|e| format!("Couldn't create BlueZ ObjectManager proxy: {e}"))?;

    let objects: ManagedObjects = proxy
        .call("GetManagedObjects", &())
        .map_err(|e| format!("BlueZ isn't reachable (is bluetooth.service running?): {e}"))?;

    let mut adapter_states = Vec::new();
    let mut powered_adapters: Vec<String> = Vec::new();
    let mut adapter_paths_by_address = HashMap::new();
    let mut discovering = false;

    for (path, ifaces) in &objects {
        if let Some(props) = ifaces.get("org.bluez.Adapter1") {
            if let Some(address) = prop_str(props, "Address").and_then(|a| normalize_address(&a)) {
                adapter_paths_by_address.insert(address, path.as_str().to_string());
            }
            let powered = prop_bool(props, "Powered").unwrap_or(false);
            let is_disc = prop_bool(props, "Discovering").unwrap_or(false);
            if is_disc {
                discovering = true;
            }
            if powered {
                adapter_states.push(AdapterState::On);
                powered_adapters.push(path.as_str().to_string());
            } else {
                adapter_states.push(AdapterState::Off);
            }
        }
    }
    // Sort deterministically (hci0, hci1, ...) so multi-adapter systems don't flip
    // between adapters on every D-Bus HashMap iteration.
    powered_adapters.sort_by(|a, b| {
        let ka = (
            crate::direct_hci::transport_linux::parse_hci_index(a).unwrap_or(u16::MAX),
            a.as_str(),
        );
        let kb = (
            crate::direct_hci::transport_linux::parse_hci_index(b).unwrap_or(u16::MAX),
            b.as_str(),
        );
        ka.cmp(&kb)
    });

    let hidraw_addrs = present_hidraw_bt_addresses();
    let mut devices = Vec::new();
    let mut device_addresses = HashMap::new();
    let mut device_adapters = HashMap::new();
    let mut live_rssi_devices = HashSet::new();

    for (path, ifaces) in &objects {
        let Some(props) = ifaces.get("org.bluez.Device1") else {
            continue;
        };
        let name = prop_str(props, "Name")
            .or_else(|| prop_str(props, "Alias"))
            .unwrap_or_default();
        let Some(side) = joycon_side(&name) else {
            continue;
        };
        let paired = prop_bool(props, "Paired").unwrap_or(false);
        let connected = prop_bool(props, "Connected");
        let addr_norm = prop_str(props, "Address").and_then(|a| normalize_address(&a));
        let hid_status = match addr_norm.as_deref() {
            Some(addr) if hidraw_addrs.contains(addr) => HidStatus::Available,
            Some(_) => HidStatus::Unavailable,
            None => HidStatus::Unknown,
        };
        let id = path.as_str().to_string();
        if props.contains_key("RSSI") {
            live_rssi_devices.insert(id.clone());
        }
        if let Some(addr) = addr_norm {
            device_addresses.insert(id.clone(), addr);
        }
        if let Some(adapter) = prop_object_path(props, "Adapter") {
            device_adapters.insert(id.clone(), adapter);
        }
        devices.push(Device {
            id,
            name: name.trim().to_string(),
            side,
            paired,
            can_pair: !paired,
            bluetooth_connected: connected,
            hid_status,
        });
    }

    devices.sort_by(|a, b| (a.side, !a.paired, &a.id).cmp(&(b.side, !b.paired, &b.id)));

    // Prefer the powered adapter that actually owns paired Joy-Cons, falling back
    // deterministically to the lowest-index powered adapter (typically hci0).
    let powered_adapter_path = powered_adapters
        .iter()
        .find(|adapter| {
            devices
                .iter()
                .any(|d| d.paired && device_adapters.get(&d.id) == Some(*adapter))
        })
        .or_else(|| powered_adapters.first())
        .cloned();

    Ok(BluezState {
        adapter: aggregate_adapter_states(&adapter_states),
        powered_adapter_path,
        adapter_paths_by_address,
        powered_adapters,
        discovering,
        devices,
        device_addresses,
        device_adapters,
        live_rssi_devices,
    })
}

fn present_hidraw_bt_addresses() -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
        return set;
    };
    for entry in entries.flatten() {
        let uevent_path = entry.path().join("device").join("uevent");
        let Ok(text) = fs::read_to_string(&uevent_path) else {
            continue;
        };
        let mut is_joypair_virtual = false;
        let mut uniq = None;
        for line in text.lines() {
            if let Some(phys) = line.strip_prefix("HID_PHYS=")
                && phys.trim().starts_with("joypair/")
            {
                is_joypair_virtual = true;
            }
            if let Some(u) = line.strip_prefix("HID_UNIQ=") {
                uniq = normalize_address(u);
            }
        }
        if !is_joypair_virtual
            && let Some(addr) = uniq
        {
            set.insert(addr);
        }
    }
    set
}

fn restore_pairable(conn: &Connection, original: Option<(String, bool)>, events: &Sender<Event>) {
    if let Some((path, false)) = original
        && let Err(error) = Proxy::new(conn, "org.bluez", path.as_str(), "org.bluez.Adapter1")
            .and_then(|adapter| adapter.set_property("Pairable", false).map_err(Into::into))
    {
        let message = format!("Couldn't restore BlueZ pairable state on {path}: {error}");
        tracing::warn!("{message}");
        let _ = events.send(Event::Error(message));
    }
}

fn start_discovery(conn: &Connection, adapter_path: &str) -> Result<(), String> {
    let proxy = Proxy::new(conn, "org.bluez", adapter_path, "org.bluez.Adapter1")
        .map_err(|e| format!("Couldn't open BlueZ adapter {adapter_path}: {e}"))?;
    let mut filter: HashMap<&str, Value<'_>> = HashMap::new();
    filter.insert("Transport", Value::from("bredr"));
    let _ = proxy.call::<_, _, ()>("SetDiscoveryFilter", &(filter,));
    match proxy.call::<_, _, ()>("StartDiscovery", &()) {
        Ok(()) => Ok(()),
        Err(err) if err.to_string().contains("InProgress") => Ok(()),
        Err(err) => Err(format!("BlueZ StartDiscovery failed: {err}")),
    }
}

fn stop_discovery(conn: &Connection, adapter_path: &str) -> Result<(), String> {
    let proxy = Proxy::new(conn, "org.bluez", adapter_path, "org.bluez.Adapter1")
        .map_err(|e| format!("Couldn't open BlueZ adapter {adapter_path}: {e}"))?;
    let _ = proxy.call::<_, _, ()>("StopDiscovery", &());
    Ok(())
}

struct JoyPairBluezAgent;

#[interface(name = "org.bluez.Agent1")]
impl JoyPairBluezAgent {
    fn release(&self) {}

    fn request_confirmation(&self, _device: ObjectPath<'_>, _passkey: u32) {}

    fn request_authorization(&self, _device: ObjectPath<'_>) {}

    fn authorize_service(&self, _device: ObjectPath<'_>, _uuid: &str) {}

    fn cancel(&self) {}
}

fn pair_and_connect(
    conn: &Connection,
    device_path: &str,
    events: &Sender<Event>,
) -> Result<(), String> {
    let adapter_path = device_path
        .rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .ok_or_else(|| format!("Couldn't determine BlueZ adapter for {device_path}."))?;

    let adapter = Proxy::new(conn, "org.bluez", adapter_path.as_str(), "org.bluez.Adapter1")
        .map_err(|e| format!("Couldn't open BlueZ adapter {adapter_path}: {e}"))?;

    // Ensure Page Scan (Connectable) is enabled so sleeping Joy-Cons can wake on button press.
    if adapter.get_property::<bool>("Connectable").ok() == Some(false) {
        let _ = adapter.set_property("Connectable", true);
    }

    // BlueZ requires Adapter1.Pairable = true (kernel MGMT_SETTING_BONDABLE) so
    // SSP Just Works negotiates General Bonding instead of non-bonded pairing
    // (which BlueZ's input plugin rejects with "Rejected connection from !bonded device").
    let prev_pairable = adapter.get_property::<bool>("Pairable").unwrap_or(false);
    if !prev_pairable {
        if let Err(err) = adapter.set_property("Pairable", true) {
            tracing::warn!(adapter = %adapter_path, error = %err, "Couldn't set BlueZ Adapter1.Pairable=true");
        } else {
            // Give bluetoothd a brief moment to apply MGMT_OP_SET_BONDABLE.
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    // Register a temporary NoInputNoOutput agent for SSP Just Works confirmation.
    const AGENT_PATH: &str = "/org/joypair/bluez_agent";
    let agent_registered = conn
        .object_server()
        .at(AGENT_PATH, JoyPairBluezAgent)
        .is_ok()
        && Proxy::new(conn, "org.bluez", "/org/bluez", "org.bluez.AgentManager1")
            .and_then(|mgr| {
                mgr.call::<_, _, ()>(
                    "RegisterAgent",
                    &(ObjectPath::from_static_str_unchecked(AGENT_PATH), "NoInputNoOutput"),
                )
            })
            .is_ok();

    let result = (|| -> Result<(), String> {
        let dev = Proxy::new(conn, "org.bluez", device_path, "org.bluez.Device1")
            .map_err(|e| format!("Couldn't open BlueZ device {device_path}: {e}"))?;

        let already_paired = dev.get_property::<bool>("Paired").unwrap_or(false);
        let already_bonded = dev.get_property::<bool>("Bonded").unwrap_or(false);
        if already_paired && !already_bonded {
            let _ = dev.call::<_, _, ()>("Disconnect", &());
        }

        tracing::info!(device = %device_path, agent_registered, "Calling BlueZ Device1.Pair()");
        let new_pairing = match dev.call::<_, _, ()>("Pair", &()) {
            Ok(()) => !already_paired || !already_bonded,
            Err(zbus::Error::MethodError(name, _, _))
                if name.as_str() == "org.bluez.Error.AlreadyExists" =>
            {
                false
            }
            Err(error) => return Err(format!("BlueZ Pair failed: {error}")),
        };

        // Mark Trusted so BlueZ accepts normal-button wakes from this Joy-Con.
        if let Err(err) = dev.set_property("Trusted", true) {
            tracing::warn!(device = %device_path, error = %err, "Couldn't set BlueZ Device1.Trusted=true");
        }

        let bonded = dev.get_property::<bool>("Bonded").unwrap_or(true);
        if !bonded {
            return Err(
                "BlueZ paired without bonding (Bonded=no), so HID cannot attach. Remove the controller, hold SYNC again, and retry Pair."
                    .into(),
            );
        }

        tracing::info!(device = %device_path, "BlueZ Device1 bonded; calling Connect()");
        if let Err(err) = dev.call::<_, _, ()>("Connect", &()) {
            let msg = err.to_string();
            if !msg.contains("AlreadyConnected") {
                return Err(format!("BlueZ paired, but HID Connect failed: {msg}"));
            }
        }
        if new_pairing
            && dev
                .get_property::<String>("Name")
                .or_else(|_| dev.get_property::<String>("Alias"))
                .is_ok_and(|name| joycon_side(&name).is_some())
            && let Ok(address) = dev.get_property::<String>("Address")
            && let Some(addr) = crate::direct_hci::BdAddr::parse(&address)
        {
            let _ = events.send(Event::NewBluezPairing(addr));
        }
        Ok(())
    })();

    if agent_registered {
        if let Ok(mgr) = Proxy::new(conn, "org.bluez", "/org/bluez", "org.bluez.AgentManager1") {
            let _ = mgr.call::<_, _, ()>(
                "UnregisterAgent",
                &(ObjectPath::from_static_str_unchecked(AGENT_PATH),),
            );
        }
        let _ = conn
            .object_server()
            .remove::<JoyPairBluezAgent, _>(AGENT_PATH);
    }
    if !prev_pairable {
        let _ = adapter.set_property("Pairable", false);
    }

    result
}

fn disconnect_device(conn: &Connection, device_path: &str) -> Result<(), String> {
    let device = Proxy::new(conn, "org.bluez", device_path, "org.bluez.Device1")
        .map_err(|e| format!("Couldn't open BlueZ device {device_path}: {e}"))?;
    match device.call::<_, _, ()>("Disconnect", &()) {
        Ok(()) => Ok(()),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.bluez.Error.NotConnected" =>
        {
            Ok(())
        }
        Err(error) => Err(format!("BlueZ couldn't disconnect {device_path}: {error}")),
    }
}

/// Returns whether to retry once BlueZ finishes bringing the adapter up.
fn remove_bond_after_direct_pairing(
    conn: &Connection,
    state: &mut BluezState,
    address: &str,
    adapter_path: &str,
    events: &Sender<Event>,
) -> bool {
    let Some(index) = state.devices.iter().position(|device| {
        device.paired
            && device.bluetooth_connected != Some(true)
            && state.device_addresses.get(&device.id).map(String::as_str) == Some(address)
            && state.device_adapters.get(&device.id).map(String::as_str) == Some(adapter_path)
    }) else {
        return false;
    };
    let id = &state.devices[index].id;
    match remove_device_from_adapter(conn, adapter_path, id) {
        Ok(()) => {
            tracing::info!(device = %id, "Removed old BlueZ pairing after Instant Wake pairing");
            state.devices.remove(index);
            let _ = events.send(Event::BluezBondRemoved(address.to_owned()));
        }
        Err(zbus::Error::MethodError(name, _, _)) if name.as_str() == "org.bluez.Error.NotReady" => {
            return true;
        }
        Err(error) => {
            tracing::warn!(device = %id, %error, "Couldn't remove old BlueZ pairing");
            let _ = events.send(Event::Error(format!(
                "Paired in Instant Wake, but couldn't remove the old BlueZ pairing: {error}"
            )));
        }
    }
    false
}

fn remove_device(conn: &Connection, device_path: &str) -> Result<(), String> {
    let state = query_bluez(conn)?;
    let adapter_path = state
        .device_adapters
        .get(device_path)
        .cloned()
        .or_else(|| {
            // /org/bluez/hci0/dev_XX_... -> /org/bluez/hci0
            device_path.rsplit_once('/').map(|(parent, _)| parent.to_string())
        })
        .ok_or_else(|| format!("Couldn't determine BlueZ adapter for {device_path}."))?;

    remove_device_from_adapter(conn, &adapter_path, device_path)
        .map_err(|error| format!("BlueZ RemoveDevice failed: {error}"))
}

fn remove_device_from_adapter(
    conn: &Connection,
    adapter_path: &str,
    device_path: &str,
) -> Result<(), zbus::Error> {
    let adapter = Proxy::new(conn, "org.bluez", adapter_path, "org.bluez.Adapter1")?;
    let object = ObjectPath::try_from(device_path)?;
    adapter.call("RemoveDevice", &(object,))
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    props.get(key).and_then(|v| bool::try_from(v).ok())
}

fn prop_str(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| <&str>::try_from(v).ok().map(str::to_string))
}

fn prop_object_path(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    props.get(key).and_then(|v| match &**v {
        Value::ObjectPath(p) => Some(p.as_str().to_string()),
        _ => None,
    })
}
