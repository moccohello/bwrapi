//! Keyboard messages for the game window. A key or click with a modifier is posted to the game thread as one message, because the
//! game reads a modifier for its key commands from the thread's key state and for a click from its own table of keys, which it fills
//! from key messages. A posted key message changes neither while the game handles another key.

use bwrapi_protocol::input::{messages, parameter, ACTION_BITS, ALT_FLAG as ALT, CONTROL_FLAG as CONTROL, SHIFT_FLAG as SHIFT};
use bwrapi_protocol::window::scan_code;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP};

use crate::hook;

const MODIFIER_KEYS: [(usize, u8); 3] = [(SHIFT, 0x10), (CONTROL, 0x11), (ALT, 0x12)];

const KEY_STATE_DOWN: u8 = 0x80;

/// Sets the `held` modifiers down in a thread key state, leaving one that is down already. Returns the modifiers it set.
fn hold(state: &mut [u8; 256], held: usize) -> usize {
    let mut pressed = 0;
    for (flag, key) in MODIFIER_KEYS {
        let key = &mut state[usize::from(key)];
        if held & flag != 0 && *key & KEY_STATE_DOWN == 0 {
            *key |= KEY_STATE_DOWN;
            pressed |= flag;
        }
    }
    pressed
}

fn let_go(state: &mut [u8; 256], pressed: usize) {
    for (flag, key) in MODIFIER_KEYS {
        if pressed & flag != 0 {
            state[usize::from(key)] &= !KEY_STATE_DOWN;
        }
    }
}

unsafe fn modifier_messages(window: HWND, message: u32, pressed: usize) {
    for (flag, key) in MODIFIER_KEYS {
        if pressed & flag != 0 {
            let key = u32::from(key);
            hook::game_procedure(window, message, key as usize, parameter(scan_code(key), message == WM_KEYUP));
        }
    }
}

/// Puts the `held` modifiers down as the keyboard does: in the thread's key state, which only real input changes and the
/// game's key commands read, and then through a key message. A modifier already down is left as it is. Returns the
/// modifiers this call pressed.
pub(crate) unsafe fn press_modifiers(window: HWND, held: usize) -> usize {
    let mut state = [0u8; 256];
    if held == 0 || GetKeyboardState(state.as_mut_ptr()) == 0 {
        return 0;
    }
    let pressed = hold(&mut state, held);
    if pressed == 0 || SetKeyboardState(state.as_ptr()) == 0 {
        return 0;
    }
    modifier_messages(window, WM_KEYDOWN, pressed);
    pressed
}

pub(crate) unsafe fn release_modifiers(window: HWND, pressed: usize) {
    if pressed == 0 {
        return;
    }
    let mut state = [0u8; 256];
    if GetKeyboardState(state.as_mut_ptr()) != 0 {
        let_go(&mut state, pressed);
        SetKeyboardState(state.as_ptr());
    }
    modifier_messages(window, WM_KEYUP, pressed);
}

/// # Safety
/// Called from the game window's procedure with the game's `window`.
pub(crate) unsafe fn run(window: HWND, action: usize, key: isize) {
    let scan = scan_code(key as u32);
    let pressed = press_modifiers(window, action >> ACTION_BITS);
    for (message, parameter) in messages(action as u32, scan) {
        hook::game_procedure(window, message, key as usize, parameter);
    }
    release_modifiers(window, pressed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_modifier_is_held_for_a_key_and_one_the_player_holds_stays_down() {
        let mut state = [0u8; 256];
        state[0x10] = 0x81;
        state[0x14] = 0x01;
        let before = state;
        let pressed = hold(&mut state, SHIFT | CONTROL);
        assert_eq!(pressed, CONTROL);
        assert_eq!((state[0x10], state[0x11], state[0x12]), (0x81, 0x80, 0));
        let_go(&mut state, pressed);
        assert_eq!(state, before);
    }
}
