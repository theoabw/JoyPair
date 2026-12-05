//! Nintendo Switch HID report parsing.
//!
//! The report layout follows the public Nintendo Switch reverse-engineering
//! notes and the behavior of BetterJoy. Direct HCI can apply the controller's
//! SPI stick calibration to the decoded values.

use std::time::Instant;

use crate::bluetooth::Side;

pub const NINTENDO_VENDOR_ID: u16 = 0x057E;
pub const JOYCON_LEFT_PID: u16 = 0x2006;
pub const JOYCON_RIGHT_PID: u16 = 0x2007;
pub const PRO_CONTROLLER_PID: u16 = 0x2009;

pub const STICK_CENTER: f32 = 2048.0;
pub const STICK_DEADZONE: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControllerKind {
    JoyConLeft,
    JoyConRight,
    ProController,
}

impl ControllerKind {
    pub fn from_product_id(product_id: u16) -> Option<Self> {
        match product_id {
            JOYCON_LEFT_PID => Some(Self::JoyConLeft),
            JOYCON_RIGHT_PID => Some(Self::JoyConRight),
            PRO_CONTROLLER_PID => Some(Self::ProController),
            _ => None,
        }
    }

    pub fn from_product_name(name: &str) -> Option<Self> {
        match name.trim() {
            "Joy-Con (L)" | "Joy-Con Left" => Some(Self::JoyConLeft),
            "Joy-Con (R)" | "Joy-Con Right" => Some(Self::JoyConRight),
            "Pro Controller" => Some(Self::ProController),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::JoyConLeft => "Joy-Con (L)",
            Self::JoyConRight => "Joy-Con (R)",
            Self::ProController => "Pro Controller",
        }
    }

    pub fn side(self) -> Option<Side> {
        match self {
            Self::JoyConLeft => Some(Side::Left),
            Self::JoyConRight => Some(Side::Right),
            Self::ProController => None,
        }
    }

    pub fn is_joycon(self) -> bool {
        !matches!(self, Self::ProController)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    Bluetooth,
    Usb,
    #[default]
    Unknown,
}

impl Link {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bluetooth => "Bluetooth",
            Self::Usb => "USB",
            Self::Unknown => "Link unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons {
    pub a: bool,
    pub b: bool,
    pub x: bool,
    pub y: bool,
    pub dpad_up: bool,
    pub dpad_down: bool,
    pub dpad_left: bool,
    pub dpad_right: bool,
    pub l: bool,
    pub r: bool,
    pub zl: bool,
    pub zr: bool,
    pub sl: bool,
    pub sr: bool,
    pub minus: bool,
    pub plus: bool,
    pub home: bool,
    pub capture: bool,
    pub stick_left: bool,
    pub stick_right: bool,
}

impl Buttons {
    /// Human-readable names of pressed buttons, for diagnostics and compact UI.
    pub fn pressed(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        for (pressed, name) in [
            (self.a, "A"),
            (self.b, "B"),
            (self.x, "X"),
            (self.y, "Y"),
            (self.dpad_up, "Up"),
            (self.dpad_down, "Down"),
            (self.dpad_left, "Left"),
            (self.dpad_right, "Right"),
            (self.l, "L"),
            (self.r, "R"),
            (self.zl, "ZL"),
            (self.zr, "ZR"),
            (self.sl, "SL"),
            (self.sr, "SR"),
            (self.minus, "Minus"),
            (self.plus, "Plus"),
            (self.home, "Home"),
            (self.capture, "Capture"),
            (self.stick_left, "L Stick"),
            (self.stick_right, "R Stick"),
        ] {
            if pressed {
                names.push(name);
            }
        }
        names
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stick {
    pub x: f32,
    pub y: f32,
    pub raw_x: u16,
    pub raw_y: u16,
}

impl Default for Stick {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            raw_x: STICK_CENTER as u16,
            raw_y: STICK_CENTER as u16,
        }
    }
}

impl Stick {
    /// Stick values are normalized to -1.0 ..= 1.0 with a small radial deadzone.
    /// Positive Y points up, matching XInput.
    pub fn from_raw(raw_x: u16, raw_y: u16) -> Self {
        let x = (raw_x as f32 - STICK_CENTER) / STICK_CENTER;
        let y = (raw_y as f32 - STICK_CENTER) / STICK_CENTER;
        Self::from_axes(raw_x, raw_y, x, y)
    }

    fn from_axes(raw_x: u16, raw_y: u16, x: f32, y: f32) -> Self {
        let magnitude = (x * x + y * y).sqrt();
        let (x, y) = if magnitude <= STICK_DEADZONE {
            (0.0, 0.0)
        } else {
            let scaled = ((magnitude - STICK_DEADZONE) / (1.0 - STICK_DEADZONE)).min(1.0);
            (x / magnitude * scaled, y / magnitude * scaled)
        };
        Self { x, y, raw_x, raw_y }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StickCalibration {
    center: [u16; 2],
    below: [u16; 2],
    above: [u16; 2],
}

fn unpack_stick([low, middle, high]: [u8; 3]) -> [u16; 2] {
    [
        u16::from(low) | (u16::from(middle & 0x0F) << 8),
        u16::from(middle >> 4) | (u16::from(high) << 4),
    ]
}

impl StickCalibration {
    pub(crate) fn decode(side: Side, data: &[u8]) -> Option<Self> {
        let ([first, second, third], []) = data.as_chunks::<3>() else {
            return None;
        };
        let pairs = [
            unpack_stick(*first),
            unpack_stick(*second),
            unpack_stick(*third),
        ];
        let (center, below, above) = match side {
            Side::Left => (pairs[1], pairs[2], pairs[0]),
            Side::Right => (pairs[0], pairs[1], pairs[2]),
        };
        (0..2)
            .all(|axis| {
                below[axis] > 0
                    && above[axis] > 0
                    && below[axis] <= center[axis]
                    && center[axis] + above[axis] <= 0x0FFF
            })
            .then_some(Self {
                center,
                below,
                above,
            })
    }

    pub(crate) fn apply(self, stick: Stick) -> Stick {
        let normalize = |raw: u16, axis: usize| {
            let offset = f32::from(raw) - f32::from(self.center[axis]);
            let span = if offset < 0.0 {
                self.below[axis]
            } else {
                self.above[axis]
            };
            offset / f32::from(span)
        };
        Stick::from_axes(
            stick.raw_x,
            stick.raw_y,
            normalize(stick.raw_x, 0),
            normalize(stick.raw_y, 1),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImuSample {
    pub accel: [i16; 3],
    pub gyro: [i16; 3],
    pub(crate) received_at: Instant,
}

impl Default for ImuSample {
    fn default() -> Self {
        Self {
            accel: [0; 3],
            gyro: [0; 3],
            received_at: Instant::now(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedReport {
    pub buttons: Buttons,
    pub left_stick: Stick,
    pub right_stick: Stick,
    /// 0, 2, 4, 6 or 8, matching the controller's battery buckets.
    pub battery: u8,
    pub charging: bool,
    pub imu: Option<ImuSample>,
}

/// Parse a standard full input report (`0x30`, or `0x31` which shares the
/// standard prefix). Subcommand replies (`0x21`) are not input reports and are
/// rejected so an initialization ACK cannot look like live input.
pub fn parse_standard_report(kind: ControllerKind, data: &[u8]) -> Option<ParsedReport> {
    if data.len() < 49 || !matches!(data[0], 0x30 | 0x31) {
        return None;
    }
    let right = data[3];
    let shared = data[4];
    let left = data[5];
    let mut buttons = Buttons::default();

    if matches!(
        kind,
        ControllerKind::JoyConRight | ControllerKind::ProController
    ) {
        buttons.y = right & 0x01 != 0;
        buttons.x = right & 0x02 != 0;
        buttons.b = right & 0x04 != 0;
        buttons.a = right & 0x08 != 0;
        buttons.sr |= right & 0x10 != 0;
        buttons.sl |= right & 0x20 != 0;
        buttons.r = right & 0x40 != 0;
        buttons.zr = right & 0x80 != 0;
    }
    if matches!(
        kind,
        ControllerKind::JoyConLeft | ControllerKind::ProController
    ) {
        buttons.dpad_down = left & 0x01 != 0;
        buttons.dpad_up = left & 0x02 != 0;
        buttons.dpad_right = left & 0x04 != 0;
        buttons.dpad_left = left & 0x08 != 0;
        buttons.sr |= left & 0x10 != 0;
        buttons.sl |= left & 0x20 != 0;
        buttons.l = left & 0x40 != 0;
        buttons.zl = left & 0x80 != 0;
    }
    buttons.minus = shared & 0x01 != 0;
    buttons.plus = shared & 0x02 != 0;
    buttons.stick_right = shared & 0x04 != 0;
    buttons.stick_left = shared & 0x08 != 0;
    buttons.home = shared & 0x10 != 0;
    buttons.capture = shared & 0x20 != 0;

    let [raw_left_x, raw_left_y] = unpack_stick([data[6], data[7], data[8]]);
    let [raw_right_x, raw_right_y] = unpack_stick([data[9], data[10], data[11]]);

    let left_stick = match kind {
        ControllerKind::JoyConLeft | ControllerKind::ProController => {
            Stick::from_raw(raw_left_x, raw_left_y)
        }
        ControllerKind::JoyConRight => Stick::default(),
    };
    let right_stick = match kind {
        ControllerKind::JoyConRight | ControllerKind::ProController => {
            Stick::from_raw(raw_right_x, raw_right_y)
        }
        ControllerKind::JoyConLeft => Stick::default(),
    };

    let battery_raw = (data[2] >> 4) & 0x0F;
    let charging = battery_raw & 0x01 != 0;
    let battery = battery_raw & 0x0E;

    // Each full report contains three motion samples. The last populated one
    // is closest to the time of this report.
    let imu = if let Some(sample) = data[13..49]
        .chunks_exact(12)
        .rev()
        .find(|sample| sample.iter().any(|byte| *byte != 0))
    {
        Some(ImuSample {
            accel: [
                i16::from_le_bytes([sample[0], sample[1]]),
                i16::from_le_bytes([sample[2], sample[3]]),
                i16::from_le_bytes([sample[4], sample[5]]),
            ],
            gyro: [
                i16::from_le_bytes([sample[6], sample[7]]),
                i16::from_le_bytes([sample[8], sample[9]]),
                i16::from_le_bytes([sample[10], sample[11]]),
            ],
            received_at: Instant::now(),
        })
    } else {
        None
    };

    Some(ParsedReport {
        buttons,
        left_stick,
        right_stick,
        battery,
        charging,
        imu,
    })
}

/// Neutral rumble data from the public protocol notes.
pub const NEUTRAL_RUMBLE: [u8; 8] = [0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40];

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> [u8; 64] {
        let mut report = [0u8; 64];
        report[0] = 0x30;
        report[2] = 0x72; // battery 6, charging, Bluetooth
        report[6..9].copy_from_slice(&[0x00, 0x08, 0x80]); // left at center
        report[9..12].copy_from_slice(&[0x00, 0x08, 0x80]); // right at center
        report
    }

    #[test]
    fn full_report_uses_the_most_recent_populated_imu_sample() {
        let mut data = report();
        data[19..21].copy_from_slice(&12_i16.to_le_bytes());
        data[43..45].copy_from_slice(&34_i16.to_le_bytes());
        let read = |data: &[u8]| {
            parse_standard_report(ControllerKind::JoyConLeft, data)
                .unwrap()
                .imu
                .unwrap()
                .gyro[0]
        };
        assert_eq!(read(&data), 34);
        data[43..45].fill(0);
        assert_eq!(read(&data), 12);
    }

    #[test]
    fn parses_right_face_buttons_and_shared_buttons() {
        let mut data = report();
        data[3] = 0x01 | 0x04 | 0x40 | 0x80; // Y, B, R, ZR
        data[4] = 0x02 | 0x10 | 0x20; // plus, home, capture
        let parsed = parse_standard_report(ControllerKind::JoyConRight, &data).unwrap();
        assert!(parsed.buttons.y);
        assert!(parsed.buttons.b);
        assert!(!parsed.buttons.a);
        assert!(parsed.buttons.r);
        assert!(parsed.buttons.zr);
        assert!(parsed.buttons.plus);
        assert!(parsed.buttons.home);
        assert!(parsed.buttons.capture);
        assert!(!parsed.buttons.dpad_up);
    }

    #[test]
    fn parses_left_dpad_and_shoulders() {
        let mut data = report();
        data[5] = 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20 | 0x40 | 0x80;
        data[4] = 0x01 | 0x08; // minus, left stick click
        let parsed = parse_standard_report(ControllerKind::JoyConLeft, &data).unwrap();
        assert!(parsed.buttons.dpad_down);
        assert!(parsed.buttons.dpad_up);
        assert!(parsed.buttons.dpad_right);
        assert!(parsed.buttons.dpad_left);
        assert!(parsed.buttons.sr);
        assert!(parsed.buttons.sl);
        assert!(parsed.buttons.l);
        assert!(parsed.buttons.zl);
        assert!(parsed.buttons.minus);
        assert!(parsed.buttons.stick_left);
    }

    #[test]
    fn parses_pro_controller_both_sides() {
        let mut data = report();
        data[3] = 0x08; // A
        data[5] = 0x02; // up
        let parsed = parse_standard_report(ControllerKind::ProController, &data).unwrap();
        assert!(parsed.buttons.a);
        assert!(parsed.buttons.dpad_up);
    }

    #[test]
    fn decodes_twelve_bit_sticks_and_applies_deadzone() {
        let mut data = report();
        // Raw x = 4095, raw y = 3000.
        data[6] = 0xFF;
        data[7] = 0x0F | ((3000u16 as u8 & 0x0F) << 4);
        data[8] = (3000u16 >> 4) as u8;
        let parsed = parse_standard_report(ControllerKind::JoyConLeft, &data).unwrap();
        assert_eq!(parsed.left_stick.raw_x, 4095);
        assert_eq!(parsed.left_stick.raw_y, 3000);
        assert!(parsed.left_stick.x > 0.9);
        assert!(parsed.left_stick.y > 0.0);

        let centered = Stick::from_raw(2048, 2048);
        assert_eq!(centered.x, 0.0);
        assert_eq!(centered.y, 0.0);
        let small = Stick::from_raw(2070, 2048);
        assert_eq!(small.x, 0.0);
        assert_eq!(small.y, 0.0);
    }

    #[test]
    fn parses_battery_and_imu() {
        let mut data = report();
        data[13..25].copy_from_slice(&[
            0x00, 0x10, 0x00, 0x20, 0x00, 0x30, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00,
        ]);
        let parsed = parse_standard_report(ControllerKind::ProController, &data).unwrap();
        assert_eq!(parsed.battery, 6);
        assert!(parsed.charging);
        let imu = parsed.imu.unwrap();
        assert_eq!(imu.accel, [0x1000, 0x2000, 0x3000]);
        assert_eq!(imu.gyro, [1, 2, 3]);
    }

    #[test]
    fn rejects_short_and_non_input_reports() {
        let mut data = report();
        assert!(parse_standard_report(ControllerKind::JoyConLeft, &data[..48]).is_none());
        data[0] = 0x21;
        assert!(parse_standard_report(ControllerKind::JoyConLeft, &data).is_none());
    }

    #[test]
    fn product_ids_and_names_map_to_expected_kinds() {
        assert_eq!(
            ControllerKind::from_product_id(JOYCON_LEFT_PID),
            Some(ControllerKind::JoyConLeft)
        );
        assert_eq!(
            ControllerKind::from_product_id(JOYCON_RIGHT_PID),
            Some(ControllerKind::JoyConRight)
        );
        assert_eq!(
            ControllerKind::from_product_id(PRO_CONTROLLER_PID),
            Some(ControllerKind::ProController)
        );
        assert_eq!(
            ControllerKind::from_product_name("Joy-Con (R)"),
            Some(ControllerKind::JoyConRight)
        );
        assert_eq!(ControllerKind::from_product_name("Keyboard"), None);
    }
}
