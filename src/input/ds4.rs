//! Virtual Sony DualShock 4 (`DS4_REPORT_EX`) packet encoding and Windows
//! ViGEmBus IOCTL client with full 6-axis gyroscope + accelerometer support.
//!
//! Steam Input, SDL2/SDL3, Dolphin, Cemu, and Ryujinx all read DualShock 4 HID
//! motion reports natively without needing any extra drivers beyond ViGEmBus.

use super::{
    imu::ImuReading,
    mapping::{
        self, A, B, BACK, DOWN, GamepadState, GUIDE, LB, LEFT, LTHUMB, RB, RIGHT, RTHUMB, START,
        UP, X, Y,
    },
};

/// Size of `DS4_REPORT_EX` (63 bytes, matching Sony DS4 USB report 0x01 minus report ID).
pub const DS4_REPORT_EX_SIZE: usize = 63;

/// Size of `DS4_SUBMIT_REPORT_EX` (`Size: u32`, `SerialNo: u32`, `Report: [u8; 63]`).
pub const DS4_SUBMIT_REPORT_EX_SIZE: usize = 8 + DS4_REPORT_EX_SIZE;

const DS4_DPAD_N: u16 = 0x0;
const DS4_DPAD_NE: u16 = 0x1;
const DS4_DPAD_E: u16 = 0x2;
const DS4_DPAD_SE: u16 = 0x3;
const DS4_DPAD_S: u16 = 0x4;
const DS4_DPAD_SW: u16 = 0x5;
const DS4_DPAD_W: u16 = 0x6;
const DS4_DPAD_NW: u16 = 0x7;
const DS4_DPAD_NONE: u16 = 0x8;

const DS4_SQUARE: u16 = 1 << 4;
const DS4_CROSS: u16 = 1 << 5;
const DS4_CIRCLE: u16 = 1 << 6;
const DS4_TRIANGLE: u16 = 1 << 7;
const DS4_L1: u16 = 1 << 8;
const DS4_R1: u16 = 1 << 9;
const DS4_L2: u16 = 1 << 10;
const DS4_R2: u16 = 1 << 11;
const DS4_SHARE: u16 = 1 << 12;
const DS4_OPTIONS: u16 = 1 << 13;
const DS4_L3: u16 = 1 << 14;
const DS4_R3: u16 = 1 << 15;

const DS4_SPECIAL_PS: u8 = 1 << 0;
const DS4_SPECIAL_TOUCHPAD: u8 = 1 << 1;

/// Full input state for a virtual DualShock 4 frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ds4Frame {
    pub gamepad: GamepadState,
    /// Capture button mapped to DS4 touchpad click for Steam screenshots/bindings.
    pub touchpad_click: bool,
    /// Battery bucket (`0, 2, 4, 6, 8`).
    pub battery: u8,
    pub charging: bool,
    /// Calibrated 6-axis IMU reading (if available).
    pub imu: Option<ImuReading>,
    /// Monotonic DS4 hardware timestamp (187.5 kHz ticks, 5.33 us per tick).
    pub timestamp: u16,
    /// Wrapping 6-bit DS4 report counter (`0..=63`, stored in `bSpecial` bits 2..7).
    pub counter: u8,
}

fn i16_axis_to_u8(value: i16, invert: bool) -> u8 {
    let v = if invert {
        -(i32::from(value))
    } else {
        i32::from(value)
    };
    // Map -32768..=32767 -> 0..=255 with 0 -> 128 (0x80).
    (((v + 32768) * 255 + 32767) / 65535).clamp(0, 255) as u8
}

fn dpad_hat(buttons: u16) -> u16 {
    let up = buttons & UP != 0;
    let down = buttons & DOWN != 0;
    let left = buttons & LEFT != 0;
    let right = buttons & RIGHT != 0;
    match (up, down, left, right) {
        (true, false, false, false) => DS4_DPAD_N,
        (true, false, false, true) => DS4_DPAD_NE,
        (false, false, false, true) => DS4_DPAD_E,
        (false, true, false, true) => DS4_DPAD_SE,
        (false, true, false, false) => DS4_DPAD_S,
        (false, true, true, false) => DS4_DPAD_SW,
        (false, false, true, false) => DS4_DPAD_W,
        (true, false, true, false) => DS4_DPAD_NW,
        _ => DS4_DPAD_NONE,
    }
}

/// Encode a `Ds4Frame` into the 63-byte `DS4_REPORT_EX` payload.
pub fn encode_ds4_report_ex(frame: &Ds4Frame) -> [u8; DS4_REPORT_EX_SIZE] {
    let g = &frame.gamepad;
    let mut out = [0u8; DS4_REPORT_EX_SIZE];

    // Thumbsticks: X is left->right (0..255), Y is up->down (0..255, inverted vs XInput).
    out[0] = i16_axis_to_u8(g.thumb_lx, false);
    out[1] = i16_axis_to_u8(g.thumb_ly, true);
    out[2] = i16_axis_to_u8(g.thumb_rx, false);
    out[3] = i16_axis_to_u8(g.thumb_ry, true);

    let mut w_buttons = dpad_hat(g.buttons);
    if g.buttons & X != 0 {
        w_buttons |= DS4_SQUARE;
    }
    if g.buttons & A != 0 {
        w_buttons |= DS4_CROSS;
    }
    if g.buttons & B != 0 {
        w_buttons |= DS4_CIRCLE;
    }
    if g.buttons & Y != 0 {
        w_buttons |= DS4_TRIANGLE;
    }
    if g.buttons & LB != 0 {
        w_buttons |= DS4_L1;
    }
    if g.buttons & RB != 0 {
        w_buttons |= DS4_R1;
    }
    if g.left_trigger > 0 {
        w_buttons |= DS4_L2;
    }
    if g.right_trigger > 0 {
        w_buttons |= DS4_R2;
    }
    if g.buttons & BACK != 0 {
        w_buttons |= DS4_SHARE;
    }
    if g.buttons & START != 0 {
        w_buttons |= DS4_OPTIONS;
    }
    if g.buttons & LTHUMB != 0 {
        w_buttons |= DS4_L3;
    }
    if g.buttons & RTHUMB != 0 {
        w_buttons |= DS4_R3;
    }
    out[4..6].copy_from_slice(&w_buttons.to_le_bytes());

    let mut special = (frame.counter & 0x3F) << 2;
    if g.buttons & GUIDE != 0 {
        special |= DS4_SPECIAL_PS;
    }
    if frame.touchpad_click {
        special |= DS4_SPECIAL_TOUCHPAD;
    }
    out[6] = special;

    out[7] = g.left_trigger;
    out[8] = g.right_trigger;

    // Monotonic 187.5 kHz timestamp (Steam/SDL integrates gyro using delta timestamp).
    out[9..11].copy_from_slice(&frame.timestamp.to_le_bytes());

    // Battery level (0..=255) and special nibble (0..=10 + 0x10 charging flag).
    let level_0_10 = ((u16::from(frame.battery.min(8)) * 10) / 8) as u8;
    out[11] = ((u16::from(frame.battery.min(8)) * 255) / 8) as u8;

    let (gyro, accel) = frame
        .imu
        .map(ImuReading::to_ds4_raw)
        .unwrap_or(([0, 0, 0], [0, 8192, 0]));
    out[12..14].copy_from_slice(&gyro[0].to_le_bytes());
    out[14..16].copy_from_slice(&gyro[1].to_le_bytes());
    out[16..18].copy_from_slice(&gyro[2].to_le_bytes());
    out[18..20].copy_from_slice(&accel[0].to_le_bytes());
    out[20..22].copy_from_slice(&accel[1].to_le_bytes());
    out[22..24].copy_from_slice(&accel[2].to_le_bytes());

    out[29] = (level_0_10 & 0x0F) | if frame.charging { 0x10 } else { 0x00 };

    // Mark both touchpad fingers as untouched (bit 7 set).
    out[32] = 0;
    out[34] = 0x80;
    out[38] = 0x80;

    let _ = mapping::UP; // keep mapping module link clear
    out
}

/// Encode a complete 71-byte `DS4_SUBMIT_REPORT_EX` buffer for `IOCTL_DS4_SUBMIT_REPORT`.
pub fn encode_ds4_submit_report_ex(serial_no: u32, frame: &Ds4Frame) -> [u8; DS4_SUBMIT_REPORT_EX_SIZE] {
    let mut packet = [0u8; DS4_SUBMIT_REPORT_EX_SIZE];
    packet[0..4].copy_from_slice(&(DS4_SUBMIT_REPORT_EX_SIZE as u32).to_le_bytes());
    packet[4..8].copy_from_slice(&serial_no.to_le_bytes());
    packet[8..71].copy_from_slice(&encode_ds4_report_ex(frame));
    packet
}

/// Convert elapsed microseconds to DS4's 187.5 kHz (5.333 us/tick) wrapping u16 timestamp.
pub fn micros_to_ds4_timestamp(elapsed_us: u128) -> u16 {
    ((elapsed_us.saturating_mul(3) / 16) & 0xFFFF) as u16
}

// =============================================================================
// Windows ViGEmBus IOCTL client for DualShock 4 Extended Reports
// =============================================================================

#[cfg(windows)]
pub(crate) mod win {
    use std::{ffi::c_void, mem, ptr};

    use windows::{
        Win32::{
            Devices::DeviceAndDriverInstallation::{
                DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
                SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
                SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
                SetupDiGetDeviceInterfaceDetailW,
            },
            Foundation::{
                CloseHandle, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GetLastError, HANDLE,
                INVALID_HANDLE_VALUE,
            },
            Storage::FileSystem::{
                CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
                FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            },
            System::{
                IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED},
                Threading::CreateEventW,
            },
        },
        core::{GUID, PCWSTR},
    };

    use crate::input::{mapping::GamepadState, rumble::RumbleMotors};

    use super::{DS4_SUBMIT_REPORT_EX_SIZE, Ds4Frame, encode_ds4_submit_report_ex};

    const GUID_VIGEM_BUS: GUID = GUID::from_values(
        0x96E42B22,
        0xF5E9,
        0x42F8,
        [0xB0, 0x43, 0xED, 0x0F, 0x93, 0x2F, 0x01, 0x4F],
    );

    const IOCTL_PLUGIN_TARGET: u32 = 0x2AA004;
    const IOCTL_UNPLUG_TARGET: u32 = 0x2AA008;
    const IOCTL_WAIT_DEVICE_READY: u32 = 0x2AA010;
    const IOCTL_XUSB_REQUEST_NOTIFICATION: u32 = 0x2AE804;
    const IOCTL_XUSB_SUBMIT_REPORT: u32 = 0x2AA808;
    const IOCTL_DS4_SUBMIT_REPORT: u32 = 0x2AA80C;
    const IOCTL_DS4_REQUEST_NOTIFICATION: u32 = 0x2AA810;

    const TARGET_TYPE_XBOX360_WIRED: i32 = 0;
    const TARGET_TYPE_DUALSHOCK4_WIRED: i32 = 2;
    const XBOX_VID: u16 = 0x045E;
    const XBOX_PID: u16 = 0x028E;
    const SONY_VID: u16 = 0x054C;
    const DS4_PID: u16 = 0x05C4;

    #[repr(C)]
    struct PluginTarget {
        size: u32,
        serial_no: u32,
        target_type: i32,
        vendor_id: u16,
        product_id: u16,
    }

    #[repr(C)]
    struct SerialOnly {
        size: u32,
        serial_no: u32,
    }

    #[repr(C)]
    struct XUsbSubmitReport {
        size: u32,
        serial_no: u32,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    }

    #[repr(C)]
    struct XUsbRequestNotification {
        size: u32,
        serial_no: u32,
        large_motor: u8,
        small_motor: u8,
        led_number: u8,
        _pad: u8,
    }

    #[repr(C)]
    struct Ds4RequestNotification {
        size: u32,
        serial_no: u32,
        large_motor: u8,
        small_motor: u8,
        lightbar_r: u8,
        lightbar_g: u8,
        lightbar_b: u8,
        _pad: [u8; 3],
    }

    /// A plugged-in virtual Xbox 360 controller speaking directly to ViGEmBus,
    /// with non-blocking overlapped rumble notifications.
    pub(crate) struct X360Target {
        device: HANDLE,
        event: HANDLE,
        notify_event: HANDLE,
        serial_no: u32,
        notify_overlapped: Box<OVERLAPPED>,
        notify_buf: Box<XUsbRequestNotification>,
        notify_pending: bool,
        rumble: RumbleMotors,
    }

    impl X360Target {
        pub(crate) fn connect_and_plugin() -> Result<Self, String> {
            let (device, event, notify_event, serial_no) =
                plugin_target(TARGET_TYPE_XBOX360_WIRED, XBOX_VID, XBOX_PID, "Xbox 360")?;
            let mut target = Self {
                device,
                event,
                notify_event,
                serial_no,
                notify_overlapped: Box::new(OVERLAPPED::default()),
                notify_buf: Box::new(XUsbRequestNotification {
                    size: mem::size_of::<XUsbRequestNotification>() as u32,
                    serial_no,
                    large_motor: 0,
                    small_motor: 0,
                    led_number: 0,
                    _pad: 0,
                }),
                notify_pending: false,
                rumble: RumbleMotors::OFF,
            };
            target.arm_notify();
            Ok(target)
        }

        pub(crate) fn update(&mut self, state: &GamepadState) -> Result<(), u32> {
            let mut report = XUsbSubmitReport {
                size: mem::size_of::<XUsbSubmitReport>() as u32,
                serial_no: self.serial_no,
                buttons: state.buttons,
                left_trigger: state.left_trigger,
                right_trigger: state.right_trigger,
                thumb_lx: state.thumb_lx,
                thumb_ly: state.thumb_ly,
                thumb_rx: state.thumb_rx,
                thumb_ry: state.thumb_ry,
            };
            ioctl_in(self.device, self.event, IOCTL_XUSB_SUBMIT_REPORT, &mut report)
        }

        /// Non-blocking poll for ViGEmBus rumble notifications.
        pub(crate) fn poll_rumble(&mut self) -> RumbleMotors {
            for _ in 0..4 {
                if !self.notify_pending {
                    self.arm_notify();
                    break;
                }
                let mut transferred = 0u32;
                let done = unsafe {
                    GetOverlappedResult(
                        self.device,
                        &*self.notify_overlapped,
                        &mut transferred,
                        false,
                    )
                };
                match done {
                    Ok(()) => {
                        self.notify_pending = false;
                        self.rumble = RumbleMotors {
                            large: self.notify_buf.large_motor,
                            small: self.notify_buf.small_motor,
                        };
                        tracing::debug!(
                            transferred,
                            large = self.notify_buf.large_motor,
                            small = self.notify_buf.small_motor,
                            led = self.notify_buf.led_number,
                            "ViGEmBus X360 notify"
                        );
                        self.arm_notify();
                    }
                    Err(_) => {
                        let err = unsafe { GetLastError() };
                        if err != ERROR_IO_INCOMPLETE {
                            tracing::warn!(error = err.0, "ViGEmBus X360 poll_rumble failed");
                            self.notify_pending = false;
                        }
                        break;
                    }
                }
            }
            self.rumble
        }

        fn arm_notify(&mut self) {
            self.notify_buf.size = mem::size_of::<XUsbRequestNotification>() as u32;
            self.notify_buf.serial_no = self.serial_no;
            self.notify_buf.large_motor = 0;
            self.notify_buf.small_motor = 0;
            *self.notify_overlapped = OVERLAPPED::default();
            self.notify_overlapped.hEvent = self.notify_event;
            let buf_ptr = (&mut *self.notify_buf as *mut XUsbRequestNotification).cast::<c_void>();
            let size = mem::size_of::<XUsbRequestNotification>() as u32;
            let res = unsafe {
                DeviceIoControl(
                    self.device,
                    IOCTL_XUSB_REQUEST_NOTIFICATION,
                    Some(buf_ptr),
                    size,
                    Some(buf_ptr),
                    size,
                    None,
                    Some(&mut *self.notify_overlapped),
                )
            };
            if res.is_ok() {
                self.rumble = RumbleMotors {
                    large: self.notify_buf.large_motor,
                    small: self.notify_buf.small_motor,
                };
                self.notify_pending = false;
                tracing::debug!(
                    large = self.rumble.large,
                    small = self.rumble.small,
                    "ViGEmBus X360 sync notify"
                );
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    self.notify_pending = true;
                } else {
                    tracing::warn!(error = err.0, "ViGEmBus X360 arm_notify failed");
                }
            }
        }
    }

    impl Drop for X360Target {
        fn drop(&mut self) {
            cancel_pending_io(self.device, &*self.notify_overlapped, self.notify_pending);
            unplug_and_close(self.device, self.event, self.notify_event, self.serial_no);
        }
    }

    /// A plugged-in virtual DualShock 4 controller speaking `DS4_REPORT_EX` directly
    /// to ViGEmBus, with non-blocking overlapped rumble notifications.
    pub(crate) struct Ds4Target {
        device: HANDLE,
        event: HANDLE,
        notify_event: HANDLE,
        serial_no: u32,
        notify_overlapped: Box<OVERLAPPED>,
        notify_buf: Box<Ds4RequestNotification>,
        notify_pending: bool,
        rumble: RumbleMotors,
    }

    impl Ds4Target {
        pub(crate) fn connect_and_plugin() -> Result<Self, String> {
            let (device, event, notify_event, serial_no) = plugin_target(
                TARGET_TYPE_DUALSHOCK4_WIRED,
                SONY_VID,
                DS4_PID,
                "DualShock 4",
            )?;
            let mut target = Self {
                device,
                event,
                notify_event,
                serial_no,
                notify_overlapped: Box::new(OVERLAPPED::default()),
                notify_buf: Box::new(Ds4RequestNotification {
                    size: mem::size_of::<Ds4RequestNotification>() as u32,
                    serial_no,
                    large_motor: 0,
                    small_motor: 0,
                    lightbar_r: 0,
                    lightbar_g: 0,
                    lightbar_b: 0,
                    _pad: [0; 3],
                }),
                notify_pending: false,
                rumble: RumbleMotors::OFF,
            };
            target.arm_notify();
            Ok(target)
        }

        pub(crate) fn update_ex(&mut self, frame: &Ds4Frame) -> Result<(), u32> {
            let mut packet: [u8; DS4_SUBMIT_REPORT_EX_SIZE] =
                encode_ds4_submit_report_ex(self.serial_no, frame);
            ioctl_in(self.device, self.event, IOCTL_DS4_SUBMIT_REPORT, &mut packet)
        }

        /// Non-blocking poll for ViGEmBus DS4 rumble notifications.
        pub(crate) fn poll_rumble(&mut self) -> RumbleMotors {
            for _ in 0..4 {
                if !self.notify_pending {
                    self.arm_notify();
                    break;
                }
                let mut transferred = 0u32;
                let done = unsafe {
                    GetOverlappedResult(
                        self.device,
                        &*self.notify_overlapped,
                        &mut transferred,
                        false,
                    )
                };
                match done {
                    Ok(()) => {
                        self.notify_pending = false;
                        self.rumble = RumbleMotors {
                            large: self.notify_buf.large_motor,
                            small: self.notify_buf.small_motor,
                        };
                        tracing::debug!(
                            transferred,
                            large = self.notify_buf.large_motor,
                            small = self.notify_buf.small_motor,
                            r = self.notify_buf.lightbar_r,
                            g = self.notify_buf.lightbar_g,
                            b = self.notify_buf.lightbar_b,
                            "ViGEmBus DS4 notify"
                        );
                        self.arm_notify();
                    }
                    Err(_) => {
                        let err = unsafe { GetLastError() };
                        if err != ERROR_IO_INCOMPLETE {
                            tracing::warn!(error = err.0, "ViGEmBus DS4 poll_rumble failed");
                            self.notify_pending = false;
                        }
                        break;
                    }
                }
            }
            self.rumble
        }

        fn arm_notify(&mut self) {
            self.notify_buf.size = mem::size_of::<Ds4RequestNotification>() as u32;
            self.notify_buf.serial_no = self.serial_no;
            self.notify_buf.large_motor = 0;
            self.notify_buf.small_motor = 0;
            *self.notify_overlapped = OVERLAPPED::default();
            self.notify_overlapped.hEvent = self.notify_event;
            let buf_ptr = (&mut *self.notify_buf as *mut Ds4RequestNotification).cast::<c_void>();
            let size = mem::size_of::<Ds4RequestNotification>() as u32;
            let res = unsafe {
                DeviceIoControl(
                    self.device,
                    IOCTL_DS4_REQUEST_NOTIFICATION,
                    Some(buf_ptr),
                    size,
                    Some(buf_ptr),
                    size,
                    None,
                    Some(&mut *self.notify_overlapped),
                )
            };
            if res.is_ok() {
                self.rumble = RumbleMotors {
                    large: self.notify_buf.large_motor,
                    small: self.notify_buf.small_motor,
                };
                self.notify_pending = false;
                tracing::debug!(
                    large = self.rumble.large,
                    small = self.rumble.small,
                    "ViGEmBus DS4 sync notify"
                );
            } else {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    self.notify_pending = true;
                } else {
                    tracing::warn!(error = err.0, size, "ViGEmBus DS4 arm_notify failed");
                }
            }
        }
    }

    impl Drop for Ds4Target {
        fn drop(&mut self) {
            cancel_pending_io(self.device, &*self.notify_overlapped, self.notify_pending);
            unplug_and_close(self.device, self.event, self.notify_event, self.serial_no);
        }
    }

    fn plugin_target(
        target_type: i32,
        vendor_id: u16,
        product_id: u16,
        label: &str,
    ) -> Result<(HANDLE, HANDLE, HANDLE, u32), String> {
        let device = open_vigem_bus()?;
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|e| format!("Couldn't create ViGEmBus event: {e}"))?;
        let notify_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(event);
                    let _ = CloseHandle(device);
                }
                return Err(format!("Couldn't create ViGEmBus notify event: {e}"));
            }
        };

        let mut serial_no = 0u32;
        for candidate in 1..=128u32 {
            let mut plugin = PluginTarget {
                size: mem::size_of::<PluginTarget>() as u32,
                serial_no: candidate,
                target_type,
                vendor_id,
                product_id,
            };
            if ioctl_in(device, event, IOCTL_PLUGIN_TARGET, &mut plugin).is_ok() {
                serial_no = candidate;
                break;
            }
        }
        if serial_no == 0 {
            unsafe {
                let _ = CloseHandle(notify_event);
                let _ = CloseHandle(event);
                let _ = CloseHandle(device);
            }
            return Err(format!(
                "ViGEmBus had no free slot for a virtual {label} controller."
            ));
        }

        let mut wait = SerialOnly {
            size: mem::size_of::<SerialOnly>() as u32,
            serial_no,
        };
        if let Err(code) = ioctl_in(device, event, IOCTL_WAIT_DEVICE_READY, &mut wait)
            && code != 1
        {
            unplug_and_close(device, event, notify_event, serial_no);
            return Err(format!(
                "Virtual {label} wasn't ready (Win32 error {code})."
            ));
        }
        Ok((device, event, notify_event, serial_no))
    }

    fn cancel_pending_io(device: HANDLE, overlapped: &OVERLAPPED, pending: bool) {
        if !pending {
            return;
        }
        unsafe {
            let _ = CancelIoEx(device, Some(overlapped));
            let mut transferred = 0u32;
            let _ = GetOverlappedResult(device, overlapped, &mut transferred, true);
        }
    }

    fn unplug_and_close(device: HANDLE, event: HANDLE, notify_event: HANDLE, serial_no: u32) {
        if serial_no != 0 {
            let mut unplug = SerialOnly {
                size: mem::size_of::<SerialOnly>() as u32,
                serial_no,
            };
            let _ = ioctl_in(device, event, IOCTL_UNPLUG_TARGET, &mut unplug);
        }
        unsafe {
            let _ = CloseHandle(notify_event);
            let _ = CloseHandle(event);
            let _ = CloseHandle(device);
        }
    }

    fn ioctl_in<T>(device: HANDLE, event: HANDLE, code: u32, payload: &mut T) -> Result<(), u32> {
        let mut transferred = 0u32;
        let mut overlapped = OVERLAPPED::default();
        overlapped.hEvent = event;
        unsafe {
            if DeviceIoControl(
                device,
                code,
                Some((payload as *mut T).cast::<c_void>()),
                mem::size_of::<T>() as u32,
                None,
                0,
                Some(&mut transferred),
                Some(&mut overlapped),
            )
            .is_ok()
            {
                return Ok(());
            }
            let err = GetLastError();
            if err != ERROR_IO_PENDING {
                return Err(err.0);
            }
            if GetOverlappedResult(device, &overlapped, &mut transferred, true).is_err() {
                return Err(GetLastError().0);
            }
        }
        Ok(())
    }

    fn open_vigem_bus() -> Result<HANDLE, String> {
        unsafe {
            let info = SetupDiGetClassDevsW(
                Some(&GUID_VIGEM_BUS),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
            .map_err(|e| format!("Couldn't query ViGEmBus device interface: {e}"))?;

            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(info, None, &GUID_VIGEM_BUS, 0, &mut iface).is_err() {
                let _ = SetupDiDestroyDeviceInfoList(info);
                return Err("ViGEmBus driver isn't installed or running.".into());
            }

            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                info,
                &iface,
                None,
                0,
                Some(&mut required),
                None,
            );
            if required == 0 {
                let _ = SetupDiDestroyDeviceInfoList(info);
                return Err("Couldn't read ViGEmBus device path.".into());
            }

            let mut buf = vec![0u8; required as usize];
            let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(
                info,
                &iface,
                Some(detail),
                required,
                None,
                None,
            )
            .is_err()
            {
                let _ = SetupDiDestroyDeviceInfoList(info);
                return Err("Couldn't resolve ViGEmBus device path.".into());
            }

            let path_ptr = ptr::addr_of!((*detail).DevicePath).cast::<u16>();
            let handle = CreateFileW(
                PCWSTR(path_ptr),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
                None,
            );
            let _ = SetupDiDestroyDeviceInfoList(info);

            match handle {
                Ok(h) if h != INVALID_HANDLE_VALUE => Ok(h),
                Ok(_) => Err("ViGEmBus returned an invalid handle.".into()),
                Err(e) => Err(format!("Couldn't open ViGEmBus device: {e}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_ds4_report_has_center_sticks_neutral_dpad_and_untouched_pad() {
        let packet = encode_ds4_submit_report_ex(7, &Ds4Frame::default());
        assert_eq!(packet.len(), 71);
        assert_eq!(u32::from_le_bytes(packet[0..4].try_into().unwrap()), 71);
        assert_eq!(u32::from_le_bytes(packet[4..8].try_into().unwrap()), 7);
        // Sticks centered at 0x80
        assert_eq!(&packet[8..12], &[0x80, 0x80, 0x80, 0x80]);
        // D-pad neutral = 8
        assert_eq!(u16::from_le_bytes(packet[12..14].try_into().unwrap()), 8);
        // Untouched touchpad fingers
        assert_eq!(packet[8 + 34], 0x80);
        assert_eq!(packet[8 + 38], 0x80);
    }

    #[test]
    fn encodes_buttons_inverted_y_stick_timestamp_and_imu() {
        let frame = Ds4Frame {
            gamepad: GamepadState {
                buttons: A | UP | RIGHT | LB | START,
                left_trigger: 255,
                right_trigger: 0,
                thumb_lx: i16::MAX,
                thumb_ly: i16::MAX, // UP -> 0x00 in DS4
                thumb_rx: 0,
                thumb_ry: i16::MIN, // DOWN -> 0xFF in DS4
            },
            touchpad_click: true,
            battery: 8,
            charging: true,
            imu: Some(ImuReading {
                accel_g: [0.0, 1.0, 0.0],
                gyro_dps: [10.0, -20.0, 5.0],
            }),
            timestamp: 0x1234,
            counter: 5,
        };
        let report = encode_ds4_report_ex(&frame);
        assert_eq!(report[0], 0xFF);
        assert_eq!(report[1], 0x00);
        assert_eq!(report[2], 0x80);
        assert_eq!(report[3], 0xFF);

        let buttons = u16::from_le_bytes(report[4..6].try_into().unwrap());
        assert_eq!(buttons & 0x0F, DS4_DPAD_NE);
        assert_ne!(buttons & DS4_CROSS, 0);
        assert_ne!(buttons & DS4_L1, 0);
        assert_ne!(buttons & DS4_L2, 0);
        assert_ne!(buttons & DS4_OPTIONS, 0);
        assert_eq!(report[6], DS4_SPECIAL_TOUCHPAD | (5 << 2));
        assert_eq!(u16::from_le_bytes(report[9..11].try_into().unwrap()), 0x1234);
        assert_eq!(i16::from_le_bytes(report[12..14].try_into().unwrap()), -160);
        assert_eq!(i16::from_le_bytes(report[14..16].try_into().unwrap()), -320);
        assert_eq!(i16::from_le_bytes(report[16..18].try_into().unwrap()), 80);
        assert_eq!(i16::from_le_bytes(report[20..22].try_into().unwrap()), 8192);
        assert_eq!(report[29], 0x1A); // 10 (0x0A) | charging (0x10)
    }
}
