//! Linux `/dev/hidraw` controller input reader and `/dev/uhid` + `/dev/uinput` +
//! Cemuhook DSU virtual gamepad backend.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

use crate::config::VirtualGamepadKind;

use super::{
    ControllerInput, ControllerKind, GamepadOutput, GamepadState, InputCommand, InputSettings,
    InputSnapshot, Link, apply_parsed_report,
    ds4::{Ds4Frame, micros_to_ds4_timestamp},
    dsu::{DSU_DEFAULT_PORT, DsuServer, DsuSlotState, slot_from_gamepad},
    imu::{GyroCalibrator, ImuReading},
    mapping,
    protocol::{NEUTRAL_RUMBLE, NINTENDO_VENDOR_ID, parse_standard_report},
    rumble::{RumbleMotors, encode_hd_rumble},
    uhid_linux::{UhidDualShock4, UhidSwitchNative, is_uhid_accessible},
    uinput_linux::{UinputXbox360, is_uinput_accessible},
};

const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const PUBLISH_INTERVAL: Duration = Duration::from_millis(33);
const FAILED_RETRY: Duration = Duration::from_secs(5);
const RUMBLE_KEEPALIVE: Duration = Duration::from_millis(180);

struct OpenHidraw {
    file: File,
    writable: bool,
    input: ControllerInput,
    packet: u8,
    opened_at: Instant,
    got_full_report: bool,
    fallback_init_sent: bool,
}

struct HidrawCandidate {
    dev_path: PathBuf,
    key: String,
    kind: ControllerKind,
    link: Link,
}

/// Background worker for Linux Standard Bluetooth / USB `InputService` reading
/// `/dev/hidraw*` passively (compatible with Linux kernel `hid-nintendo`).
pub(super) fn run(
    shared: Arc<Mutex<InputSnapshot>>,
    commands: Receiver<InputCommand>,
    mut settings: InputSettings,
) {
    let mut pads = VirtualPads::new();
    let mut devices: HashMap<String, OpenHidraw> = HashMap::new();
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
            scan_hidraw(&mut devices, &mut failed, &mut device_error);
        }

        let mut disconnected = Vec::new();
        let mut buffer = [0u8; 128];
        for (key, device) in devices.iter_mut() {
            // If Linux hid-nintendo didn't put the device in 0x30 mode within 500 ms
            // and we have write access, nudge it into 0x30 full report + IMU mode.
            if !device.got_full_report
                && !device.fallback_init_sent
                && device.writable
                && device.opened_at.elapsed() >= Duration::from_millis(500)
            {
                device.fallback_init_sent = true;
                for (subcmd, arg) in [(0x40u8, 0x01u8), (0x03, 0x30)] {
                    let mut out = [0u8; 49];
                    out[0] = 0x01;
                    out[1] = device.packet & 0x0F;
                    device.packet = device.packet.wrapping_add(1);
                    out[2..10].copy_from_slice(&NEUTRAL_RUMBLE);
                    out[10] = subcmd;
                    out[11] = arg;
                    let _ = device.file.write(&out);
                }
            }

            for _ in 0..8 {
                match device.file.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(length) => {
                        if let Some(parsed) =
                            parse_standard_report(device.input.kind, &buffer[..length])
                        {
                            device.got_full_report = true;
                            apply_parsed_report(&mut device.input, parsed);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        device_error = Some(format!("Controller input read failed: {err}"));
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
        // In Standard BlueZ mode on Linux, SwitchNative UHID would duplicate the
        // already-native BlueZ hidraw device; only create Xbox 360 / DS4 virtual pads.
        let effective_virtual =
            settings.virtual_gamepad && settings.virtual_gamepad_kind != VirtualGamepadKind::SwitchNative;
        pads.sync(effective_virtual, &settings, &controllers);

        for (key, motors) in pads.take_rumble_updates() {
            if let Some(device) = devices.get_mut(&key)
                && device.writable
            {
                let mut report = [0u8; 10];
                report[0] = 0x10;
                report[1] = device.packet & 0x0F;
                device.packet = device.packet.wrapping_add(1);
                report[2..10].copy_from_slice(&encode_hd_rumble(motors));
                let _ = device.file.write(&report);
            }
        }

        if last_publish.elapsed() >= PUBLISH_INTERVAL {
            publish_snapshot(&shared, &settings, &pads, &devices, &device_error);
            last_publish = Instant::now();
        }
        thread::sleep(Duration::from_millis(4));
    }
}

fn scan_hidraw(
    devices: &mut HashMap<String, OpenHidraw>,
    failed: &mut HashMap<String, Instant>,
    error: &mut Option<String>,
) {
    let candidates = enumerate_hidraw_candidates();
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
        let open_res = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&candidate.dev_path)
            .map(|f| (f, true))
            .or_else(|_| {
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&candidate.dev_path)
                    .map(|f| (f, false))
            });
        match open_res {
            Ok((file, writable)) => {
                failed.remove(&candidate.key);
                *error = None;
                devices.insert(
                    candidate.key.clone(),
                    OpenHidraw {
                        file,
                        writable,
                        input: ControllerInput {
                            key: candidate.key.clone(),
                            kind: candidate.kind,
                            link: candidate.link,
                            battery: 0,
                            charging: false,
                            buttons: Default::default(),
                            left_stick: Default::default(),
                            right_stick: Default::default(),
                            imu: None,
                        },
                        packet: 0,
                        opened_at: Instant::now(),
                        got_full_report: false,
                        fallback_init_sent: false,
                    },
                );
            }
            Err(err) => {
                failed.insert(candidate.key.clone(), Instant::now());
                *error = Some(format!(
                    "Couldn't open {} ({}): {err}. Check udev permissions for Nintendo hidraw devices.",
                    candidate.kind.label(),
                    candidate.dev_path.display()
                ));
            }
        }
    }
}

fn enumerate_hidraw_candidates() -> Vec<HidrawCandidate> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/hidraw") else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("hidraw") {
            continue;
        }
        let uevent_path = entry.path().join("device").join("uevent");
        let Ok(uevent) = fs::read_to_string(&uevent_path) else {
            continue;
        };
        let Some(parsed) = parse_hid_uevent(&uevent) else {
            continue;
        };
        // Never open JoyPair's own virtual UHID devices!
        if parsed.phys.starts_with("joypair/") {
            continue;
        }
        if parsed.vendor != NINTENDO_VENDOR_ID {
            continue;
        }
        let Some(kind) = ControllerKind::from_product_id(parsed.product)
            .or_else(|| ControllerKind::from_product_name(&parsed.name))
        else {
            continue;
        };
        let dev_path = Path::new("/dev").join(&name);
        let key = if !parsed.uniq.is_empty() {
            format!("hidraw:{}:{}", kind.label(), parsed.uniq)
        } else {
            format!("hidraw:{}:{}", kind.label(), name)
        };
        found.push(HidrawCandidate {
            dev_path,
            key,
            kind,
            link: match parsed.bus {
                0x05 => Link::Bluetooth,
                0x03 => Link::Usb,
                _ => Link::Unknown,
            },
        });
    }
    found.sort_by_key(|c| (kind_order(c.kind), c.key.clone()));
    found
}

#[derive(Debug, PartialEq, Eq)]
struct HidUevent {
    bus: u16,
    vendor: u16,
    product: u16,
    name: String,
    phys: String,
    uniq: String,
}

fn parse_hid_uevent(text: &str) -> Option<HidUevent> {
    let mut bus = 0u16;
    let mut vendor = 0u16;
    let mut product = 0u16;
    let mut has_id = false;
    let mut name = String::new();
    let mut phys = String::new();
    let mut uniq = String::new();
    for line in text.lines() {
        if let Some(val) = line.strip_prefix("HID_ID=") {
            let parts: Vec<&str> = val.split(':').collect();
            if parts.len() == 3 {
                bus = u16::from_str_radix(parts[0].trim(), 16).ok()?;
                vendor = u16::from_str_radix(parts[1].trim(), 16).ok()?;
                product = u16::from_str_radix(parts[2].trim(), 16).ok()?;
                has_id = true;
            }
        } else if let Some(val) = line.strip_prefix("HID_NAME=") {
            name = val.trim().to_string();
        } else if let Some(val) = line.strip_prefix("HID_PHYS=") {
            phys = val.trim().to_string();
        } else if let Some(val) = line.strip_prefix("HID_UNIQ=") {
            uniq = val.trim().to_string();
        }
    }
    has_id.then_some(HidUevent {
        bus,
        vendor,
        product,
        name,
        phys,
        uniq,
    })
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
    devices: &HashMap<String, OpenHidraw>,
    error: &Option<String>,
) {
    let mut controllers: Vec<ControllerInput> = devices
        .values()
        .map(|device| device.input.clone())
        .collect();
    controllers.sort_by_key(|input| (kind_order(input.kind), input.key.clone()));
    if let Ok(mut snapshot) = shared.lock() {
        *snapshot = InputSnapshot {
            supported: true,
            monitoring: settings.monitoring,
            virtual_gamepad: settings.virtual_gamepad,
            virtual_gamepad_kind: settings.virtual_gamepad_kind,
            dsu_server: settings.dsu_server,
            dsu_status: pads.dsu_status(),
            merge_joycons: settings.merge_joycons,
            swap_ab_xy: settings.swap_ab_xy,
            driver_available: pads.driver_available,
            controllers,
            outputs: pads.outputs(),
            error: pads.error().or_else(|| error.clone()),
            notice: None,
        };
    }
}

// -----------------------------------------------------------------------------
// Linux VirtualPads: /dev/uhid (SwitchNative & DS4) + /dev/uinput (Xbox 360) + DSU
// -----------------------------------------------------------------------------

enum VirtualTarget {
    Xbox360(UinputXbox360),
    DualShock4(UhidDualShock4),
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
            Self::Xbox360(_) => "Virtual Xbox 360 (/dev/uinput)",
            Self::DualShock4(_) => "Virtual DualShock 4 + Gyro (/dev/uhid)",
        }
    }

    fn poll_rumble(&mut self) -> RumbleMotors {
        match self {
            Self::Xbox360(t) => t.poll_rumble(),
            Self::DualShock4(t) => t.poll_rumble(),
        }
    }
}

struct DesiredOutput {
    target_key: String,
    label: String,
    seed: String,
    source_keys: Vec<String>,
    link: Link,
    battery: u8,
    charging: bool,
    capture: bool,
    state: GamepadState,
    imu: Option<ImuReading>,
}

pub(crate) struct VirtualPads {
    pub(crate) driver_available: bool,
    uhid_available: bool,
    uinput_available: bool,
    connect_error: Option<String>,
    targets: HashMap<String, VirtualTarget>,
    native_targets: HashMap<String, UhidSwitchNative>,
    labels: HashMap<String, String>,
    // Buttons and axes, motion present, and touchpad click in the last report.
    states: HashMap<String, (GamepadState, bool, bool)>,
    calibrators: HashMap<String, GyroCalibrator>,
    last_rumble: HashMap<String, (RumbleMotors, Instant)>,
    rumble_queue: Vec<(String, RumbleMotors)>,
    raw_output_queue: Vec<(String, Vec<u8>)>,
    dsu: DsuServer,
    started_at: Instant,
    last_kind: VirtualGamepadKind,
    last_probe: Instant,
}

impl VirtualPads {
    pub(crate) fn new() -> Self {
        let mut pads = Self {
            driver_available: false,
            uhid_available: false,
            uinput_available: false,
            connect_error: None,
            targets: HashMap::new(),
            native_targets: HashMap::new(),
            labels: HashMap::new(),
            states: HashMap::new(),
            calibrators: HashMap::new(),
            last_rumble: HashMap::new(),
            rumble_queue: Vec::new(),
            raw_output_queue: Vec::new(),
            dsu: DsuServer::new(DSU_DEFAULT_PORT),
            started_at: Instant::now(),
            last_kind: VirtualGamepadKind::default(),
            last_probe: Instant::now() - Duration::from_secs(10),
        };
        pads.refresh_driver_availability(pads.last_kind);
        pads
    }

    fn refresh_driver_availability(&mut self, kind: VirtualGamepadKind) {
        self.last_kind = kind;
        self.last_probe = Instant::now();
        let uhid = is_uhid_accessible();
        let uinput = is_uinput_accessible();
        self.uhid_available = uhid.is_ok();
        self.uinput_available = uinput.is_ok();
        match kind {
            VirtualGamepadKind::SwitchNative | VirtualGamepadKind::DualShock4 => {
                self.driver_available = self.uhid_available;
                self.connect_error = uhid.err();
            }
            VirtualGamepadKind::Xbox360 => {
                self.driver_available = self.uinput_available;
                self.connect_error = uinput.err();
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

    pub(crate) fn take_raw_hid_outputs(&mut self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut self.raw_output_queue)
    }

    pub(crate) fn outputs(&self) -> Vec<GamepadOutput> {
        let mut outputs: Vec<GamepadOutput> = self
            .targets
            .iter()
            .map(|(key, target)| GamepadOutput {
                label: self.labels.get(key).cloned().unwrap_or_else(|| key.clone()),
                plugged: true,
                detail: Some(target.detail().into()),
            })
            .collect();
        for (key, native) in &self.native_targets {
            outputs.push(GamepadOutput {
                label: self
                    .labels
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| native.kind().label().to_string()),
                plugged: true,
                detail: Some("Native Switch HID (/dev/uhid, HD Rumble + Gyro)".into()),
            });
        }
        outputs.sort_by(|left, right| left.label.cmp(&right.label));
        outputs
    }

    /// Forward a raw inbound Direct HCI Joy-Con report (`0x21`/`0x30`/`0x3F`)
    /// into its `/dev/uhid` native Switch HID device when `SwitchNative` mode is active.
    pub(crate) fn push_raw_hid_report(
        &mut self,
        enabled: bool,
        kind_setting: VirtualGamepadKind,
        key: &str,
        controller_kind: ControllerKind,
        uniq: &str,
        report: &[u8],
    ) {
        if !enabled || kind_setting != VirtualGamepadKind::SwitchNative {
            return;
        }
        if !self.uhid_available {
            return;
        }
        let needs_create = self
            .native_targets
            .get(key)
            .is_none_or(|t| t.kind() != controller_kind);
        if needs_create {
            self.native_targets.remove(key);
            match UhidSwitchNative::create(controller_kind, uniq) {
                Ok(dev) => {
                    tracing::info!(
                        key = %key,
                        kind = controller_kind.label(),
                        uniq = %uniq,
                        "Created native Switch /dev/uhid controller"
                    );
                    self.labels
                        .insert(key.to_string(), controller_kind.label().to_string());
                    self.native_targets.insert(key.to_string(), dev);
                    self.connect_error = None;
                }
                Err(err) => {
                    tracing::warn!(key = %key, error = %err, "Failed to create /dev/uhid Switch controller");
                    self.connect_error = Some(err);
                    return;
                }
            }
        }
        if let Some(dev) = self.native_targets.get_mut(key) {
            if let Err(err) = dev.send_raw_input(report) {
                self.connect_error = Some(err);
            }
            for out in dev.poll_raw_outputs() {
                self.raw_output_queue.push((key.to_string(), out));
            }
        }
    }

    fn queue_rumble(&mut self, key: &str, motors: RumbleMotors, now: Instant) {
        let should_send = match self.last_rumble.get(key) {
            Some((prev, sent_at)) => {
                *prev != motors
                    || (motors.is_active() && now.duration_since(*sent_at) >= RUMBLE_KEEPALIVE)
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

    pub(crate) fn sync(
        &mut self,
        enabled: bool,
        settings: &InputSettings,
        controllers: &[ControllerInput],
    ) {
        if settings.virtual_gamepad_kind != self.last_kind
            || (!self.driver_available && self.last_probe.elapsed() >= Duration::from_secs(2))
        {
            self.refresh_driver_availability(settings.virtual_gamepad_kind);
        }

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

        // Update Cemuhook DSU UDP motion server (works independently of /dev/uhid & /dev/uinput).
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
        if !enabled {
            if !self.targets.is_empty() || !self.native_targets.is_empty() {
                self.targets.clear();
                self.native_targets.clear();
                self.labels.clear();
                self.states.clear();
            }
            self.stop_all_rumble(now);
            return;
        }

        let target_kind = settings.virtual_gamepad_kind;

        // Handle SwitchNative (/dev/uhid passthrough): prune disconnected devices and
        // drain kernel UHID_OUTPUT packets (SPI reads, LEDs, raw Nintendo HD Rumble).
        if target_kind == VirtualGamepadKind::SwitchNative {
            if !self.targets.is_empty() {
                self.targets.clear();
                self.states.clear();
                self.stop_all_rumble(now);
            }
            self.native_targets
                .retain(|key, _| active_keys.contains(key.as_str()));
            const PLAYER_LED_PATTERNS: [u8; 4] = [0x01, 0x03, 0x07, 0x0F];
            for (slot_idx, out) in desired.iter().enumerate() {
                let led_mask = PLAYER_LED_PATTERNS[slot_idx.min(3)];
                for src_key in &out.source_keys {
                    if let Some(dev) = self.native_targets.get_mut(src_key) {
                        dev.set_player_led_mask(led_mask);
                    }
                }
            }
            self.labels
                .retain(|key, _| self.native_targets.contains_key(key));
            for (key, dev) in &mut self.native_targets {
                for out in dev.poll_raw_outputs() {
                    self.raw_output_queue.push((key.clone(), out));
                }
            }
            return;
        }

        // Switching away from SwitchNative: drop any native UHID devices.
        if !self.native_targets.is_empty() {
            self.native_targets.clear();
        }

        if !self.driver_available {
            return;
        }

        let desired_keys: HashSet<&str> =
            desired.iter().map(|out| out.target_key.as_str()).collect();
        self.targets.retain(|key, target| {
            desired_keys.contains(key.as_str()) && target.kind() == target_kind
        });
        self.labels
            .retain(|key, _| self.targets.contains_key(key));
        self.states
            .retain(|key, _| self.targets.contains_key(key));
        self.last_rumble
            .retain(|key, _| active_keys.contains(key.as_str()));

        let ds4_timestamp = micros_to_ds4_timestamp(self.started_at.elapsed().as_micros());

        for out in desired {
            self.labels.insert(out.target_key.clone(), out.label.clone());
            if !self.targets.contains_key(&out.target_key) {
                let created = match target_kind {
                    VirtualGamepadKind::Xbox360 => {
                        UinputXbox360::create(&out.label).map(VirtualTarget::Xbox360)
                    }
                    VirtualGamepadKind::DualShock4 => {
                        UhidDualShock4::create(&out.seed, &out.label).map(VirtualTarget::DualShock4)
                    }
                    VirtualGamepadKind::SwitchNative => unreachable!(),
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
                    let state = (out.state, false, false);
                    if self.states.get(&out.target_key) != Some(&state) {
                        match x360.update(&out.state) {
                            Ok(()) => {
                                self.states.insert(out.target_key.clone(), state);
                            }
                            Err(err) => {
                                self.connect_error = Some(err);
                            }
                        }
                    }
                }
                VirtualTarget::DualShock4(ds4) => {
                    let state = (out.state, out.imu.is_some(), out.capture);
                    if out.imu.is_some() || self.states.get(&out.target_key) != Some(&state) {
                        let frame = Ds4Frame {
                            gamepad: out.state,
                            touchpad_click: out.capture,
                            battery: out.battery,
                            charging: out.charging,
                            imu: out.imu,
                            timestamp: ds4_timestamp,
                        };
                        match ds4.update(&frame) {
                            Ok(()) => {
                                self.states.insert(out.target_key.clone(), state);
                            }
                            Err(err) => {
                                self.connect_error = Some(err);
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

fn desired_outputs(
    settings: &InputSettings,
    controllers: &[ControllerInput],
    imu_readings: &HashMap<String, ImuReading>,
) -> Vec<DesiredOutput> {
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
            let primary = right.or(left);
            let imu = primary.and_then(|c| imu_readings.get(&c.key).copied());
            let battery = match (left, right) {
                (Some(l), Some(r)) => l.battery.min(r.battery),
                (Some(c), None) | (None, Some(c)) => c.battery,
                (None, None) => 0,
            };
            let charging = left.is_some_and(|c| c.charging) || right.is_some_and(|c| c.charging);
            let capture = left.is_some_and(|c| c.buttons.capture);
            let link = primary.map(|c| c.link).unwrap_or(Link::Bluetooth);
            let seed = primary.map(|c| c.key.clone()).unwrap_or_else(|| label.into());
            let mut source_keys = Vec::new();
            if let Some(l) = left {
                source_keys.push(l.key.clone());
            }
            if let Some(r) = right {
                source_keys.push(r.key.clone());
            }
            outputs.push(DesiredOutput {
                target_key: "merged-joycons".to_string(),
                label: label.to_string(),
                seed,
                source_keys,
                link,
                battery,
                charging,
                capture,
                state,
                imu,
            });
        }
        if let Some(pro) = pro {
            outputs.push(DesiredOutput {
                target_key: "pro-controller".to_string(),
                label: "Pro Controller".to_string(),
                seed: pro.key.clone(),
                source_keys: vec![pro.key.clone()],
                link: pro.link,
                battery: pro.battery,
                charging: pro.charging,
                capture: pro.buttons.capture,
                state: mapping::map_pro(pro, settings.swap_ab_xy),
                imu: imu_readings.get(&pro.key).copied(),
            });
        }
    } else {
        for (idx, controller) in controllers.iter().enumerate() {
            let state = mapping::map_single(controller, settings.swap_ab_xy);
            let label = if controllers
                .iter()
                .filter(|c| c.kind == controller.kind)
                .count()
                > 1
            {
                format!("{} #{}", controller.kind.label(), idx + 1)
            } else {
                controller.kind.label().to_string()
            };
            outputs.push(DesiredOutput {
                target_key: controller.key.clone(),
                label,
                seed: controller.key.clone(),
                source_keys: vec![controller.key.clone()],
                link: controller.link,
                battery: controller.battery,
                charging: controller.charging,
                capture: controller.buttons.capture,
                state,
                imu: imu_readings.get(&controller.key).copied(),
            });
        }
    }
    outputs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_hidraw_uevent_and_skips_joypair_virtual_phys() {
        let uevent = "\
DRIVER=nintendo
HID_ID=0005:0000057E:00002006
HID_NAME=Joy-Con (L)
HID_PHYS=b8:1e:a4:49:ca:d6
HID_UNIQ=94:58:cb:aa:bb:cc
";
        let parsed = parse_hid_uevent(uevent).unwrap();
        assert_eq!(parsed.bus, 0x05);
        assert_eq!(parsed.vendor, 0x057E);
        assert_eq!(parsed.product, 0x2006);
        assert_eq!(parsed.name, "Joy-Con (L)");
        assert_eq!(parsed.uniq, "94:58:cb:aa:bb:cc");
        assert!(!parsed.phys.starts_with("joypair/"));

        let virt = "HID_ID=0005:0000057E:00002006\nHID_PHYS=joypair/direct-hci/94:58:CB:AA:BB:CC\n";
        let parsed_virt = parse_hid_uevent(virt).unwrap();
        assert!(parsed_virt.phys.starts_with("joypair/"));
    }
}
