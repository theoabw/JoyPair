//! Pure-Rust Linux `/dev/uhid` virtual HID backends:
//!
//! 1. `UhidSwitchNative`: exposes each connected Nintendo Switch Joy-Con (L/R)
//!    or Pro Controller as an authentic `057E:2006/2007/2009` Bluetooth HID
//!    device with bidirectional raw report passthrough (`0x21`/`0x30` IN,
//!    `0x01`/`0x10` OUT). Linux `hid-nintendo`, Steam Input, SDL2/SDL3, and
//!    emulators detect real Joy-Cons with native gyro and raw Nintendo HD Rumble!
//! 2. `UhidDualShock4`: exposes a virtual Sony DualShock 4 Rev 2 (`054C:09CC`)
//!    USB HID device with calibrated 6-axis gyro/accel, identity IMU calibration
//!    feature reports, and 2-motor rumble passthrough.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    time::{Duration, Instant},
};

use super::{
    ControllerKind,
    ds4::{Ds4Frame, encode_ds4_report_ex},
    protocol::{JOYCON_LEFT_PID, JOYCON_RIGHT_PID, NINTENDO_VENDOR_ID, PRO_CONTROLLER_PID},
    rumble::RumbleMotors,
};

const UHID_EVENT_SIZE: usize = 4380;
const UHID_DATA_MAX: usize = 4096;

const UHID_DESTROY: u32 = 1;
const UHID_OUTPUT: u32 = 6;
const UHID_GET_REPORT: u32 = 9;
const UHID_GET_REPORT_REPLY: u32 = 10;
const UHID_CREATE2: u32 = 11;
const UHID_INPUT2: u32 = 12;
const UHID_SET_REPORT: u32 = 13;
const UHID_SET_REPORT_REPLY: u32 = 14;

const BUS_USB: u16 = 0x0003;
const BUS_BLUETOOTH: u16 = 0x0005;

const DS4_VENDOR: u32 = 0x054C;
const DS4_PRODUCT_V2: u32 = 0x09CC;

/// Authentic Nintendo Switch Joy-Con / Pro Controller Bluetooth HID report
/// descriptor declaring reports `0x3F`, `0x21`, `0x30`, `0x31` (IN) and
/// `0x01`, `0x10`, `0x11` (OUT).
pub const SWITCH_BT_HID_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xA1, 0x01, // Collection (Application)
    // Report 0x3F: simple HID input (11 bytes)
    0x85, 0x3F, //   Report ID (0x3F)
    0x05, 0x09, //   Usage Page (Button)
    0x19, 0x01, //   Usage Minimum (1)
    0x29, 0x10, //   Usage Maximum (16)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x10, //   Report Count (16)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x39, //   Usage (Hat switch)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x07, //   Logical Maximum (7)
    0x75, 0x04, //   Report Size (4)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x42, //   Input (Data, Var, Abs, Null)
    0x75, 0x04, //   Report Size (4)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x01, //   Input (Const)
    0x09, 0x30, //   Usage (X)
    0x09, 0x31, //   Usage (Y)
    0x09, 0x33, //   Usage (Rx)
    0x09, 0x34, //   Usage (Ry)
    0x16, 0x00, 0x00, // Logical Minimum (0)
    0x27, 0xFF, 0xFF, 0x00, 0x00, // Logical Maximum (65535)
    0x75, 0x10, //   Report Size (16)
    0x95, 0x04, //   Report Count (4)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Report 0x21: Subcommand reply (48 bytes)
    0x06, 0x00, 0xFF, // Usage Page (Vendor Defined 0xFF00)
    0x85, 0x21, //   Report ID (0x21)
    0x09, 0x01, //   Usage (0x01)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, // Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x30, //   Report Count (48)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Report 0x30: Standard 60Hz full input report (48 bytes)
    0x85, 0x30, //   Report ID (0x30)
    0x09, 0x01, //   Usage (0x01)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x30, //   Report Count (48)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Report 0x31: NFC/IR large input report (361 bytes)
    0x85, 0x31, //   Report ID (0x31)
    0x09, 0x01, //   Usage (0x01)
    0x75, 0x08, //   Report Size (8)
    0x96, 0x69, 0x01, // Report Count (361)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Report 0x01: Rumble + subcommand output (48 bytes)
    0x85, 0x01, //   Report ID (0x01)
    0x09, 0x01, //   Usage (0x01)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x30, //   Report Count (48)
    0x91, 0x02, //   Output (Data, Var, Abs)
    // Report 0x10: Rumble-only output (48 bytes)
    0x85, 0x10, //   Report ID (0x10)
    0x09, 0x01, //   Usage (0x01)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x30, //   Report Count (48)
    0x91, 0x02, //   Output (Data, Var, Abs)
    // Report 0x11: NFC/IR output (48 bytes)
    0x85, 0x11, //   Report ID (0x11)
    0x09, 0x01, //   Usage (0x01)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x30, //   Report Count (48)
    0x91, 0x02, //   Output (Data, Var, Abs)
    0xC0, // End Collection
];

/// Sony DualShock 4 Rev 2 USB HID descriptor matching Linux `hid-playstation`
/// and SDL2/SDL3 expectations (`0x01` 64-byte input, `0x05` 32-byte rumble/LED
/// output, `0x02`/`0x12`/`0xA3` feature reports).
pub const DS4_USB_HID_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xA1, 0x01, // Collection (Application)
    0x85, 0x01, //   Report ID (1)
    0x09, 0x30, //   Usage (X)
    0x09, 0x31, //   Usage (Y)
    0x09, 0x32, //   Usage (Z)
    0x09, 0x35, //   Usage (Rz)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, // Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x04, //   Report Count (4)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x09, 0x39, //   Usage (Hat switch)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x07, //   Logical Maximum (7)
    0x35, 0x00, //   Physical Minimum (0)
    0x46, 0x3B, 0x01, // Physical Maximum (315)
    0x65, 0x14, //   Unit (Eng Rot: Angular Pos)
    0x75, 0x04, //   Report Size (4)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x42, //   Input (Data, Var, Abs, Null)
    0x65, 0x00, //   Unit (None)
    0x05, 0x09, //   Usage Page (Button)
    0x19, 0x01, //   Usage Minimum (1)
    0x29, 0x0E, //   Usage Maximum (14)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x0E, //   Report Count (14)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x06, 0x00, 0xFF, // Usage Page (Vendor Defined 0xFF00)
    0x09, 0x20, //   Usage (0x20)
    0x75, 0x06, //   Report Size (6)
    0x95, 0x01, //   Report Count (1)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x7F, //   Logical Maximum (127)
    0x81, 0x02, //   Input (Data, Var, Abs)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x33, //   Usage (Rx)
    0x09, 0x34, //   Usage (Ry)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, // Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Remaining 54 bytes of DS4 0x01 input report (timestamp, IMU, battery, touchpad)
    0x06, 0x00, 0xFF, // Usage Page (Vendor Defined 0xFF00)
    0x09, 0x21, //   Usage (0x21)
    0x95, 0x36, //   Report Count (54)
    0x81, 0x02, //   Input (Data, Var, Abs)
    // Output Report 0x05: Rumble + LEDs (31 payload bytes)
    0x85, 0x05, //   Report ID (5)
    0x09, 0x22, //   Usage (0x22)
    0x95, 0x1F, //   Report Count (31)
    0x91, 0x02, //   Output (Data, Var, Abs)
    // Feature Report 0x02: IMU calibration (36 payload bytes)
    0x85, 0x02, //   Report ID (2)
    0x09, 0x24, //   Usage (0x24)
    0x95, 0x24, //   Report Count (36)
    0xB1, 0x02, //   Feature (Data, Var, Abs)
    // Feature Report 0x12: Bluetooth MAC (15 payload bytes)
    0x85, 0x12, //   Report ID (0x12)
    0x09, 0x25, //   Usage (0x25)
    0x95, 0x0F, //   Report Count (15)
    0xB1, 0x02, //   Feature (Data, Var, Abs)
    // Feature Report 0xA3: Firmware info (48 payload bytes)
    0x85, 0xA3, //   Report ID (0xA3)
    0x09, 0x26, //   Usage (0x26)
    0x95, 0x30, //   Report Count (48)
    0xB1, 0x02, //   Feature (Data, Var, Abs)
    0xC0, // End Collection
];

/// Check whether `/dev/uhid` can be opened for read/write by the current user.
pub fn is_uhid_accessible() -> Result<(), String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/uhid")
        .map(|_| ())
        .map_err(|err| {
            if err.raw_os_error() == Some(libc::ENODEV)
                && crate::direct_hci::transport_linux::kernel_modules_dir_missing()
            {
                "/dev/uhid kernel module isn't loaded (your kernel was updated since boot; reboot once to load uhid/uinput).".into()
            } else if err.raw_os_error() == Some(libc::ENODEV) {
                "/dev/uhid kernel module isn't loaded yet. Click Enable access (Polkit) to run `modprobe uhid` and configure udev.".into()
            } else {
                format!(
                    "/dev/uhid isn't accessible ({err}). Click Enable access (Polkit) to configure udev."
                )
            }
        })
}

#[allow(clippy::too_many_arguments)]
fn open_and_create_uhid(
    name: &str,
    phys: &str,
    uniq: &str,
    bus: u16,
    vendor: u32,
    product: u32,
    version: u32,
    rd_data: &[u8],
) -> Result<File, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/uhid")
        .map_err(|e| format!("Couldn't open /dev/uhid: {e}"))?;

    let mut buf = vec![0u8; UHID_EVENT_SIZE];
    buf[0..4].copy_from_slice(&UHID_CREATE2.to_le_bytes());
    copy_cstr(&mut buf[4..132], name);
    copy_cstr(&mut buf[132..196], phys);
    copy_cstr(&mut buf[196..260], uniq);
    let rd_len = rd_data.len().min(UHID_DATA_MAX);
    buf[260..262].copy_from_slice(&(rd_len as u16).to_le_bytes());
    buf[262..264].copy_from_slice(&bus.to_le_bytes());
    buf[264..268].copy_from_slice(&vendor.to_le_bytes());
    buf[268..272].copy_from_slice(&product.to_le_bytes());
    buf[272..276].copy_from_slice(&version.to_le_bytes());
    buf[276..280].copy_from_slice(&0u32.to_le_bytes()); // country = 0
    buf[280..280 + rd_len].copy_from_slice(&rd_data[..rd_len]);

    file.write_all(&buf)
        .map_err(|e| format!("UHID_CREATE2 failed: {e}"))?;
    Ok(file)
}

fn send_uhid_input(file: &mut File, data: &[u8]) -> Result<(), String> {
    if data.is_empty() || data.len() > UHID_DATA_MAX {
        return Ok(());
    }
    let mut buf = vec![0u8; 6 + data.len()];
    buf[0..4].copy_from_slice(&UHID_INPUT2.to_le_bytes());
    buf[4..6].copy_from_slice(&(data.len() as u16).to_le_bytes());
    buf[6..6 + data.len()].copy_from_slice(data);
    file.write_all(&buf)
        .map_err(|e| format!("UHID_INPUT2 failed: {e}"))
}

fn send_get_report_reply(file: &mut File, id: u32, err: u16, data: &[u8]) {
    let len = data.len().min(UHID_DATA_MAX);
    let mut buf = vec![0u8; 12 + len];
    buf[0..4].copy_from_slice(&UHID_GET_REPORT_REPLY.to_le_bytes());
    buf[4..8].copy_from_slice(&id.to_le_bytes());
    buf[8..10].copy_from_slice(&err.to_le_bytes());
    buf[10..12].copy_from_slice(&(len as u16).to_le_bytes());
    buf[12..12 + len].copy_from_slice(&data[..len]);
    let _ = file.write_all(&buf);
}

fn send_set_report_reply(file: &mut File, id: u32, err: u16) {
    let mut buf = [0u8; 10];
    buf[0..4].copy_from_slice(&UHID_SET_REPORT_REPLY.to_le_bytes());
    buf[4..8].copy_from_slice(&id.to_le_bytes());
    buf[8..10].copy_from_slice(&err.to_le_bytes());
    let _ = file.write_all(&buf);
}

fn send_uhid_destroy(file: &mut File) {
    let buf = UHID_DESTROY.to_le_bytes();
    let _ = file.write_all(&buf);
}

fn copy_cstr(dst: &mut [u8], text: &str) {
    let bytes = text.as_bytes();
    let len = bytes.len().min(dst.len().saturating_sub(1));
    dst[..len].copy_from_slice(&bytes[..len]);
}

/// Authentic virtual Nintendo Switch controller exposed via Linux `/dev/uhid`.
///
/// Linux `hid-nintendo`, Steam Input, and SDL2/SDL3 treat this as a real
/// Bluetooth Joy-Con (L/R) or Pro Controller with full native gyro and raw
/// Nintendo HD Rumble waveform passthrough.
pub struct UhidSwitchNative {
    file: File,
    kind: ControllerKind,
    read_buf: Vec<u8>,
    player_led_mask: u8,
    initial_led_overridden: bool,
    created_at: Instant,
}

impl UhidSwitchNative {
    pub fn create(kind: ControllerKind, uniq: &str) -> Result<Self, String> {
        let (name, pid) = match kind {
            ControllerKind::JoyConLeft => ("Joy-Con (L)", JOYCON_LEFT_PID),
            ControllerKind::JoyConRight => ("Joy-Con (R)", JOYCON_RIGHT_PID),
            ControllerKind::ProController => ("Pro Controller", PRO_CONTROLLER_PID),
        };
        let phys = format!("joypair/direct-hci/{uniq}");
        let file = open_and_create_uhid(
            name,
            &phys,
            uniq,
            BUS_BLUETOOTH,
            u32::from(NINTENDO_VENDOR_ID),
            u32::from(pid),
            0x8000,
            SWITCH_BT_HID_DESCRIPTOR,
        )?;
        Ok(Self {
            file,
            kind,
            read_buf: vec![0u8; UHID_EVENT_SIZE],
            player_led_mask: 0x01,
            initial_led_overridden: false,
            created_at: Instant::now(),
        })
    }

    pub fn kind(&self) -> ControllerKind {
        self.kind
    }

    /// Update the Switch-style player LED bitmask (`0x01`=P1, `0x03`=P2, `0x07`=P3, `0x0F`=P4)
    /// used to override Linux `hid-nintendo`'s monotonic probe-time player LED assignment.
    pub fn set_player_led_mask(&mut self, mask: u8) {
        self.player_led_mask = mask;
    }

    /// Forward a raw inbound Joy-Con HID Interrupt report (`0x21`, `0x30`,
    /// `0x3F`, etc. with `0xA1` already stripped) to the Linux kernel.
    pub fn send_raw_input(&mut self, report: &[u8]) -> Result<(), String> {
        send_uhid_input(&mut self.file, report)
    }

    /// Drain pending kernel `UHID_OUTPUT` reports (`0x01` subcommands, `0x10`
    /// raw Nintendo HD Rumble waveforms) to forward straight to the Joy-Con.
    /// Replies cleanly to any `UHID_GET_REPORT`/`UHID_SET_REPORT` so the kernel
    /// never stalls.
    pub fn poll_raw_outputs(&mut self) -> Vec<Vec<u8>> {
        let mut outputs = Vec::new();
        for _ in 0..32 {
            match self.file.read(&mut self.read_buf) {
                Ok(n) if n >= 4 => {
                    let ev_type = u32::from_le_bytes([
                        self.read_buf[0],
                        self.read_buf[1],
                        self.read_buf[2],
                        self.read_buf[3],
                    ]);
                    match ev_type {
                        UHID_OUTPUT if n >= 4 + UHID_DATA_MAX + 3 => {
                            let size = u16::from_le_bytes([
                                self.read_buf[4 + UHID_DATA_MAX],
                                self.read_buf[4 + UHID_DATA_MAX + 1],
                            ]) as usize;
                            let size = size.min(UHID_DATA_MAX);
                            if size > 0 {
                                let mut payload = self.read_buf[4..4 + size].to_vec();
                                // Linux hid-nintendo assigns player numbers from a global monotonic
                                // counter that never resets on disconnect (causing P3/P4 LEDs).
                                // Override its initial probe-time Set Player Lights (0x30) with
                                // JoyPair's active Switch-style LED pattern, while still letting
                                // Steam or userspace change LEDs later.
                                if !self.initial_led_overridden
                                    && self.created_at.elapsed() < Duration::from_secs(10)
                                    && rewrite_player_led_subcmd(&mut payload, self.player_led_mask)
                                {
                                    self.initial_led_overridden = true;
                                }
                                outputs.push(payload);
                            }
                        }
                        UHID_GET_REPORT if n >= 10 => {
                            let id = u32::from_le_bytes([
                                self.read_buf[4],
                                self.read_buf[5],
                                self.read_buf[6],
                                self.read_buf[7],
                            ]);
                            send_get_report_reply(&mut self.file, id, libc::EIO as u16, &[]);
                        }
                        UHID_SET_REPORT if n >= 12 => {
                            let id = u32::from_le_bytes([
                                self.read_buf[4],
                                self.read_buf[5],
                                self.read_buf[6],
                                self.read_buf[7],
                            ]);
                            let size =
                                u16::from_le_bytes([self.read_buf[10], self.read_buf[11]]) as usize;
                            let size = size.min(UHID_DATA_MAX);
                            if size > 0 && n >= 12 + size {
                                outputs.push(self.read_buf[12..12 + size].to_vec());
                            }
                            send_set_report_reply(&mut self.file, id, 0);
                        }
                        _ => {}
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                _ => break,
            }
        }
        outputs
    }
}

impl Drop for UhidSwitchNative {
    fn drop(&mut self) {
        send_uhid_destroy(&mut self.file);
    }
}

/// Virtual Sony DualShock 4 Rev 2 (`054C:09CC`) exposed via Linux `/dev/uhid`
/// with calibrated 6-axis gyro/accel and 2-motor rumble passthrough.
pub struct UhidDualShock4 {
    file: File,
    mac: [u8; 6],
    rumble: RumbleMotors,
    read_buf: Vec<u8>,
}

impl UhidDualShock4 {
    pub fn create(seed: &str, label: &str) -> Result<Self, String> {
        let mac = synthetic_mac(seed);
        let uniq = format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        );
        let name = if label.is_empty() {
            "Sony Interactive Entertainment Wireless Controller".to_string()
        } else {
            format!("Wireless Controller ({label})")
        };
        let phys = format!("joypair/ds4/{uniq}");
        let file = open_and_create_uhid(
            &name,
            &phys,
            &uniq,
            BUS_USB,
            DS4_VENDOR,
            DS4_PRODUCT_V2,
            0x0100,
            DS4_USB_HID_DESCRIPTOR,
        )?;
        Ok(Self {
            file,
            mac,
            rumble: RumbleMotors::OFF,
            read_buf: vec![0u8; UHID_EVENT_SIZE],
        })
    }

    pub fn update(&mut self, frame: &Ds4Frame) -> Result<(), String> {
        let body = encode_ds4_report_ex(frame);
        let mut report = [0u8; 64];
        report[0] = 0x01; // USB DS4 Input Report ID
        report[1..64].copy_from_slice(&body);
        send_uhid_input(&mut self.file, &report)
    }

    pub fn poll_rumble(&mut self) -> RumbleMotors {
        for _ in 0..32 {
            match self.file.read(&mut self.read_buf) {
                Ok(n) if n >= 4 => {
                    let ev_type = u32::from_le_bytes([
                        self.read_buf[0],
                        self.read_buf[1],
                        self.read_buf[2],
                        self.read_buf[3],
                    ]);
                    match ev_type {
                        UHID_OUTPUT if n >= 4 + UHID_DATA_MAX + 3 => {
                            let size = u16::from_le_bytes([
                                self.read_buf[4 + UHID_DATA_MAX],
                                self.read_buf[4 + UHID_DATA_MAX + 1],
                            ]) as usize;
                            let data = &self.read_buf[4..4 + size.min(UHID_DATA_MAX)];
                            // USB DS4 Output Report 0x05: byte 1 bit 0 = rumble valid,
                            // byte 4 = right (small/weak), byte 5 = left (large/strong).
                            if data.len() >= 6 && data[0] == 0x05 && (data[1] & 0x01) != 0 {
                                self.rumble = RumbleMotors {
                                    large: data[5],
                                    small: data[4],
                                };
                            }
                        }
                        UHID_GET_REPORT if n >= 10 => {
                            let id = u32::from_le_bytes([
                                self.read_buf[4],
                                self.read_buf[5],
                                self.read_buf[6],
                                self.read_buf[7],
                            ]);
                            let rnum = self.read_buf[8];
                            match rnum {
                                0x02 => {
                                    let cal = ds4_identity_calibration_report();
                                    send_get_report_reply(&mut self.file, id, 0, &cal);
                                }
                                0x12 => {
                                    let mut rep = [0u8; 16];
                                    rep[0] = 0x12;
                                    // DS4 0x12 stores MAC in reverse byte order at bytes 1..7.
                                    for i in 0..6 {
                                        rep[1 + i] = self.mac[5 - i];
                                    }
                                    send_get_report_reply(&mut self.file, id, 0, &rep);
                                }
                                0xA3 => {
                                    let mut rep = [0u8; 49];
                                    rep[0] = 0xA3;
                                    rep[1..12].copy_from_slice(b"JoyPair DS4");
                                    send_get_report_reply(&mut self.file, id, 0, &rep);
                                }
                                _ => {
                                    send_get_report_reply(&mut self.file, id, libc::EIO as u16, &[]);
                                }
                            }
                        }
                        UHID_SET_REPORT if n >= 10 => {
                            let id = u32::from_le_bytes([
                                self.read_buf[4],
                                self.read_buf[5],
                                self.read_buf[6],
                                self.read_buf[7],
                            ]);
                            send_set_report_reply(&mut self.file, id, 0);
                        }
                        _ => {}
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                _ => break,
            }
        }
        self.rumble
    }
}

impl Drop for UhidDualShock4 {
    fn drop(&mut self) {
        send_uhid_destroy(&mut self.file);
    }
}

/// Build a 37-byte USB DS4 `0x02` IMU calibration feature report with exact
/// unity scale (`16 LSB/(deg/s)` gyro, `8192 LSB/g` accel, zero bias) so Linux
/// `hid-playstation` and SDL pass our pre-calibrated IMU data through 1:1.
pub fn ds4_identity_calibration_report() -> [u8; 37] {
    let mut rep = [0u8; 37];
    rep[0] = 0x02;
    let put_i16 = |buf: &mut [u8], off: usize, val: i16| {
        buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
    };
    // Gyro biases = 0 (offsets 1, 3, 5)
    // Gyro plus/minus = ±1024 (range = 2048), speed plus/minus = 64 (speed_2x = 128)
    // => 128 / 2048 = 1/16 deg/s per LSB = 16 LSB/(deg/s).
    put_i16(&mut rep, 7, 1024);
    put_i16(&mut rep, 9, -1024);
    put_i16(&mut rep, 11, 1024);
    put_i16(&mut rep, 13, -1024);
    put_i16(&mut rep, 15, 1024);
    put_i16(&mut rep, 17, -1024);
    put_i16(&mut rep, 19, 64);
    put_i16(&mut rep, 21, 64);
    // Accel plus/minus = ±8192 => 8192 LSB/g, zero bias.
    put_i16(&mut rep, 23, 8192);
    put_i16(&mut rep, 25, -8192);
    put_i16(&mut rep, 27, 8192);
    put_i16(&mut rep, 29, -8192);
    put_i16(&mut rep, 31, 8192);
    put_i16(&mut rep, 33, -8192);
    rep
}

fn synthetic_mac(seed: &str) -> [u8; 6] {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in seed.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    let bytes = hash.to_le_bytes();
    [
        (bytes[0] & 0xFE) | 0x02, // locally administered unicast MAC
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
    ]
}

/// Rewrite a Switch `OUTPUT 0x01` `Set Player Lights (0x30)` subcommand payload
/// to use JoyPair's active Switch-style player LED mask instead of Linux
/// `hid-nintendo`'s monotonic counter. Returns true if the packet was `0x01 / 0x30`.
fn rewrite_player_led_subcmd(payload: &mut [u8], led_mask: u8) -> bool {
    if payload.len() >= 12 && payload[0] == 0x01 && payload[10] == 0x30 {
        payload[11] = led_mask;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_only_player_led_subcommand() {
        let mut led_pkt = vec![0u8; 49];
        led_pkt[0] = 0x01;
        led_pkt[10] = 0x30;
        led_pkt[11] = 0x07; // P3 from hid-nintendo monotonic counter
        assert!(rewrite_player_led_subcmd(&mut led_pkt, 0x01));
        assert_eq!(led_pkt[11], 0x01);

        let mut rumble_pkt = vec![0u8; 10];
        rumble_pkt[0] = 0x10;
        assert!(!rewrite_player_led_subcmd(&mut rumble_pkt, 0x01));

        let mut other_subcmd = vec![0u8; 49];
        other_subcmd[0] = 0x01;
        other_subcmd[10] = 0x40; // Enable IMU
        other_subcmd[11] = 0x01;
        assert!(!rewrite_player_led_subcmd(&mut other_subcmd, 0x03));
        assert_eq!(other_subcmd[11], 0x01);
    }

    #[test]
    fn ds4_identity_calibration_has_exact_unity_scales() {
        let rep = ds4_identity_calibration_report();
        assert_eq!(rep[0], 0x02);
        let pitch_plus = i16::from_le_bytes([rep[7], rep[8]]);
        let pitch_minus = i16::from_le_bytes([rep[9], rep[10]]);
        let speed_plus = i16::from_le_bytes([rep[19], rep[20]]);
        let speed_minus = i16::from_le_bytes([rep[21], rep[22]]);
        let range = i32::from(pitch_plus) - i32::from(pitch_minus);
        let speed_2x = i32::from(speed_plus) + i32::from(speed_minus);
        assert_eq!(range / speed_2x, 16);

        let acc_plus = i16::from_le_bytes([rep[23], rep[24]]);
        let acc_minus = i16::from_le_bytes([rep[25], rep[26]]);
        assert_eq!((i32::from(acc_plus) - i32::from(acc_minus)) / 2, 8192);
    }

    #[test]
    fn hid_descriptors_are_non_empty_and_bounded() {
        assert!(!SWITCH_BT_HID_DESCRIPTOR.is_empty());
        assert!(SWITCH_BT_HID_DESCRIPTOR.len() < UHID_DATA_MAX);
        assert!(!DS4_USB_HID_DESCRIPTOR.is_empty());
        assert!(DS4_USB_HID_DESCRIPTOR.len() < UHID_DATA_MAX);
    }
}
