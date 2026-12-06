//! Opt-in controller input monitoring and virtual gamepad output.
//!
//! Supported on Windows (Win32 HID + ViGEmBus + DSU) and Linux (`/dev/hidraw` +
//! `/dev/uhid` native Switch & DS4 + `/dev/uinput` Xbox 360 + DSU). The report
//! parser and gamepad mapping are platform-neutral and unit-tested on every host.

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub mod ds4;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub mod dsu;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub mod imu;
#[cfg(target_os = "linux")]
mod linux;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
mod mapping;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
mod protocol;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub mod rumble;
#[cfg(target_os = "linux")]
pub mod uhid_linux;
#[cfg(target_os = "linux")]
pub mod uinput_linux;
#[cfg(windows)]
mod windows;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender},
    },
    time::Instant,
};

pub use mapping::GamepadState;
pub(crate) use protocol::{ImuCalibration, StickCalibration};
pub use protocol::{
    Buttons, ControllerKind, ImuSample, Link, ParsedReport, Stick, parse_standard_report,
};
pub use rumble::{RumbleMotors, encode_hd_rumble};

use crate::config::{Config, VirtualGamepadKind};

#[derive(Clone, Debug, PartialEq)]
pub struct ControllerInput {
    /// Stable HID path used by the worker and by UI element ids.
    pub key: String,
    pub kind: ControllerKind,
    pub link: Link,
    /// 0, 2, 4, 6 or 8.
    pub battery: u8,
    pub charging: bool,
    pub buttons: Buttons,
    pub left_stick: Stick,
    pub right_stick: Stick,
    pub imu: Option<ImuSample>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GamepadOutput {
    pub label: String,
    pub plugged: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSettings {
    pub monitoring: bool,
    pub virtual_gamepad: bool,
    pub virtual_gamepad_kind: VirtualGamepadKind,
    pub dsu_server: bool,
    pub merge_joycons: bool,
    pub swap_ab_xy: bool,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            monitoring: false,
            virtual_gamepad: false,
            virtual_gamepad_kind: VirtualGamepadKind::default(),
            dsu_server: false,
            merge_joycons: true,
            swap_ab_xy: false,
        }
    }
}

impl InputSettings {
    pub fn from_config(config: &Config) -> Self {
        Self {
            monitoring: config.input_monitoring,
            virtual_gamepad: config.virtual_gamepad,
            virtual_gamepad_kind: config.virtual_gamepad_kind,
            dsu_server: config.dsu_server,
            merge_joycons: config.merge_joycons,
            swap_ab_xy: config.swap_ab_xy,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputSnapshot {
    pub supported: bool,
    pub monitoring: bool,
    pub virtual_gamepad: bool,
    pub virtual_gamepad_kind: VirtualGamepadKind,
    pub dsu_server: bool,
    pub dsu_status: Option<String>,
    pub merge_joycons: bool,
    pub swap_ab_xy: bool,
    pub driver_available: bool,
    pub controllers: Vec<ControllerInput>,
    pub outputs: Vec<GamepadOutput>,
    pub error: Option<String>,
    pub notice: Option<String>,
}

impl InputSnapshot {
    pub fn unsupported(settings: InputSettings) -> Self {
        Self {
            supported: false,
            monitoring: settings.monitoring,
            virtual_gamepad: settings.virtual_gamepad,
            virtual_gamepad_kind: settings.virtual_gamepad_kind,
            dsu_server: settings.dsu_server,
            dsu_status: None,
            merge_joycons: settings.merge_joycons,
            swap_ab_xy: settings.swap_ab_xy,
            driver_available: false,
            controllers: Vec::new(),
            outputs: Vec::new(),
            error: Some("Input monitoring is available on Windows 11 only.".into()),
            notice: None,
        }
    }

    pub fn empty(settings: InputSettings) -> Self {
        Self {
            supported: true,
            monitoring: settings.monitoring,
            virtual_gamepad: settings.virtual_gamepad,
            virtual_gamepad_kind: settings.virtual_gamepad_kind,
            dsu_server: settings.dsu_server,
            dsu_status: None,
            merge_joycons: settings.merge_joycons,
            swap_ab_xy: settings.swap_ab_xy,
            driver_available: false,
            controllers: Vec::new(),
            outputs: Vec::new(),
            error: None,
            notice: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum InputCommand {
    SetSettings(InputSettings),
    Rescan,
}

#[derive(Clone)]
pub struct InputService {
    shared: Arc<Mutex<InputSnapshot>>,
    commands: Sender<InputCommand>,
}

impl InputService {
    pub fn start(settings: InputSettings) -> Self {
        let snapshot = Arc::new(Mutex::new(InputSnapshot::empty(settings)));
        let (commands, command_rx) = mpsc::channel();
        #[cfg(windows)]
        {
            let shared = snapshot.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("joypair-input".into())
                .spawn(move || windows::run(shared, command_rx, settings))
                && let Ok(mut snapshot) = snapshot.lock()
            {
                snapshot.error = Some(format!("Couldn't start input monitoring: {error}"));
            }
        }
        #[cfg(target_os = "linux")]
        {
            let shared = snapshot.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("joypair-input".into())
                .spawn(move || linux::run(shared, command_rx, settings))
                && let Ok(mut snapshot) = snapshot.lock()
            {
                snapshot.error = Some(format!("Couldn't start input monitoring: {error}"));
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            drop(command_rx);
            if let Ok(mut snapshot) = snapshot.lock() {
                *snapshot = InputSnapshot::unsupported(settings);
            }
        }
        Self {
            shared: snapshot,
            commands,
        }
    }

    pub fn snapshot(&self) -> InputSnapshot {
        self.shared
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_else(|_| InputSnapshot::unsupported(InputSettings::default()))
    }

    pub fn update_settings(&self, settings: InputSettings) {
        let _ = self.commands.send(InputCommand::SetSettings(settings));
    }

    pub fn rescan(&self) {
        let _ = self.commands.send(InputCommand::Rescan);
    }
}

/// Apply a decoded `0x30` standard input report onto a `ControllerInput` state.
pub fn apply_parsed_report(input: &mut ControllerInput, parsed: ParsedReport) {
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

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub(crate) struct DesiredOutput {
    /// Stable slot key used to keep the virtual target plugged in across L/R
    /// wake-ups without hot-unplugging the virtual controller in Steam/games.
    pub target_key: String,
    pub label: String,
    pub seed: String,
    pub source_keys: Vec<String>,
    pub link: Link,
    pub battery: u8,
    pub charging: bool,
    pub capture: bool,
    pub state: GamepadState,
    pub imu: Option<imu::ImuReading>,
    pub imu_at: Option<Instant>,
}

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub(crate) fn desired_outputs(
    settings: &InputSettings,
    controllers: &[ControllerInput],
    imu_readings: &HashMap<String, imu::ImuReading>,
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
            // Match BetterJoy: prefer Right Joy-Con IMU when merged, fall back to Left.
            let primary = right.or(left);
            let imu = primary.and_then(|c| imu_readings.get(&c.key).copied());
            let imu_at = imu.and_then(|_| primary.and_then(|c| c.imu.map(|s| s.received_at)));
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
                imu_at,
            });
        }
        if let Some(pro) = pro {
            let imu = imu_readings.get(&pro.key).copied();
            let imu_at = imu.and_then(|_| pro.imu.map(|s| s.received_at));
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
                imu,
                imu_at,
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
            let imu = imu_readings.get(&controller.key).copied();
            let imu_at = imu.and_then(|_| controller.imu.map(|s| s.received_at));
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
                imu,
                imu_at,
            });
        }
    }
    outputs
}

/// Reusable virtual gamepad sink (ViGEmBus + DSU on Windows; `/dev/uhid`
/// native Switch & DS4 + `/dev/uinput` Xbox 360 + DSU on Linux).
pub struct VirtualGamepadSink {
    #[cfg(windows)]
    inner: windows::VirtualPads,
    #[cfg(target_os = "linux")]
    inner: linux::VirtualPads,
}

impl VirtualGamepadSink {
    pub fn new() -> Self {
        Self {
            #[cfg(windows)]
            inner: windows::VirtualPads::new(),
            #[cfg(target_os = "linux")]
            inner: linux::VirtualPads::new(),
        }
    }

    pub fn driver_available(&self) -> bool {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.inner.driver_available
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            false
        }
    }

    pub fn error(&self) -> Option<String> {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.inner.error()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Some("Virtual gamepad output is supported on Windows and Linux.".into())
        }
    }

    pub fn outputs(&self) -> Vec<GamepadOutput> {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.inner.outputs()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Vec::new()
        }
    }

    pub fn dsu_status(&self) -> Option<String> {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.inner.dsu_status()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            None
        }
    }

    pub fn take_rumble_updates(&mut self) -> Vec<(String, RumbleMotors)> {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.inner.take_rumble_updates()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Vec::new()
        }
    }

    /// Forward a raw inbound Joy-Con HID Interrupt report (`0x21`/`0x30`/`0x3F`,
    /// without `0xA1`) into Linux `/dev/uhid` when `SwitchNative` mode is active.
    pub fn push_raw_hid_report(
        &mut self,
        enabled: bool,
        kind_setting: VirtualGamepadKind,
        key: &str,
        controller_kind: ControllerKind,
        uniq: &str,
        report: &[u8],
    ) {
        #[cfg(target_os = "linux")]
        {
            self.inner
                .push_raw_hid_report(enabled, kind_setting, key, controller_kind, uniq, report);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (enabled, kind_setting, key, controller_kind, uniq, report);
        }
    }

    /// Drain raw HID OUTPUT reports (`0x01` subcommands, `0x10` raw Nintendo HD
    /// Rumble waveforms) sent by Linux `hid-nintendo`, Steam Input, or SDL to
    /// our `/dev/uhid` Switch devices.
    pub fn take_raw_hid_outputs(&mut self) -> Vec<(String, Vec<u8>)> {
        #[cfg(target_os = "linux")]
        {
            self.inner.take_raw_hid_outputs()
        }
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }
    }

    pub fn sync(
        &mut self,
        enabled: bool,
        settings: &InputSettings,
        controllers: &[ControllerInput],
    ) {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.inner.sync(enabled, settings, controllers);
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (enabled, settings, controllers);
        }
    }
}

impl Default for VirtualGamepadSink {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_snapshot_is_explicit_and_preserves_settings() {
        let settings = InputSettings {
            monitoring: true,
            virtual_gamepad: true,
            virtual_gamepad_kind: VirtualGamepadKind::DualShock4,
            dsu_server: true,
            merge_joycons: false,
            swap_ab_xy: true,
        };
        let snapshot = InputSnapshot::unsupported(settings);
        assert!(!snapshot.supported);
        assert!(snapshot.monitoring);
        assert!(snapshot.virtual_gamepad);
        assert_eq!(snapshot.virtual_gamepad_kind, VirtualGamepadKind::DualShock4);
        assert!(snapshot.dsu_server);
        assert!(!snapshot.merge_joycons);
        assert!(snapshot.error.is_some());
        assert!(snapshot.controllers.is_empty());
    }

    #[test]
    fn settings_round_trip_from_config() {
        let config = Config {
            input_monitoring: true,
            virtual_gamepad: true,
            virtual_gamepad_kind: VirtualGamepadKind::DualShock4,
            dsu_server: true,
            merge_joycons: false,
            swap_ab_xy: true,
            ..Config::default()
        };
        let settings = InputSettings::from_config(&config);
        assert!(settings.monitoring);
        assert!(settings.virtual_gamepad);
        assert_eq!(settings.virtual_gamepad_kind, VirtualGamepadKind::DualShock4);
        assert!(settings.dsu_server);
        assert!(!settings.merge_joycons);
        assert!(settings.swap_ab_xy);
    }
}
