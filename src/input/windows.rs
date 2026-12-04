//! Windows HID reader and ViGEmBus virtual gamepad output.

use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    rc::Rc,
    sync::{Arc, Mutex, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

use hidapi::{BusType, HidApi, HidDevice};
use vigem_client::{Client, Error as VigemError, TargetId, XGamepad, Xbox360Wired};

use super::{
    ControllerInput, ControllerKind, GamepadOutput, GamepadState, InputCommand, InputSettings,
    InputSnapshot, Link, mapping,
    protocol::{NEUTRAL_RUMBLE, NINTENDO_VENDOR_ID, parse_standard_report},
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
            pads.sync(false, &settings, &[]);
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
                            apply_report(&mut device.input, parsed);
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

        if last_publish.elapsed() >= PUBLISH_INTERVAL {
            publish_snapshot(&shared, &settings, &pads, &devices, &device_error);
            last_publish = Instant::now();
        }
        thread::sleep(Duration::from_millis(4));
    }
}

pub(crate) fn apply_report(input: &mut ControllerInput, parsed: super::ParsedReport) {
    input.battery = parsed.battery;
    input.charging = parsed.charging;
    input.buttons = parsed.buttons;
    if matches!(
        input.kind,
        ControllerKind::JoyConLeft | ControllerKind::ProController
    ) {
        input.left_stick = parsed.left_stick;
    }
    if matches!(
        input.kind,
        ControllerKind::JoyConRight | ControllerKind::ProController
    ) {
        input.right_stick = parsed.right_stick;
    }
    if parsed.imu.is_some() {
        input.imu = parsed.imu;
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

pub(crate) struct VirtualPads {
    client: Option<Rc<Client>>,
    pub(crate) driver_available: bool,
    connect_error: Option<String>,
    targets: HashMap<String, Xbox360Wired<Rc<Client>>>,
    states: HashMap<String, GamepadState>,
}

impl VirtualPads {
    pub(crate) fn new() -> Self {
        match Client::connect() {
            Ok(client) => Self {
                client: Some(Rc::new(client)),
                driver_available: true,
                connect_error: None,
                targets: HashMap::new(),
                states: HashMap::new(),
            },
            Err(error) => Self {
                client: None,
                driver_available: false,
                connect_error: Some(format!(
                    "ViGEmBus isn't available ({error}). Install the ViGEmBus driver to use virtual gamepads. Pairing and input monitoring don't need it."
                )),
                targets: HashMap::new(),
                states: HashMap::new(),
            },
        }
    }

    pub(crate) fn error(&self) -> Option<String> {
        self.connect_error.clone()
    }

    pub(crate) fn outputs(&self) -> Vec<GamepadOutput> {
        let mut outputs: Vec<GamepadOutput> = self
            .targets
            .keys()
            .map(|label| GamepadOutput {
                label: label.clone(),
                plugged: true,
                detail: Some("Virtual Xbox 360 controller".into()),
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
        if !enabled {
            if !self.targets.is_empty() {
                self.targets.clear();
                self.states.clear();
            }
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        let desired = desired_outputs(settings, controllers);
        let desired_labels: HashSet<&str> =
            desired.iter().map(|(label, _)| label.as_str()).collect();
        self.targets
            .retain(|label, _| desired_labels.contains(label.as_str()));
        self.states
            .retain(|label, _| desired_labels.contains(label.as_str()));

        for (label, state) in desired {
            if !self.targets.contains_key(&label) {
                let mut target = Xbox360Wired::new(client.clone(), TargetId::XBOX360_WIRED);
                if let Err(error) = target.plugin().and_then(|()| target.wait_ready()) {
                    self.connect_error = Some(format!(
                        "Couldn't create a virtual Xbox 360 controller: {error}"
                    ));
                    continue;
                }
                self.targets.insert(label.clone(), target);
                self.states.remove(&label);
            }
            let Some(target) = self.targets.get_mut(&label) else {
                continue;
            };
            if self.states.get(&label) == Some(&state) {
                continue;
            }
            let report = XGamepad {
                buttons: vigem_client::XButtons(state.buttons),
                left_trigger: state.left_trigger,
                right_trigger: state.right_trigger,
                thumb_lx: state.thumb_lx,
                thumb_ly: state.thumb_ly,
                thumb_rx: state.thumb_rx,
                thumb_ry: state.thumb_ry,
            };
            match target.update(&report) {
                Ok(()) => {
                    self.states.insert(label, state);
                }
                Err(error) if virtual_target_not_ready(&error) => {
                    // The target is plugged in but the driver is not accepting
                    // reports yet. Retry on a later input frame; this is normal
                    // for the first few updates after creation.
                }
                Err(error) => {
                    self.connect_error = Some(format!("Virtual controller update failed: {error}"));
                }
            }
        }
    }
}

fn virtual_target_not_ready(error: &VigemError) -> bool {
    match error {
        VigemError::TargetNotReady => true,
        // The ViGEmBus release used here can report "no more data" or a
        // generic device failure while the new target is still initializing.
        VigemError::WinError(259 | 31 | 55 | 1167) => true,
        _ => false,
    }
}

fn desired_outputs(
    settings: &InputSettings,
    controllers: &[ControllerInput],
) -> Vec<(String, GamepadState)> {
    let left = controllers
        .iter()
        .find(|input| input.kind == ControllerKind::JoyConLeft);
    let right = controllers
        .iter()
        .find(|input| input.kind == ControllerKind::JoyConRight);
    let pro = controllers
        .iter()
        .find(|input| input.kind == ControllerKind::ProController);
    let mut outputs = Vec::new();

    if settings.merge_joycons {
        if left.is_some() || right.is_some() {
            let state = mapping::map_merged(left, right, settings.swap_ab_xy);
            let label = match (left, right) {
                (Some(_), Some(_)) => "Merged Joy-Cons",
                (Some(_), None) => "Joy-Con (L)",
                (None, Some(_)) => "Joy-Con (R)",
                (None, None) => unreachable!(),
            };
            outputs.push((label.to_string(), state));
        }
        if let Some(pro) = pro {
            outputs.push((
                "Pro Controller".to_string(),
                mapping::map_pro(pro, settings.swap_ab_xy),
            ));
        }
    } else {
        for controller in controllers {
            let state = mapping::map_single(controller, settings.swap_ab_xy);
            outputs.push((controller.kind.label().to_string(), state));
        }
    }
    outputs
}
