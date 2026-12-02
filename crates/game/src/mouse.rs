//! Mouse input for the game window, posted from any process and run on the game thread.
//! The game takes the pointer from the device, so two things stand in for it: the game's own mouse-event entry is called with the
//! point in its arguments, and the input object's cursor query answers with that point until the player's own mouse moves.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicI32};

use bwrapi_layout::event::{
    MOUSE_BUTTON_LEFT as LEFT, MOUSE_BUTTON_RIGHT as RIGHT, MOUSE_MOVE as MOVE, MOUSE_PRESS as PRESS, MOUSE_RELEASE as RELEASE,
};
use bwrapi_layout::{Layout, Thiscall};
use bwrapi_memory::{InProcessMemory, ProcessMemory};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, WHEEL_DELTA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use bwrapi_protocol::input::{mouse_action as action, pack, unpack, ACTION_BITS};

use crate::hook;
use crate::keyboard;

use crate::slots::VtableCopy;
use bwrapi_memory::ProcessMemoryExt;

static COPY: VtableCopy<Thiscall, (usize, *mut i32), *mut i32> = VtableCopy::new();
/// A point was posted and the player's mouse has not moved since: the cursor query answers with it.
static HELD: AtomicBool = AtomicBool::new(false);
static AT_X: AtomicI32 = AtomicI32::new(0);
static AT_Y: AtomicI32 = AtomicI32::new(0);

/// The game screen pixel the game turns window pixel `pixel` into, along a window edge of `client` pixels and `screen` screen pixels.
/// The game scales by the edge it fits (480 screen pixels tall) and rounds half up.
pub(crate) fn game_pixel(pixel: i64, screen: i64, client: i64) -> i64 {
    (2 * pixel * screen + client).div_euclid(2 * client)
}

/// The window pixel the game turns into game screen pixel `value`.
pub(crate) fn window_pixel(value: i32, screen: i64, client: i64) -> i64 {
    let value = i64::from(value);
    let game = |pixel: i64| game_pixel(pixel, screen, client);
    let mut pixel = (2 * value * client + screen).div_euclid(2 * screen);
    while game(pixel) < value {
        pixel += 1;
    }
    while game(pixel) > value {
        pixel -= 1;
    }
    pixel
}

pub(crate) fn player_input() {
    HELD.store(false, Release);
}

/// The window message the player's mouse sends for a posted action: its message, its key and button flags and,
/// for a wheel, its turn.
fn message(action: u32, held: u32) -> Option<(u32, usize)> {
    use bwrapi_protocol::input::modifier;
    let keys = [(modifier::SHIFT, MK_SHIFT), (modifier::CONTROL, MK_CONTROL)]
        .into_iter()
        .filter(|(bit, _)| held & bit != 0)
        .fold(0, |keys, (_, key)| keys | key);
    let wheel = |turn: i16| ((turn as u16 as usize) << 16) | keys as usize;
    Some(match action {
        action::MOVE => (WM_MOUSEMOVE, keys as usize),
        action::LEFT_DOWN => (WM_LBUTTONDOWN, (keys | MK_LBUTTON) as usize),
        action::LEFT_UP => (WM_LBUTTONUP, keys as usize),
        action::RIGHT_DOWN => (WM_RBUTTONDOWN, (keys | MK_RBUTTON) as usize),
        action::RIGHT_UP => (WM_RBUTTONUP, keys as usize),
        action::WHEEL_UP => (WM_MOUSEWHEEL, wheel(WHEEL_DELTA as i16)),
        action::WHEEL_DOWN => (WM_MOUSEWHEEL, wheel(-(WHEEL_DELTA as i16))),
        _ => return None,
    })
}

/// Runs a posted action as the player's mouse would send it: the input callbacks and captures see it first, and one
/// that keeps it keeps it from the game.
///
/// # Safety
/// Called from the game window's procedure with the game's `window`.
pub(crate) unsafe fn run(memory: &InProcessMemory, layout: &Layout, window: HWND, action: usize, parameter: isize) {
    let held = (action >> ACTION_BITS) as u32;
    let action = action as u32 & ((1 << ACTION_BITS) - 1);
    let Some((message, wparam)) = message(action, held << ACTION_BITS) else { return };
    let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if GetClientRect(window, &mut client) == 0 || client.bottom <= 0 {
        return;
    }
    let (screen, edge) = (i64::from(layout.render.screen_height), i64::from(client.bottom));
    let (x, y) = unpack(parameter);
    let (x, y) = (window_pixel(x, screen, edge) as i32, window_pixel(y, screen, edge) as i32);
    let mut point = POINT { x, y };
    if message == WM_MOUSEWHEEL && ClientToScreen(window, &mut point) == 0 {
        return;
    }
    let pressed = keyboard::press_modifiers(window, held as usize);
    if !crate::input::take(window, message, wparam, pack(point.x, point.y)) {
        AT_X.store(x, Relaxed);
        AT_Y.store(y, Relaxed);
        HELD.store(true, Release);
        let kind = match action {
            action::MOVE => Some((MOVE, 0)),
            action::LEFT_DOWN => Some((PRESS, LEFT)),
            action::LEFT_UP => Some((RELEASE, LEFT)),
            action::RIGHT_DOWN => Some((PRESS, RIGHT)),
            action::RIGHT_UP => Some((RELEASE, RIGHT)),
            _ => None,
        };
        match kind {
            Some((kind, buttons)) => layout.mouse.event.at(memory.main_module().base_address)(window as usize, kind, buttons, x as isize, y as isize),
            None => {
                hook::game_procedure(window, message, wparam, pack(point.x, point.y));
            }
        }
    }
    keyboard::release_modifiers(window, pressed);
}

/// The input object's vtable pointer (first field of the object).
pub(crate) fn object_slot(memory: &InProcessMemory, layout: &Layout) -> Option<usize> {
    let holder = memory.module_pointer(layout.mouse.pointer, layout.pointer_bytes)?;
    memory.pointer_at(holder, layout.pointer_bytes)
}

pub(crate) fn vtable(current: usize) -> usize {
    let Some((memory, layout)) = hook::game_state() else {
        return current;
    };
    let mouse = &layout.mouse;
    COPY.fit(memory, layout, current, mouse.vtable_entries, mouse.cursor_entry, cursor_hook as *const () as usize)
}

member_fn! {
    unsafe fn cursor_hook(this: usize, out: *mut i32) -> *mut i32 {
        if HELD.load(Acquire) {
            out.write(AT_X.load(Relaxed));
            out.add(1).write(AT_Y.load(Relaxed));
            return out;
        }
        COPY.original()(this, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_pixel_returns_the_game_pixel_it_was_taken_for() {
        for client in [480, 720, 900, 960, 1080, 1440] {
            let game = |pixel: i64| game_pixel(pixel, 480, client);
            for value in [0, 1, 2, 3, 100, 319, 320, 479, 639, 852] {
                assert_eq!(game(window_pixel(value, 480, client)), i64::from(value), "{value} at {client}");
            }
        }
    }
}
