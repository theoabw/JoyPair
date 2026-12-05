//! Pure-Rust Linux `/dev/uinput` virtual Xbox 360 gamepad with force-feedback
//! (`FF_RUMBLE`) passthrough. Zero external C dependencies.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::fs::OpenOptionsExt,
};

use super::{
    GamepadState,
    mapping::{A, B, BACK, DOWN, GUIDE, LB, LEFT, LTHUMB, RB, RIGHT, RTHUMB, START, UP, X, Y},
    rumble::RumbleMotors,
};

// Linux input / uinput constants (verified against linux/uinput.h & linux/input.h)
const BUS_USB: u16 = 0x0003;
const XBOX360_VENDOR: u16 = 0x045E;
const XBOX360_PRODUCT: u16 = 0x028E;
const XBOX360_VERSION: u16 = 0x0110;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;

const SYN_REPORT: u16 = 0x00;

const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;

const FF_RUMBLE: u16 = 0x50;

// Standard Linux xpad gamepad button codes
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13A;
const BTN_START: u16 = 0x13B;
const BTN_MODE: u16 = 0x13C;
const BTN_THUMBL: u16 = 0x13D;
const BTN_THUMBR: u16 = 0x13E;

// Standard Linux xpad absolute axis codes
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

// uinput ioctl numbers (x86_64/arm64 Linux ABI)
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405C_5503;
const UI_ABS_SETUP: libc::c_ulong = 0x401C_5504;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_SET_ABSBIT: libc::c_ulong = 0x4004_5567;
const UI_SET_FFBIT: libc::c_ulong = 0x4004_556B;
const UI_BEGIN_FF_UPLOAD: libc::c_ulong = 0xC068_55C8;
const UI_END_FF_UPLOAD: libc::c_ulong = 0x4068_55C9;
const UI_BEGIN_FF_ERASE: libc::c_ulong = 0xC00C_55CA;
const UI_END_FF_ERASE: libc::c_ulong = 0x400C_55CB;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UinputAbsSetup {
    code: u16,
    _pad: u16,
    absinfo: InputAbsInfo,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputEvent {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
    type_: u16,
    code: u16,
    value: i32,
}

/// Binary-compatible 48-byte `struct ff_effect` from `<linux/input.h>`.
/// `u.rumble.strong_magnitude` lives at bytes 16..18 and `weak_magnitude` at 18..20.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfEffectRaw {
    type_: u16,
    id: i16,
    direction: u16,
    _trigger_and_replay: [u8; 10],
    u: [u8; 32],
}

impl FfEffectRaw {
    fn rumble_motors(&self) -> RumbleMotors {
        if self.type_ != FF_RUMBLE {
            return RumbleMotors::OFF;
        }
        let strong = u16::from_ne_bytes([self.u[0], self.u[1]]);
        let weak = u16::from_ne_bytes([self.u[2], self.u[3]]);
        RumbleMotors {
            large: (strong >> 8) as u8,
            small: (weak >> 8) as u8,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UinputFfUpload {
    request_id: u32,
    retval: i32,
    effect: FfEffectRaw,
    old: FfEffectRaw,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UinputFfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

/// Check whether `/dev/uinput` can be opened for read/write by the current user.
pub fn is_uinput_accessible() -> Result<(), String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/uinput")
        .map(|_| ())
        .map_err(|err| {
            if err.raw_os_error() == Some(libc::ENODEV)
                && crate::direct_hci::transport_linux::kernel_modules_dir_missing()
            {
                "/dev/uinput kernel module isn't loaded (your kernel was updated since boot — reboot once to load uhid/uinput).".into()
            } else if err.raw_os_error() == Some(libc::ENODEV) {
                "/dev/uinput kernel module isn't loaded yet — click Enable access (Polkit) to run `modprobe uinput` and configure udev.".into()
            } else {
                format!(
                    "/dev/uinput isn't accessible ({err}). Click Enable access (Polkit) to configure udev."
                )
            }
        })
}

pub struct UinputXbox360 {
    file: File,
    effects: HashMap<i16, RumbleMotors>,
    active_rumble: RumbleMotors,
}

impl UinputXbox360 {
    pub fn create(label: &str) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/uinput")
            .map_err(|e| format!("Couldn't open /dev/uinput: {e}"))?;
        let fd = file.as_raw_fd();

        ioctl_int(fd, UI_SET_EVBIT, EV_KEY as i32)?;
        ioctl_int(fd, UI_SET_EVBIT, EV_ABS as i32)?;
        ioctl_int(fd, UI_SET_EVBIT, EV_FF as i32)?;
        ioctl_int(fd, UI_SET_FFBIT, FF_RUMBLE as i32)?;

        for key in [
            BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START,
            BTN_MODE, BTN_THUMBL, BTN_THUMBR,
        ] {
            ioctl_int(fd, UI_SET_KEYBIT, key as i32)?;
        }

        for (axis, min, max, fuzz, flat) in [
            (ABS_X, -32768, 32767, 16, 128),
            (ABS_Y, -32768, 32767, 16, 128),
            (ABS_RX, -32768, 32767, 16, 128),
            (ABS_RY, -32768, 32767, 16, 128),
            (ABS_Z, 0, 255, 0, 0),
            (ABS_RZ, 0, 255, 0, 0),
            (ABS_HAT0X, -1, 1, 0, 0),
            (ABS_HAT0Y, -1, 1, 0, 0),
        ] {
            ioctl_int(fd, UI_SET_ABSBIT, axis as i32)?;
            let abs = UinputAbsSetup {
                code: axis,
                _pad: 0,
                absinfo: InputAbsInfo {
                    value: 0,
                    minimum: min,
                    maximum: max,
                    fuzz,
                    flat,
                    resolution: 0,
                },
            };
            let rc = unsafe { libc::ioctl(fd, UI_ABS_SETUP as _, &abs as *const UinputAbsSetup) };
            if rc < 0 {
                return Err(format!(
                    "UI_ABS_SETUP(axis={axis}) failed: {}",
                    io::Error::last_os_error()
                ));
            }
        }

        let mut name = [0u8; 80];
        let full_name = if label.is_empty() {
            "Microsoft X-Box 360 pad".to_string()
        } else {
            format!("Microsoft X-Box 360 pad ({label})")
        };
        let bytes = full_name.as_bytes();
        let copy_len = bytes.len().min(name.len() - 1);
        name[..copy_len].copy_from_slice(&bytes[..copy_len]);

        let setup = UinputSetup {
            id: InputId {
                bustype: BUS_USB,
                vendor: XBOX360_VENDOR,
                product: XBOX360_PRODUCT,
                version: XBOX360_VERSION,
            },
            name,
            ff_effects_max: 16,
        };
        let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP as _, &setup as *const UinputSetup) };
        if rc < 0 {
            return Err(format!(
                "UI_DEV_SETUP failed: {}",
                io::Error::last_os_error()
            ));
        }
        let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE as _) };
        if rc < 0 {
            return Err(format!(
                "UI_DEV_CREATE failed: {}",
                io::Error::last_os_error()
            ));
        }

        Ok(Self {
            file,
            effects: HashMap::new(),
            active_rumble: RumbleMotors::OFF,
        })
    }

    pub fn update(&mut self, state: &GamepadState) -> Result<(), String> {
        let mut events = Vec::with_capacity(22);
        let push = |out: &mut Vec<InputEvent>, type_: u16, code: u16, value: i32| {
            out.push(InputEvent {
                tv_sec: 0,
                tv_usec: 0,
                type_,
                code,
                value,
            });
        };

        let b = state.buttons;
        push(&mut events, EV_KEY, BTN_SOUTH, i32::from((b & A) != 0));
        push(&mut events, EV_KEY, BTN_EAST, i32::from((b & B) != 0));
        push(&mut events, EV_KEY, BTN_WEST, i32::from((b & X) != 0));
        push(&mut events, EV_KEY, BTN_NORTH, i32::from((b & Y) != 0));
        push(&mut events, EV_KEY, BTN_TL, i32::from((b & LB) != 0));
        push(&mut events, EV_KEY, BTN_TR, i32::from((b & RB) != 0));
        push(&mut events, EV_KEY, BTN_SELECT, i32::from((b & BACK) != 0));
        push(&mut events, EV_KEY, BTN_START, i32::from((b & START) != 0));
        push(&mut events, EV_KEY, BTN_MODE, i32::from((b & GUIDE) != 0));
        push(&mut events, EV_KEY, BTN_THUMBL, i32::from((b & LTHUMB) != 0));
        push(&mut events, EV_KEY, BTN_THUMBR, i32::from((b & RTHUMB) != 0));

        // Linux evdev Y axes are positive-down (opposite of XInput positive-up).
        push(&mut events, EV_ABS, ABS_X, i32::from(state.thumb_lx));
        push(
            &mut events,
            EV_ABS,
            ABS_Y,
            -i32::from(state.thumb_ly).clamp(-32767, 32767),
        );
        push(&mut events, EV_ABS, ABS_RX, i32::from(state.thumb_rx));
        push(
            &mut events,
            EV_ABS,
            ABS_RY,
            -i32::from(state.thumb_ry).clamp(-32767, 32767),
        );
        push(&mut events, EV_ABS, ABS_Z, i32::from(state.left_trigger));
        push(&mut events, EV_ABS, ABS_RZ, i32::from(state.right_trigger));

        let hat_x = i32::from((b & RIGHT) != 0) - i32::from((b & LEFT) != 0);
        let hat_y = i32::from((b & DOWN) != 0) - i32::from((b & UP) != 0);
        push(&mut events, EV_ABS, ABS_HAT0X, hat_x);
        push(&mut events, EV_ABS, ABS_HAT0Y, hat_y);
        push(&mut events, EV_SYN, SYN_REPORT, 0);

        let bytes = unsafe {
            std::slice::from_raw_parts(
                events.as_ptr() as *const u8,
                events.len() * std::mem::size_of::<InputEvent>(),
            )
        };
        self.file
            .write_all(bytes)
            .map_err(|e| format!("uinput write failed: {e}"))
    }

    /// Drain pending force-feedback upload/erase/play events and return the
    /// latest desired 2-motor rumble intensities.
    pub fn poll_rumble(&mut self) -> RumbleMotors {
        let ev_size = std::mem::size_of::<InputEvent>();
        let mut buf = [0u8; std::mem::size_of::<InputEvent>()];
        let fd = self.file.as_raw_fd();

        for _ in 0..16 {
            match self.file.read(&mut buf) {
                Ok(n) if n == ev_size => {
                    let ev: InputEvent = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
                    match ev.type_ {
                        EV_UINPUT if ev.code == UI_FF_UPLOAD => {
                            let mut upload = UinputFfUpload {
                                request_id: ev.value as u32,
                                ..UinputFfUpload::default()
                            };
                            let rc = unsafe {
                                libc::ioctl(
                                    fd,
                                    UI_BEGIN_FF_UPLOAD as _,
                                    &mut upload as *mut UinputFfUpload,
                                )
                            };
                            if rc == 0 {
                                let motors = upload.effect.rumble_motors();
                                self.effects.insert(upload.effect.id, motors);
                                upload.retval = 0;
                                unsafe {
                                    libc::ioctl(
                                        fd,
                                        UI_END_FF_UPLOAD as _,
                                        &upload as *const UinputFfUpload,
                                    );
                                }
                            }
                        }
                        EV_UINPUT if ev.code == UI_FF_ERASE => {
                            let mut erase = UinputFfErase {
                                request_id: ev.value as u32,
                                ..UinputFfErase::default()
                            };
                            let rc = unsafe {
                                libc::ioctl(
                                    fd,
                                    UI_BEGIN_FF_ERASE as _,
                                    &mut erase as *mut UinputFfErase,
                                )
                            };
                            if rc == 0 {
                                self.effects.remove(&(erase.effect_id as i16));
                                erase.retval = 0;
                                unsafe {
                                    libc::ioctl(
                                        fd,
                                        UI_END_FF_ERASE as _,
                                        &erase as *const UinputFfErase,
                                    );
                                }
                            }
                        }
                        EV_FF => {
                            let effect_id = ev.code as i16;
                            if ev.value > 0 {
                                if let Some(&motors) = self.effects.get(&effect_id) {
                                    self.active_rumble = motors;
                                }
                            } else {
                                self.active_rumble = RumbleMotors::OFF;
                            }
                        }
                        _ => {}
                    }
                }
                _ => break,
            }
        }
        self.active_rumble
    }
}

impl Drop for UinputXbox360 {
    fn drop(&mut self) {
        unsafe {
            libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _);
        }
    }
}

fn ioctl_int(fd: libc::c_int, req: libc::c_ulong, val: libc::c_int) -> Result<(), String> {
    let rc = unsafe { libc::ioctl(fd, req as _, val) };
    if rc < 0 {
        Err(format!(
            "uinput ioctl 0x{req:X}({val}) failed: {}",
            io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uinput_abi_struct_sizes_match_linux_kernel() {
        assert_eq!(std::mem::size_of::<UinputSetup>(), 92);
        assert_eq!(std::mem::size_of::<UinputAbsSetup>(), 28);
        assert_eq!(std::mem::size_of::<FfEffectRaw>(), 48);
        assert_eq!(std::mem::size_of::<UinputFfUpload>(), 104);
        assert_eq!(std::mem::size_of::<UinputFfErase>(), 12);
    }

    #[test]
    fn ff_rumble_effect_decodes_strong_and_weak_motors() {
        let mut eff = FfEffectRaw {
            type_: FF_RUMBLE,
            id: 1,
            ..FfEffectRaw::default()
        };
        eff.u[0..2].copy_from_slice(&0xC000u16.to_ne_bytes());
        eff.u[2..4].copy_from_slice(&0x4000u16.to_ne_bytes());
        assert_eq!(
            eff.rumble_motors(),
            RumbleMotors {
                large: 0xC0,
                small: 0x40,
            }
        );
    }
}
