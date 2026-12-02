//! The input the ABI takes and hands out, and the key and mouse messages a session posts to the game window.

pub const KEY_MESSAGE: &str = "bwrapi_key";
pub const MOUSE_MESSAGE: &str = "bwrapi_mouse";
/// An action's modifiers start at this bit.
pub const ACTION_BITS: usize = 8;

const KEY_DOWN: u32 = 0x100;
const KEY_UP: u32 = 0x101;
const CHAR: u32 = 0x102;

pub const MODIFIERS: u32 = modifier::SHIFT | modifier::CONTROL | modifier::ALT;

/// The `BWR_KEY_*` actions without their modifiers.
pub mod key_action {
    pub const PRESS: u32 = 1;
    pub const DOWN: u32 = 2;
    pub const UP: u32 = 3;
    pub const TYPED: u32 = 4;
}

use key_action::{DOWN, PRESS, TYPED, UP};

/// The modifiers of an action above its `ACTION_BITS`.
pub const SHIFT_FLAG: usize = 1;
pub const CONTROL_FLAG: usize = 2;
pub const ALT_FLAG: usize = 4;

/// The `BWR_MOUSE_*` actions without their modifiers.
pub mod mouse_action {
    pub const MOVE: u32 = 1;
    pub const LEFT_DOWN: u32 = 2;
    pub const LEFT_UP: u32 = 3;
    pub const RIGHT_DOWN: u32 = 4;
    pub const RIGHT_UP: u32 = 5;
    pub const WHEEL_UP: u32 = 6;
    pub const WHEEL_DOWN: u32 = 7;
}
/// A player's input event (`BwrInput` of the ABI).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputEvent {
    pub size: u32,
    pub kind: u8,
    pub button: u8,
    pub repeat: u8,
    pub reserved: u8,
    pub modifiers: u32,
    pub key: u32,
    pub x: i32,
    pub y: i32,
    pub wheel: i32,
    pub render_x: f32,
    pub render_y: f32,
}

pub mod input_kind {
    pub const KEY_DOWN: u8 = 1;
    pub const KEY_UP: u8 = 2;
    pub const CHAR: u8 = 3;
    pub const MOUSE_MOVE: u8 = 4;
    pub const MOUSE_DOWN: u8 = 5;
    pub const MOUSE_UP: u8 = 6;
    pub const MOUSE_DOUBLE: u8 = 7;
    pub const MOUSE_WHEEL: u8 = 8;
    pub const MOUSE_HWHEEL: u8 = 9;
    pub const MOUSE_LEAVE: u8 = 10;
    pub const FOCUS_GAINED: u8 = 11;
    pub const FOCUS_LOST: u8 = 12;
    pub const IME_START: u8 = 13;
    pub const IME_UPDATE: u8 = 14;
    pub const IME_RESULT: u8 = 15;
    pub const IME_END: u8 = 16;
}

pub mod input_button {
    pub const LEFT: u8 = 1;
    pub const RIGHT: u8 = 2;
    pub const MIDDLE: u8 = 3;
    pub const X1: u8 = 4;
    pub const X2: u8 = 5;
}

pub mod modifier {
    use super::{ACTION_BITS, ALT_FLAG, CONTROL_FLAG, SHIFT_FLAG};

    pub const SHIFT: u32 = (SHIFT_FLAG << ACTION_BITS) as u32;
    pub const CONTROL: u32 = (CONTROL_FLAG << ACTION_BITS) as u32;
    pub const ALT: u32 = (ALT_FLAG << ACTION_BITS) as u32;
}

/// The message parameter of a key as the keyboard sends it: repeat count 1, the scan code with its extended flag, and for an up
/// the previous and transition states. `scan` is `MapVirtualKey` with `MAPVK_VK_TO_VSC_EX`, which marks an extended key with 0xe0.
pub fn parameter(scan: u32, up: bool) -> isize {
    const EXTENDED: isize = 1 << 24;
    const PREVIOUSLY_DOWN_AND_RELEASED: isize = 3 << 30;
    let extended = if scan >> 8 == 0xe0 { EXTENDED } else { 0 };
    let down = 1 | ((scan & 0xff) as isize) << 16 | extended;
    if up {
        down | PREVIOUSLY_DOWN_AND_RELEASED
    } else {
        down
    }
}

/// The messages of a key `action` (a `BWR_KEY_*` value without its modifiers) as message and parameter, to send with the key as `wparam`.
pub fn messages(action: u32, scan: u32) -> Vec<(u32, isize)> {
    match action & !MODIFIERS {
        PRESS => vec![(KEY_DOWN, parameter(scan, false)), (KEY_UP, parameter(scan, true))],
        DOWN => vec![(KEY_DOWN, parameter(scan, false))],
        UP => vec![(KEY_UP, parameter(scan, true))],
        TYPED => vec![(CHAR, 1)],
        _ => Vec::new(),
    }
}

/// The message parameter for a point; coordinates beyond 16 bits are cut to its range.
pub fn pack(x: i32, y: i32) -> isize {
    let half = |value: i32| value.clamp(i16::MIN.into(), i16::MAX.into()) as i16 as u16 as isize;
    half(x) | half(y) << 16
}

pub fn unpack(parameter: isize) -> (i32, i32) {
    (parameter as u16 as i16 as i32, (parameter >> 16) as u16 as i16 as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_message_carries_the_scan_code_and_the_states_of_the_keyboard() {
        assert_eq!(parameter(0x1d, false), 0x001d_0001);
        assert_eq!(parameter(0x1d, true) as u32, 0xc01d_0001);
        assert_eq!(parameter(0xe04b, false), 0x014b_0001);
        assert_eq!(parameter(0xe04b, true) as u32, 0xc14b_0001);
    }

    #[test]
    fn an_action_is_its_messages_and_modifiers_do_not_change_them() {
        let (down, up) = (parameter(2, false), parameter(2, true));
        assert_eq!(messages(1, 2), [(KEY_DOWN, down), (KEY_UP, up)]);
        assert_eq!(messages(2, 2), [(KEY_DOWN, down)]);
        assert_eq!(messages(3, 2), [(KEY_UP, up)]);
        assert_eq!(messages(4, 2), [(CHAR, 1)]);
        assert_eq!(messages(1 | MODIFIERS, 2), messages(1, 2));
        assert_eq!(messages(0, 2), []);
    }

    #[test]
    fn points_keep_their_sign_and_are_cut_to_16_bits() {
        assert_eq!(unpack(pack(320, 240)), (320, 240));
        assert_eq!(unpack(pack(-5, 479)), (-5, 479));
        assert_eq!(unpack(pack(100_000, -100_000)), (32767, -32768));
    }
}
