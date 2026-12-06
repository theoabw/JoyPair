//! Windows HID reader and ViGEmBus virtual gamepad output.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    sync::{Arc, Mutex, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

use hidapi::{BusType, HidApi, HidDevice};
use vigem_client::Client;

use crate::config::VirtualGamepadKind;

use super::{
    ControllerInput, ControllerKind, GamepadOutput, GamepadState, InputCommand, InputSettings,
    InputSnapshot, Link, apply_parsed_report, desired_outputs,
    ds4::{
        Ds4Frame, micros_to_ds4_timestamp,
        win::{Ds4Target, X360Target},
    },
    dsu::{DSU_DEFAULT_PORT, DsuServer, DsuSlotState, slot_from_gamepad},
    imu::{GyroCalibrator, ImuReading},
    protocol::{NEUTRAL_RUMBLE, NINTENDO_VENDOR_ID, parse_standard_report},
    rumble::{RumbleMotors, encode_hd_rumble},
};

const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const PUBLISH_INTERVAL: Duration = Duration::from_millis(33);
const FAILED_RETRY: Duration = Duration::from_secs(5);

struct OpenDevice {
    handle: HidDevice,
    input: ControllerInput,
    packet: u8,
}

impl OpenDevice {
    fn new(handle: HidDevice, kind: ControllerKind, link: Link, key: String) -> Self {
        Self {
            handle,
            input: ControllerInput {
                key,
                kind,
                link,
                battery: 0,
                charging: false,
                buttons: Default::default(),
                left_stick: Default::default(),
                right_stick: Default::default(),
                imu: None,
            },
            packet: 0,
        }
    }
}

struct Candidate {
    path: CString,
    key: String,
    kind: ControllerKind,
    link: Link,
}

pub(super) fn run(
    shared: Arc<Mutex<InputSnapshot>>,
    commands: Receiver<InputCommand>,
    mut settings: InputSettings,
) {
    let mut api = match HidApi::new() {
        Ok(api) => api,
        Err(error) => {
            publish(
                &shared,
                &settings,
                false,
                None,
                Vec::new(),
                Vec::new(),
                Some(format!("Couldn't start the Windows HID API: {error}")),
                None,
            );
            return;
        }
    };
    let mut pads = VirtualPads::new();
    let mut devices: HashMap<String, OpenDevice> = HashMap::new();
    let mut failed: HashMap<String, Instant> = HashMap::new();
    let mut last_scan = Instant::now() - SCAN_INTERVAL;
    let mut last_publish = Instant::now();
    let mut force_scan = true;
    let mut device_error: Option<String> = None;

    loop {
        let mut commands_closed = false;
        loop {
            match commands.try_recv() {
                Ok(InputCommand::SetSettings(next)) => {
                    if next.monitoring != settings.monitoring {
                        force_scan = true;
                    }
                    settings = next;
                }
                Ok(InputCommand::Rescan) => {
                    force_scan = true;
                    failed.clear();
                    devices.clear();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    commands_closed = true;
                    break;
                }
            }
        }
        if commands_closed {
            return;
        }

        if !settings.monitoring {
            if !devices.is_empty() {
                devices.clear();
                device_error = None;
            }
            let inactive = InputSettings {
                dsu_server: false,
                ..settings
            };
            pads.sync(false, &inactive, &[]);
            if last_publish.elapsed() >= Duration::from_millis(250) {
                publish_snapshot(&shared, &settings, &pads, &devices, &device_error);
                last_publish = Instant::now();
            }
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        if force_scan || last_scan.elapsed() >= SCAN_INTERVAL {
            force_scan = false;
            last_scan = Instant::now();
            if let Err(error) = api.refresh_devices() {
                device_error = Some(format!("Couldn't refresh HID devices: {error}"));
            } else {
                scan(&api, &mut devices, &mut failed, &mut device_error);
            }
        }

        let mut disconnected = Vec::new();
        let mut buffer = [0u8; 128];
        for (key, device) in devices.iter_mut() {
            for _ in 0..8 {
                match device.handle.read_timeout(&mut buffer, 0) {
                    Ok(0) => break,
                    Ok(length) => {
                        if let Some(parsed) =
                            parse_standard_report(device.input.kind, &buffer[..length])
                        {
                            apply_parsed_report(&mut device.input, parsed);
                        }
                    }
                    Err(error) => {
                        let text = error.to_string();
                        if !text.is_empty() {
                            device_error = Some(format!("Controller input read failed: {text}"));
                        }
                        disconnected.push(key.clone());
                        break;
                    }
                }
            }
        }
        for key in disconnected {
            devices.remove(&key);
        }

        let controllers: Vec<ControllerInput> = devices
            .values()
            .map(|device| device.input.clone())
            .collect();
        pads.sync(settings.virtual_gamepad, &settings, &controllers);
        for (key, motors) in pads.take_rumble_updates() {
            if let Some(device) = devices.get_mut(&key) {
                let mut report = [0u8; 10];
                report[0] = 0x10;
                report[1] = device.packet & 0x0F;
                device.packet = device.packet.wrapping_add(1);
                report[2..10].copy_from_slice(&encode_hd_rumble(motors));
                let _ = device.handle.write(&report);
            }
        }

        if last_publish.elapsed() >= PUBLISH_INTERVAL {
            publish_snapshot(&shared, &settings, &pads, &devices, &device_error);
            last_publish = Instant::now();
        }
        thread::sleep(Duration::from_millis(4));
    }
}

fn scan(
    api: &HidApi,
    devices: &mut HashMap<String, OpenDevice>,
    failed: &mut HashMap<String, Instant>,
    error: &mut Option<String>,
) {
    let candidates = candidates(api);
    let available: HashSet<String> = candidates.iter().map(|c| c.key.clone()).collect();
    devices.retain(|key, _| available.contains(key));
    failed.retain(|key, _| available.contains(key));

    for candidate in candidates {
        if devices.contains_key(&candidate.key) {
            continue;
        }
        if failed
            .get(&candidate.key)
            .is_some_and(|last| last.elapsed() < FAILED_RETRY)
        {
            continue;
        }
        match open(api, &candidate, devices, error) {
            Ok(()) => {
                failed.remove(&candidate.key);
            }
            Err(failure) => {
                failed.insert(candidate.key.clone(), Instant::now());
                tracing::warn!(
                    device = %candidate.key,
                    error = %failure,
                    "Could not open controller input device"
                );
                *error = Some(failure);
            }
        }
    }
}

fn open(
    api: &HidApi,
    candidate: &Candidate,
    devices: &mut HashMap<String, OpenDevice>,
    error: &mut Option<String>,
) -> Result<(), String> {
    let handle = api
        .open_path(&candidate.path)
        .map_err(|failure| format!("Couldn't open {}: {failure}", candidate.kind.label()))?;
    handle
        .set_blocking_mode(false)
        .map_err(|failure| format!("Couldn't configure {}: {failure}", candidate.kind.label()))?;
    let mut device = OpenDevice::new(
        handle,
        candidate.kind,
        candidate.link,
        candidate.key.clone(),
    );
    if candidate.link == Link::Usb {
        usb_handshake(&device.handle)?;
    }
    init(&device.handle, &mut device.packet)?;
    tracing::info!(
        device = %candidate.key,
        kind = candidate.kind.label(),
        link = candidate.link.label(),
        "Controller input connected"
    );
    *error = None;
    devices.insert(candidate.key.clone(), device);
    Ok(())
}

fn usb_handshake(handle: &HidDevice) -> Result<(), String> {
    handle
        .set_blocking_mode(true)
        .map_err(|failure| format!("USB handshake setup failed: {failure}"))?;
    for step in [1u8, 2, 3, 2, 4] {
        let mut buffer = [0u8; 64];
        buffer[0] = 0x80;
        buffer[1] = step;
        handle
            .write(&buffer)
            .map_err(|failure| format!("USB handshake failed: {failure}"))?;
        let mut response = [0u8; 64];
        let _ = handle.read_timeout(&mut response, 100);
    }
    handle
        .set_blocking_mode(false)
        .map_err(|failure| format!("USB handshake cleanup failed: {failure}"))?;
    Ok(())
}

fn init(handle: &HidDevice, packet: &mut u8) -> Result<(), String> {
    // IMU on, vibration on, standard full input reports, then enable Fast Connect / SLEEP
    // (0x08 0x00, matching what the Switch sends on every connection).
    for (command_id, argument) in [(0x40u8, 0x01u8), (0x48, 0x01), (0x03, 0x30), (0x08, 0x00)] {
        send_subcommand(handle, packet, command_id, &[argument])?;
    }
    let mut buffer = [0u8; 64];
    let _ = handle.read_timeout(&mut buffer, 80);
    Ok(())
}

fn send_subcommand(
    handle: &HidDevice,
    packet: &mut u8,
    id: u8,
    argument: &[u8],
) -> Result<(), String> {
    let mut buffer = [0u8; 49];
    buffer[0] = 0x01;
    buffer[1] = *packet;
    *packet = (*packet + 1) & 0x0F;
    buffer[2..10].copy_from_slice(&NEUTRAL_RUMBLE);
    buffer[10] = id;
    buffer[11..11 + argument.len()].copy_from_slice(argument);
    handle
        .write(&buffer)
        .map_err(|failure| format!("Couldn't send controller command 0x{id:02X}: {failure}"))?;
    thread::sleep(Duration::from_millis(30));
    Ok(())
}

fn candidates(api: &HidApi) -> Vec<Candidate> {
    let mut found: Vec<Candidate> = Vec::new();
    for info in api.device_list() {
        if info.vendor_id() != NINTENDO_VENDOR_ID {
            continue;
        }
        let Some(kind) = ControllerKind::from_product_id(info.product_id()).or_else(|| {
            info.product_string()
                .and_then(ControllerKind::from_product_name)
        }) else {
            continue;
        };
        if info.usage_page() != 1 || !matches!(info.usage(), 0 | 4 | 5) {
            continue;
        }
        let key = format!("{}-{}", kind.label(), info.path().to_string_lossy());
        if found.iter().any(|candidate| candidate.key == key) {
            continue;
        }
        found.push(Candidate {
            path: info.path().to_owned(),
            key,
            kind,
            link: match info.bus_type() {
                BusType::Bluetooth => Link::Bluetooth,
                BusType::Usb => Link::Usb,
                _ => Link::Unknown,
            },
        });
    }
    found.sort_by_key(|candidate| (kind_order(candidate.kind), candidate.key.clone()));
    found
}

fn kind_order(kind: ControllerKind) -> u8 {
    match kind {
        ControllerKind::JoyConLeft => 0,
        ControllerKind::JoyConRight => 1,
        ControllerKind::ProController => 2,
    }
}

fn publish_snapshot(
    shared: &Arc<Mutex<InputSnapshot>>,
    settings: &InputSettings,
    pads: &VirtualPads,
    devices: &HashMap<String, OpenDevice>,
    error: &Option<String>,
) {
    let mut controllers: Vec<ControllerInput> = devices
        .values()
        .map(|device| device.input.clone())
        .collect();
    controllers.sort_by_key(|input| (kind_order(input.kind), input.key.clone()));
    let outputs = pads.outputs();
    publish(
        shared,
        settings,
        pads.driver_available,
        pads.dsu_status(),
        controllers,
        outputs,
        pads.error().or_else(|| error.clone()),
        None,
    );
}

fn publish(
    shared: &Arc<Mutex<InputSnapshot>>,
    settings: &InputSettings,
    driver_available: bool,
    dsu_status: Option<String>,
    controllers: Vec<ControllerInput>,
    outputs: Vec<GamepadOutput>,
    error: Option<String>,
    notice: Option<String>,
) {
    if let Ok(mut snapshot) = shared.lock() {
        *snapshot = InputSnapshot {
            supported: true,
            monitoring: settings.monitoring,
            virtual_gamepad: settings.virtual_gamepad,
            virtual_gamepad_kind: settings.virtual_gamepad_kind,
            dsu_server: settings.dsu_server,
            dsu_status,
            merge_joycons: settings.merge_joycons,
            swap_ab_xy: settings.swap_ab_xy,
            driver_available,
            controllers,
            outputs,
            error,
            notice,
        };
    }
}

const RUMBLE_KEEPALIVE: Duration = Duration::from_millis(180);

enum VirtualTarget {
    Xbox360(X360Target),
    DualShock4(Ds4Target),
}

impl VirtualTarget {
    fn kind(&self) -> VirtualGamepadKind {
        match self {
            Self::Xbox360(_) => VirtualGamepadKind::Xbox360,
            Self::DualShock4(_) => VirtualGamepadKind::DualShock4,
        }
    }

    fn detail(&self) -> &'static str {
        match self {
            Self::Xbox360(_) => "Virtual Xbox 360 controller",
            Self::DualShock4(_) => "Virtual DualShock 4 (gyro)",
        }
    }

    fn poll_rumble(&mut self) -> RumbleMotors {
        match self {
            Self::Xbox360(t) => t.poll_rumble(),
            Self::DualShock4(t) => t.poll_rumble(),
        }
    }
}

pub(crate) struct VirtualPads {
    pub(crate) driver_available: bool,
    connect_error: Option<String>,
    targets: HashMap<String, VirtualTarget>,
    labels: HashMap<String, String>,
    // Buttons/axes, IMU sample arrival time, and touchpad click in the last report.
    states: HashMap<String, (GamepadState, Option<Instant>, bool)>,
    ds4_counters: HashMap<String, u8>,
    ds4_last_ts_us: HashMap<String, u128>,
    calibrators: HashMap<String, GyroCalibrator>,
    last_rumble: HashMap<String, (RumbleMotors, Instant)>,
    rumble_queue: Vec<(String, RumbleMotors)>,
    dsu: DsuServer,
    started_at: Instant,
    last_probe: Instant,
}

impl VirtualPads {
    pub(crate) fn new() -> Self {
        let mut pads = Self {
            driver_available: false,
            connect_error: None,
            targets: HashMap::new(),
            labels: HashMap::new(),
            states: HashMap::new(),
            ds4_counters: HashMap::new(),
            ds4_last_ts_us: HashMap::new(),
            calibrators: HashMap::new(),
            last_rumble: HashMap::new(),
            rumble_queue: Vec::new(),
            dsu: DsuServer::new(DSU_DEFAULT_PORT),
            started_at: Instant::now(),
            last_probe: Instant::now() - Duration::from_secs(10),
        };
        pads.refresh_driver_availability();
        pads
    }

    fn refresh_driver_availability(&mut self) {
        self.last_probe = Instant::now();
        match Client::connect() {
            Ok(_client) => {
                self.driver_available = true;
                self.connect_error = None;
            }
            Err(error) => {
                self.driver_available = false;
                self.connect_error = Some(format!(
                    "ViGEmBus isn't available ({error}). Install the ViGEmBus driver to use virtual gamepads. Pairing, input monitoring, and DSU motion don't need it."
                ));
            }
        }
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.dsu.error().or_else(|| self.connect_error.clone())
    }

    pub(crate) fn dsu_status(&self) -> Option<String> {
        self.dsu.status_line()
    }

    pub(crate) fn take_rumble_updates(&mut self) -> Vec<(String, RumbleMotors)> {
        std::mem::take(&mut self.rumble_queue)
    }

    fn queue_rumble(&mut self, key: &str, motors: RumbleMotors, now: Instant) {
        let should_send = match self.last_rumble.get(key) {
            Some((prev, sent_at)) => {
                *prev != motors || (motors.is_active() && now.duration_since(*sent_at) >= RUMBLE_KEEPALIVE)
            }
            None => motors.is_active(),
        };
        if should_send {
            self.last_rumble.insert(key.to_string(), (motors, now));
            self.rumble_queue.push((key.to_string(), motors));
        }
    }

    fn stop_all_rumble(&mut self, now: Instant) {
        let active: Vec<String> = self
            .last_rumble
            .iter()
            .filter(|(_, (m, _))| m.is_active())
            .map(|(k, _)| k.clone())
            .collect();
        for key in active {
            self.last_rumble
                .insert(key.clone(), (RumbleMotors::OFF, now));
            self.rumble_queue.push((key, RumbleMotors::OFF));
        }
    }

    pub(crate) fn outputs(&self) -> Vec<GamepadOutput> {
        let mut outputs: Vec<GamepadOutput> = self
            .targets
            .iter()
            .map(|(key, target)| GamepadOutput {
                label: self
                    .labels
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| key.clone()),
                plugged: true,
                detail: Some(target.detail().into()),
            })
            .collect();
        outputs.sort_by(|left, right| left.label.cmp(&right.label));
        outputs
    }

    pub(crate) fn sync(
        &mut self,
        enabled: bool,
        settings: &InputSettings,
        controllers: &[ControllerInput],
    ) {
        // Keep per-controller gyro calibrators in sync with connected controllers.
        let active_keys: HashSet<&str> = controllers.iter().map(|c| c.key.as_str()).collect();
        self.calibrators
            .retain(|key, _| active_keys.contains(key.as_str()));

        let mut imu_readings: HashMap<String, ImuReading> = HashMap::new();
        let sample_time = Instant::now();
        for controller in controllers {
            if let Some(sample) = controller.imu {
                let cal = self.calibrators.entry(controller.key.clone()).or_default();
                if let Some(reading) = cal.process(controller.kind, sample, sample_time) {
                    imu_readings.insert(controller.key.clone(), reading);
                }
            }
        }

        let desired = desired_outputs(settings, controllers, &imu_readings);

        // Update Cemuhook DSU UDP motion server (works independently of ViGEmBus).
        self.dsu.set_enabled(settings.dsu_server);
        if self.dsu.is_listening() {
            let mut slots: [DsuSlotState; 4] = std::array::from_fn(|_| DsuSlotState::default());
            for (idx, out) in desired.iter().take(4).enumerate() {
                slots[idx] = slot_from_gamepad(
                    &out.seed,
                    idx as u8,
                    out.link,
                    out.battery,
                    out.charging,
                    out.capture,
                    out.state,
                    out.imu,
                );
            }
            self.dsu.poll_and_push(slots);
        }

        let now = Instant::now();
        if !self.driver_available && self.last_probe.elapsed() >= Duration::from_secs(2) {
            self.refresh_driver_availability();
        }
        if !enabled {
            if !self.targets.is_empty() {
                self.targets.clear();
                self.labels.clear();
                self.states.clear();
                self.ds4_counters.clear();
                self.ds4_last_ts_us.clear();
            }
            self.stop_all_rumble(now);
            return;
        }
        if !self.driver_available {
            return;
        }

        let target_kind = match settings.virtual_gamepad_kind {
            VirtualGamepadKind::DualShock4 => VirtualGamepadKind::DualShock4,
            VirtualGamepadKind::Xbox360 | VirtualGamepadKind::SwitchNative => {
                VirtualGamepadKind::Xbox360
            }
        };
        let desired_keys: HashSet<&str> =
            desired.iter().map(|out| out.target_key.as_str()).collect();
        self.targets.retain(|key, target| {
            desired_keys.contains(key.as_str()) && target.kind() == target_kind
        });
        self.labels
            .retain(|key, _| self.targets.contains_key(key));
        self.states
            .retain(|key, _| self.targets.contains_key(key));
        self.ds4_counters
            .retain(|key, _| self.targets.contains_key(key));
        self.ds4_last_ts_us
            .retain(|key, _| self.targets.contains_key(key));
        self.last_rumble
            .retain(|key, _| active_keys.contains(key.as_str()));

        for out in desired {
            self.labels.insert(out.target_key.clone(), out.label.clone());
            if !self.targets.contains_key(&out.target_key) {
                let created = match target_kind {
                    VirtualGamepadKind::Xbox360 | VirtualGamepadKind::SwitchNative => {
                        X360Target::connect_and_plugin()
                            .map(VirtualTarget::Xbox360)
                            .map_err(|error| {
                                format!("Couldn't create a virtual Xbox 360 controller: {error}")
                            })
                    }
                    VirtualGamepadKind::DualShock4 => Ds4Target::connect_and_plugin()
                        .map(VirtualTarget::DualShock4)
                        .map_err(|error| {
                            format!("Couldn't create a virtual DualShock 4 controller: {error}")
                        }),
                };
                match created {
                    Ok(target) => {
                        self.targets.insert(out.target_key.clone(), target);
                        self.states.remove(&out.target_key);
                        self.connect_error = None;
                    }
                    Err(msg) => {
                        self.connect_error = Some(msg);
                        continue;
                    }
                }
            }
            let Some(target) = self.targets.get_mut(&out.target_key) else {
                continue;
            };
            let rumble = target.poll_rumble();
            match target {
                VirtualTarget::Xbox360(x360) => {
                    let state = (out.state, None, false);
                    if self.states.get(&out.target_key) != Some(&state) {
                        match x360.update(&out.state) {
                            Ok(()) => {
                                self.states.insert(out.target_key.clone(), state);
                            }
                            Err(259 | 31 | 55 | 1167) => {}
                            Err(code) => {
                                self.connect_error = Some(format!(
                                    "Virtual Xbox 360 update failed (Win32 error {code})."
                                ));
                            }
                        }
                    }
                }
                VirtualTarget::DualShock4(ds4) => {
                    // Submit whenever buttons/sticks/touchpad change OR a new IMU
                    // sample arrives, using the sample's arrival timestamp so
                    // Steam/SDL integrates exact packet deltas without duplicate spam.
                    let state = (out.state, out.imu_at, out.capture);
                    if self.states.get(&out.target_key) != Some(&state) {
                        let ts_instant = out.imu_at.unwrap_or(now);
                        let raw_ts_us = ts_instant
                            .saturating_duration_since(self.started_at)
                            .as_micros();
                        let last_ts = self
                            .ds4_last_ts_us
                            .entry(out.target_key.clone())
                            .or_insert(0);
                        let ts_us = raw_ts_us.max(*last_ts);
                        let counter = self
                            .ds4_counters
                            .entry(out.target_key.clone())
                            .or_insert(0);
                        let frame = Ds4Frame {
                            gamepad: out.state,
                            touchpad_click: out.capture,
                            battery: out.battery,
                            charging: out.charging,
                            imu: out.imu,
                            timestamp: micros_to_ds4_timestamp(ts_us),
                            counter: *counter,
                        };
                        match ds4.update_ex(&frame) {
                            Ok(()) => {
                                *last_ts = ts_us;
                                *counter = counter.wrapping_add(1) & 0x3F;
                                self.states.insert(out.target_key.clone(), state);
                            }
                            Err(259 | 31 | 55 | 1167) => {}
                            Err(code) => {
                                self.connect_error = Some(format!(
                                    "Virtual DualShock 4 update failed (Win32 error {code})."
                                ));
                            }
                        }
                    }
                }
            }
            for key in &out.source_keys {
                self.queue_rumble(key, rumble, now);
            }
        }
    }
}
