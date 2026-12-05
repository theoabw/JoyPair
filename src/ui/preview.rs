use crate::bluetooth::{AutoRepairPhase, Device, HidStatus, Side, Snapshot};
use crate::config::Config;
use crate::input::{
    Buttons, ControllerInput, ControllerKind, GamepadOutput, ImuSample, InputSnapshot, Link, Stick,
};

pub(super) fn config() -> Config {
    Config {
        mode: crate::config::AppMode::WindowsBluetooth,
        theme: crate::config::ThemePreference::System,
        auto_repair: true,
        auto_pair_any: true,
        input_monitoring: true,
        virtual_gamepad: true,
        virtual_gamepad_kind: crate::config::VirtualGamepadKind::DualShock4,
        dsu_server: true,
        merge_joycons: true,
        swap_ab_xy: false,
        direct_hci_sleep_on_stop: true,
        direct_hci_adapter: None,
        start_with_windows: false,
        minimize_to_tray: true,
        automatic_update_checks: false,
    }
}

pub(super) fn snapshot() -> Snapshot {
    Snapshot {
        supported: true,
        scanning: false,
        adapter: crate::bluetooth::AdapterState::On,
        auto_repair: true,
        auto_pair_any: true,
        auto_repair_phase: AutoRepairPhase::Armed,
        busy: None,
        pairing_seconds_left: None,
        bluez_fast_connectable: None,
        devices: vec![
            Device {
                id: "preview-left".into(),
                name: "Joy-Con (L)".into(),
                side: Side::Left,
                paired: true,
                can_pair: false,
                bluetooth_connected: Some(false),
                hid_status: HidStatus::Unavailable,
            },
            Device {
                id: "preview-right".into(),
                name: "Joy-Con (R)".into(),
                side: Side::Right,
                paired: false,
                can_pair: true,
                bluetooth_connected: Some(false),
                hid_status: HidStatus::Unavailable,
            },
        ],
    }
}

pub(super) fn input_snapshot() -> InputSnapshot {
    InputSnapshot {
        supported: true,
        monitoring: true,
        virtual_gamepad: true,
        virtual_gamepad_kind: crate::config::VirtualGamepadKind::DualShock4,
        dsu_server: true,
        dsu_status: Some("127.0.0.1:26760 (waiting for emulator)".into()),
        merge_joycons: true,
        swap_ab_xy: false,
        driver_available: true,
        controllers: vec![
            ControllerInput {
                key: "preview-input-left".into(),
                kind: ControllerKind::JoyConLeft,
                link: Link::Bluetooth,
                battery: 6,
                charging: false,
                buttons: Buttons {
                    dpad_left: true,
                    l: true,
                    stick_left: true,
                    ..Buttons::default()
                },
                left_stick: Stick {
                    x: -0.55,
                    y: 0.35,
                    ..Stick::default()
                },
                right_stick: Stick::default(),
                imu: Some(ImuSample {
                    accel: [0x0F, -0x03, 0x07],
                    gyro: [0x01, -0x02, 0x03],
                    ..ImuSample::default()
                }),
            },
            ControllerInput {
                key: "preview-input-right".into(),
                kind: ControllerKind::JoyConRight,
                link: Link::Bluetooth,
                battery: 4,
                charging: true,
                buttons: Buttons {
                    a: true,
                    zr: true,
                    plus: true,
                    ..Buttons::default()
                },
                left_stick: Stick::default(),
                right_stick: Stick {
                    x: 0.45,
                    y: -0.65,
                    ..Stick::default()
                },
                imu: Some(ImuSample {
                    accel: [0x02, 0x0E, -0x04],
                    gyro: [-0x01, 0x02, 0x00],
                    ..ImuSample::default()
                }),
            },
        ],
        outputs: vec![GamepadOutput {
            label: "Merged Joy-Cons".into(),
            plugged: true,
            detail: Some("Virtual Xbox 360 controller".into()),
        }],
        error: None,
        notice: None,
    }
}
