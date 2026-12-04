//! Map Nintendo controller state to a virtual Xbox 360 gamepad.
//!
//! The default swap preserves physical button positions: Nintendo B becomes
//! Xbox A, Nintendo A becomes Xbox B, and the same for X/Y. Turning `swap_ab_xy`
//! on keeps the printed labels instead. This follows the default behavior users
//! expect from BetterJoy's XInput mode.

use super::{ControllerInput, protocol::Buttons};

pub const UP: u16 = 0x0001;
pub const DOWN: u16 = 0x0002;
pub const LEFT: u16 = 0x0004;
pub const RIGHT: u16 = 0x0008;
pub const START: u16 = 0x0010;
pub const BACK: u16 = 0x0020;
pub const LTHUMB: u16 = 0x0040;
pub const RTHUMB: u16 = 0x0080;
pub const LB: u16 = 0x0100;
pub const RB: u16 = 0x0200;
pub const GUIDE: u16 = 0x0400;
pub const A: u16 = 0x1000;
pub const B: u16 = 0x2000;
pub const X: u16 = 0x4000;
pub const Y: u16 = 0x8000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

impl GamepadState {
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    fn with_face(mut self, buttons: &Buttons, swap: bool) -> Self {
        let (a, b, x, y) = if swap {
            (buttons.a, buttons.b, buttons.x, buttons.y)
        } else {
            (buttons.b, buttons.a, buttons.y, buttons.x)
        };
        if a {
            self.buttons |= A;
        }
        if b {
            self.buttons |= B;
        }
        if x {
            self.buttons |= X;
        }
        if y {
            self.buttons |= Y;
        }
        self
    }

    fn with_dpad(mut self, buttons: &Buttons) -> Self {
        if buttons.dpad_up {
            self.buttons |= UP;
        }
        if buttons.dpad_down {
            self.buttons |= DOWN;
        }
        if buttons.dpad_left {
            self.buttons |= LEFT;
        }
        if buttons.dpad_right {
            self.buttons |= RIGHT;
        }
        self
    }

    fn with_shared(mut self, buttons: &Buttons) -> Self {
        if buttons.minus {
            self.buttons |= BACK;
        }
        if buttons.plus {
            self.buttons |= START;
        }
        if buttons.home {
            self.buttons |= GUIDE;
        }
        if buttons.stick_left {
            self.buttons |= LTHUMB;
        }
        if buttons.stick_right {
            self.buttons |= RTHUMB;
        }
        self
    }
}

fn axis(value: f32) -> i16 {
    (value.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

/// Combine a left and right Joy-Con into one Xbox 360 controller.
pub fn map_merged(
    left: Option<&ControllerInput>,
    right: Option<&ControllerInput>,
    swap: bool,
) -> GamepadState {
    let mut state = GamepadState::default();
    if let Some(left) = left {
        state = state.with_dpad(&left.buttons).with_shared(&left.buttons);
        state.thumb_lx = axis(left.left_stick.x);
        state.thumb_ly = axis(left.left_stick.y);
        if left.buttons.l {
            state.buttons |= LB;
        }
        if left.buttons.zl {
            state.left_trigger = u8::MAX;
        }
    }
    if let Some(right) = right {
        state = state
            .with_face(&right.buttons, swap)
            .with_shared(&right.buttons);
        state.thumb_rx = axis(right.right_stick.x);
        state.thumb_ry = axis(right.right_stick.y);
        if right.buttons.r {
            state.buttons |= RB;
        }
        if right.buttons.zr {
            state.right_trigger = u8::MAX;
        }
    }
    state
}

pub fn map_pro(controller: &ControllerInput, swap: bool) -> GamepadState {
    let buttons = &controller.buttons;
    let mut state = GamepadState::default()
        .with_face(buttons, swap)
        .with_dpad(buttons)
        .with_shared(buttons);
    state.thumb_lx = axis(controller.left_stick.x);
    state.thumb_ly = axis(controller.left_stick.y);
    state.thumb_rx = axis(controller.right_stick.x);
    state.thumb_ry = axis(controller.right_stick.y);
    if buttons.l {
        state.buttons |= LB;
    }
    if buttons.r {
        state.buttons |= RB;
    }
    if buttons.zl {
        state.left_trigger = u8::MAX;
    }
    if buttons.zr {
        state.right_trigger = u8::MAX;
    }
    state
}

/// One Joy-Con used on its own. The D-pad is the face-button cluster on the
/// left controller, and the stick is placed on the left stick for usability.
pub fn map_single(controller: &ControllerInput, swap: bool) -> GamepadState {
    let buttons = &controller.buttons;
    let mut state = GamepadState::default().with_shared(buttons);
    match controller.kind.side() {
        Some(crate::bluetooth::Side::Left) => {
            let dpad_as_face = Buttons {
                a: buttons.dpad_down,
                b: buttons.dpad_right,
                x: buttons.dpad_up,
                y: buttons.dpad_left,
                ..Buttons::default()
            };
            state = state.with_face(&dpad_as_face, swap);
            state.thumb_lx = axis(controller.left_stick.x);
            state.thumb_ly = axis(controller.left_stick.y);
            if buttons.l || buttons.sl {
                state.buttons |= LB;
            }
            if buttons.sr {
                state.buttons |= RB;
            }
            if buttons.zl {
                state.left_trigger = u8::MAX;
            }
        }
        Some(crate::bluetooth::Side::Right) => {
            state = state.with_face(buttons, swap);
            state.thumb_lx = axis(controller.right_stick.x);
            state.thumb_ly = axis(controller.right_stick.y);
            if buttons.sl {
                state.buttons |= LB;
            }
            if buttons.r || buttons.sr {
                state.buttons |= RB;
            }
            if buttons.zr {
                state.right_trigger = u8::MAX;
            }
        }
        None => return map_pro(controller, swap),
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::protocol::{Buttons, ControllerKind, Stick};

    fn controller(kind: ControllerKind) -> ControllerInput {
        ControllerInput {
            key: "key".into(),
            kind,
            link: crate::input::protocol::Link::Bluetooth,
            battery: 6,
            charging: false,
            buttons: Buttons::default(),
            left_stick: Stick::default(),
            right_stick: Stick::default(),
            imu: None,
        }
    }

    #[test]
    fn merged_mapping_uses_both_halves() {
        let mut left = controller(ControllerKind::JoyConLeft);
        left.buttons.dpad_up = true;
        left.buttons.l = true;
        left.buttons.zl = true;
        left.buttons.minus = true;
        left.buttons.stick_left = true;
        left.left_stick = Stick {
            x: 0.5,
            y: -0.25,
            ..Stick::default()
        };
        let mut right = controller(ControllerKind::JoyConRight);
        right.buttons.a = true;
        right.buttons.b = true;
        right.buttons.r = true;
        right.buttons.zr = true;
        right.buttons.plus = true;
        right.buttons.home = true;
        right.right_stick = Stick {
            x: -0.75,
            y: 0.5,
            ..Stick::default()
        };
        let state = map_merged(Some(&left), Some(&right), false);
        assert!(state.buttons & UP != 0);
        assert!(state.buttons & LB != 0);
        assert!(state.buttons & BACK != 0);
        assert!(state.buttons & LTHUMB != 0);
        assert!(state.buttons & RB != 0);
        assert!(state.buttons & START != 0);
        assert!(state.buttons & GUIDE != 0);
        assert!(state.buttons & A != 0, "Nintendo B maps to Xbox A");
        assert!(state.buttons & B != 0, "Nintendo A maps to Xbox B");
        assert_eq!(state.left_trigger, u8::MAX);
        assert_eq!(state.right_trigger, u8::MAX);
        assert_eq!(state.thumb_lx, axis(0.5));
        assert_eq!(state.thumb_ly, axis(-0.25));
        assert_eq!(state.thumb_rx, axis(-0.75));
        assert_eq!(state.thumb_ry, axis(0.5));
    }

    #[test]
    fn swap_preserves_printed_labels_instead_of_positions() {
        let mut right = controller(ControllerKind::JoyConRight);
        right.buttons.a = true;
        right.buttons.x = true;
        let normal = map_merged(None, Some(&right), false);
        assert!(normal.buttons & B != 0);
        assert!(normal.buttons & Y != 0);
        let swapped = map_merged(None, Some(&right), true);
        assert!(swapped.buttons & A != 0);
        assert!(swapped.buttons & X != 0);
    }

    #[test]
    fn pro_mapping_uses_both_sticks_and_all_buttons() {
        let mut pro = controller(ControllerKind::ProController);
        pro.buttons.a = true;
        pro.buttons.dpad_left = true;
        pro.buttons.l = true;
        pro.buttons.zr = true;
        pro.buttons.stick_right = true;
        pro.left_stick = Stick {
            x: 0.1,
            y: 0.2,
            ..Stick::default()
        };
        pro.right_stick = Stick {
            x: -0.3,
            y: -0.4,
            ..Stick::default()
        };
        let state = map_pro(&pro, false);
        assert!(state.buttons & B != 0);
        assert!(state.buttons & LEFT != 0);
        assert!(state.buttons & LB != 0);
        assert!(state.buttons & RTHUMB != 0);
        assert_eq!(state.right_trigger, u8::MAX);
        assert_eq!(state.thumb_lx, axis(0.1));
        assert_eq!(state.thumb_ry, axis(-0.4));
    }

    #[test]
    fn single_left_uses_dpad_as_face_and_stick_on_left() {
        let mut left = controller(ControllerKind::JoyConLeft);
        left.buttons.dpad_down = true;
        left.buttons.dpad_right = true;
        left.buttons.sl = true;
        left.buttons.sr = true;
        left.buttons.zl = true;
        left.left_stick = Stick {
            x: 0.25,
            y: 0.5,
            ..Stick::default()
        };
        let state = map_single(&left, false);
        assert!(state.buttons & A != 0);
        assert!(state.buttons & B != 0);
        assert!(state.buttons & LB != 0);
        assert!(state.buttons & RB != 0);
        assert_eq!(state.left_trigger, u8::MAX);
        assert_eq!(state.thumb_lx, axis(0.25));
    }

    #[test]
    fn single_right_maps_stick_to_left_for_usability() {
        let mut right = controller(ControllerKind::JoyConRight);
        right.buttons.a = true;
        right.buttons.zr = true;
        right.right_stick = Stick {
            x: 0.75,
            y: -0.5,
            ..Stick::default()
        };
        let state = map_single(&right, false);
        assert!(state.buttons & B != 0);
        assert_eq!(state.right_trigger, u8::MAX);
        assert_eq!(state.thumb_lx, axis(0.75));
        assert_eq!(state.thumb_ly, axis(-0.5));
    }
}
