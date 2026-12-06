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
pub(crate) struct ImuCalibration {
    pub accel_origin: [i16; 3],
    pub accel_coeff: [i16; 3],
    pub gyro_origin: [i16; 3],
    pub gyro_coeff: [i16; 3],
}

impl ImuCalibration {
    /// Decode a 24-byte Nintendo Switch SPI IMU calibration block (`0x6020`
    /// factory or `0x8026` user payload after the `0xB2 0xA1` marker).
    pub(crate) fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 24 {
            return None;
        }
        let read_vec = |off: usize| -> [i16; 3] {
            [
                i16::from_le_bytes([data[off], data[off + 1]]),
                i16::from_le_bytes([data[off + 2], data[off + 3]]),
                i16::from_le_bytes([data[off + 4], data[off + 5]]),
            ]
        };
        let accel_origin = read_vec(0);
        let accel_coeff = read_vec(6);
        let gyro_origin = read_vec(12);
        let gyro_coeff = read_vec(18);
        let valid = (0..3).all(|axis| {
            let accel_span = i32::from(accel_coeff[axis]) - i32::from(accel_origin[axis]);
            let gyro_span = i32::from(gyro_coeff[axis]) - i32::from(gyro_origin[axis]);
            (8192..=24576).contains(&accel_span)
                && (6685..=20056).contains(&gyro_span)
                && accel_origin[axis].unsigned_abs() <= 4096
                && gyro_origin[axis].unsigned_abs() <= 2000
        });
        valid.then_some(Self {
            accel_origin,
            accel_coeff,
            gyro_origin,
            gyro_coeff,
        })
    }

    pub(crate) fn accel_g_per_lsb(self) -> [f32; 3] {
        std::array::from_fn(|axis| {
            4.0 / (f32::from(self.accel_coeff[axis]) - f32::from(self.accel_origin[axis]))
        })
    }

    pub(crate) fn gyro_dps_per_lsb(self) -> [f32; 3] {
        std::array::from_fn(|axis| {
            936.0 / (f32::from(self.gyro_coeff[axis]) - f32::from(self.gyro_origin[axis]))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImuSample {
    pub accel: [i16; 3],
    pub gyro: [i16; 3],
    pub(crate) received_at: Instant,
    pub(crate) calibration: Option<ImuCalibration>,
}

impl Default for ImuSample {
    fn default() -> Self {
        Self {
            accel: [0; 3],
            gyro: [0; 3],
            received_at: Instant::now(),
            calibration: None,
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

    // Each 60 Hz full report carries three 180 Hz IMU samples. Averaging all
    // populated samples preserves the exact integrated rotation across the
    // report period and reduces high-frequency gyro noise.
    let mut accel_sum = [0i32; 3];
    let mut gyro_sum = [0i32; 3];
    let mut sample_count = 0i32;
    for sample in data[13..49].chunks_exact(12) {
        if sample.iter().all(|byte| *byte == 0) {
            continue;
        }
        for axis in 0..3 {
            accel_sum[axis] +=
                i32::from(i16::from_le_bytes([sample[axis * 2], sample[axis * 2 + 1]]));
            gyro_sum[axis] += i32::from(i16::from_le_bytes([
                sample[6 + axis * 2],
                sample[7 + axis * 2],
            ]));
        }
        sample_count += 1;
    }
    let imu = (sample_count > 0).then(|| {
        let round_div = |sum: i32| -> i16 {
            let half = sample_count / 2;
            let rounded = if sum >= 0 { sum + half } else { sum - half } / sample_count;
            rounded.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
        };
        ImuSample {
            accel: accel_sum.map(round_div),
            gyro: gyro_sum.map(round_div),
            received_at: Instant::now(),
            calibration: None,
        }
    });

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
    fn full_report_averages_populated_imu_samples() {
        let mut data = report();
        // Sample 0: gyro_x = 12, Sample 1: empty (ignored), Sample 2: gyro_x = 34
        data[19..21].copy_from_slice(&12_i16.to_le_bytes());
        data[43..45].copy_from_slice(&34_i16.to_le_bytes());
        let read = |data: &[u8]| {
            parse_standard_report(ControllerKind::JoyConLeft, data)
                .unwrap()
                .imu
                .unwrap()
                .gyro[0]
        };
        // Average of 12 and 34 is 23.
        assert_eq!(read(&data), 23);
        // Add sample 1 = 23 -> average of (12, 23, 34) is 23.
        data[31..33].copy_from_slice(&23_i16.to_le_bytes());
        assert_eq!(read(&data), 23);
        // Only sample 0 populated -> returns 12 directly.
        data[31..33].fill(0);
        data[43..45].fill(0);
        assert_eq!(read(&data), 12);
    }

    #[test]
    fn imu_calibration_decodes_valid_spi_block_and_rejects_corrupt_data() {
        let mut raw = [0u8; 24];
        let write_i16 = |buf: &mut [u8], off: usize, val: i16| {
            buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
        };
        // accel_origin = [10, -20, 30], accel_coeff = [16394, 16364, 16414] (span = 16384)
        for (i, (orig, coeff)) in [(10, 16394), (-20, 16364), (30, 16414)]
            .into_iter()
            .enumerate()
        {
            write_i16(&mut raw, i * 2, orig);
            write_i16(&mut raw, 6 + i * 2, coeff);
        }
        // gyro_origin = [25, -15, 40], gyro_coeff = [13396, 13356, 13411] (span = 13371)
        for (i, (orig, coeff)) in [(25, 13396), (-15, 13356), (40, 13411)]
            .into_iter()
            .enumerate()
        {
            write_i16(&mut raw, 12 + i * 2, orig);
            write_i16(&mut raw, 18 + i * 2, coeff);
        }
        let cal = ImuCalibration::decode(&raw).unwrap();
        assert_eq!(cal.gyro_origin, [25, -15, 40]);
        assert!((cal.accel_g_per_lsb()[0] - (1.0 / 4096.0)).abs() < 1e-6);
        assert!((cal.gyro_dps_per_lsb()[0] - (936.0 / 13371.0)).abs() < 1e-6);

        assert!(ImuCalibration::decode(&[0xFF; 24]).is_none());
        assert!(ImuCalibration::decode(&[0x00; 24]).is_none());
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
