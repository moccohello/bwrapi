//! The calls a session makes in its own process, which reach the in-game DLL when the process is the game.

use std::ffi::c_void;

use bwrapi_client::WhenFull;

use super::overlay;
use crate::{fail, message, BwrDrawList, BwrInputCallback, BwrSession, BwrStatus, CheckedList, DRAW_COLORS, DRAW_RESOLUTIONS};

impl Drop for BwrSession {
    fn drop(&mut self) {
        if self.is_self {
            bwrapi_game::remove_frame_callback(owner(self));
            bwrapi_game::remove_loop_callback(owner(self));
            bwrapi_game::remove_input_callback(owner(self));
            bwrapi_game::remove_render_callback(owner(self));
            bwrapi_game::remove_draw(owner(self));
            bwrapi_game::remove_images(owner(self));
            bwrapi_game::remove_fonts(owner(self));
            bwrapi_game::remove_hidden_ui(owner(self));
            bwrapi_game::remove_filter(owner(self));
            bwrapi_game::remove_chat_capture(owner(self));
            bwrapi_game::remove_input_capture(owner(self));
            bwrapi_game::remove_panel_html(owner(self));
        } else {
            bwrapi_game::remove_fonts(owner(self));
        }
    }
}

/// The session's address, which no other open session shares, keys its frame callback and draw list.
fn owner(session: &BwrSession) -> usize {
    session as *const BwrSession as usize
}

pub(crate) fn set_frame_callback(session: &mut BwrSession, callback: Option<extern "C" fn(*mut c_void)>, user: *mut c_void) -> BwrStatus {
    match bwrapi_game::set_frame_callback(owner(session), callback, user) {
        Ok(()) => BwrStatus::Ok,
        Err(text) => fail(session, BwrStatus::Unsupported, text),
    }
}

pub(crate) fn set_loop_callback(session: &mut BwrSession, callback: Option<extern "C" fn(*mut c_void)>, user: *mut c_void) -> BwrStatus {
    match bwrapi_game::set_loop_callback(owner(session), callback, user) {
        Ok(()) => BwrStatus::Ok,
        Err(text) => fail(session, BwrStatus::Unsupported, text),
    }
}

pub(crate) fn set_input_callback(session: &mut BwrSession, callback: Option<BwrInputCallback>, user: *mut c_void) -> BwrStatus {
    // `BwrInput` and `InputEvent` have one layout, checked beside `BwrInput`.
    let callback = callback.map(|callback| unsafe { std::mem::transmute::<BwrInputCallback, bwrapi_game::InputCallback>(callback) });
    match bwrapi_game::set_input_callback(owner(session), callback, user) {
        Ok(()) => BwrStatus::Ok,
        Err(text) => fail(session, BwrStatus::Unsupported, text),
    }
}

/// The text of the event of the input callback this thread is in, else of the last event `bwr_input_poll` handed out
/// with text.
pub(crate) fn input_text(session: &BwrSession) -> Option<String> {
    session.is_self.then(bwrapi_game::input_text).flatten().or_else(|| super::polled_text(session))
}

pub(crate) fn set_render_callback(session: &mut BwrSession, callback: Option<extern "C" fn(*mut c_void)>, user: *mut c_void) -> BwrStatus {
    match bwrapi_game::set_render_callback(owner(session), callback, user) {
        Ok(()) => BwrStatus::Ok,
        Err(text) => fail(session, BwrStatus::Unsupported, text),
    }
}

pub(crate) fn on_game_thread() -> bool {
    bwrapi_game::on_game_thread()
}

pub(crate) fn config_string(section: &str, key: &str) -> String {
    bwrapi_game::config_string(section, key)
}

pub(crate) fn config_int(section: &str, key: &str, default: i32) -> i32 {
    bwrapi_game::config_int(section, key, default)
}

pub(crate) fn instance_number() -> u32 {
    bwrapi_game::instance_number()
}

pub(crate) fn capture_chat(session: &mut BwrSession, enable: bool) -> BwrStatus {
    match bwrapi_game::set_chat_capture(owner(session), enable) {
        Ok(()) => BwrStatus::Ok,
        Err(text) => fail(session, BwrStatus::Unsupported, text),
    }
}

pub(crate) fn next_chat(session: &BwrSession) -> Option<(u32, u32, Vec<u8>)> {
    bwrapi_game::next_chat(owner(session)).map(|line| (line.kind, line.player, line.text))
}

/// # Safety
/// `list` is NULL or the list `checked` was read from.
pub(crate) unsafe fn draw(session: &mut BwrSession, list: *const BwrDrawList, checked: &CheckedList) -> BwrStatus {
    if !session.is_self {
        return overlay::draw(session, list, checked);
    }
    let shapes = &checked.shapes;
    let result = bwrapi_game::set_draw(
        owner(session),
        std::slice::from_raw_parts(shapes.as_ptr().cast::<bwrapi_protocol::draw::DrawShape>(), shapes.len()),
        checked.text,
        checked.pixels,
        checked.colors == named!(DRAW_COLORS, "PALETTE"),
        checked.resolution == named!(DRAW_RESOLUTIONS, "RENDER"),
        &checked.text_colors,
    );
    drawn(session, result)
}

fn drawn(session: &mut BwrSession, result: Result<(), bwrapi_game::DrawError>) -> BwrStatus {
    result.map_or_else(|error| refused(session, error), |()| BwrStatus::Ok)
}

fn refused(session: &mut BwrSession, error: bwrapi_game::DrawError) -> BwrStatus {
    session.error = message(error.message());
    draw_status(error)
}

pub(crate) fn draw_status(error: bwrapi_game::DrawError) -> BwrStatus {
    use bwrapi_game::DrawError;
    match error {
        DrawError::NoFrameHook | DrawError::NoComposer | DrawError::NoTextEngine | DrawError::GameFontOutside => BwrStatus::Unsupported,
        DrawError::TextOutside | DrawError::PixelsOutside | DrawError::ImageSize | DrawError::OffGameThread | DrawError::NoFont => BwrStatus::Invalid,
        DrawError::NoDevice | DrawError::SharedTexture | DrawError::NoScreen | DrawError::OutOfMemory | DrawError::NoFontFamily => BwrStatus::Failed,
    }
}

pub(crate) fn text_size(session: &mut BwrSession, shape: &crate::BwrShape, text: &[u8], resolution: u32) -> Result<(i32, i32), BwrStatus> {
    // `BwrShape` and `DrawShape` have one layout, checked beside `BwrShape`.
    let shape = unsafe { &*(shape as *const crate::BwrShape).cast::<bwrapi_protocol::draw::DrawShape>() };
    if !session.is_self {
        return overlay::text_size(session, shape, text);
    }
    bwrapi_game::text_size(owner(session), shape, text, resolution == named!(DRAW_RESOLUTIONS, "RENDER")).map_err(|error| refused(session, error))
}

pub(crate) fn font_set(session: &mut BwrSession, font: u32, name: Option<&str>, size: f32, weight: u32, italic: bool) -> BwrStatus {
    if !session.is_self {
        return overlay::font_set(session, font, name, size, weight, italic);
    }
    drawn(session, bwrapi_game::set_font(owner(session), font, name, size, weight, italic))
}

/// Whether a list that holds `held` has room for `number`: it holds it already, or fewer than `most`.
pub(super) fn room(held: &[u32], number: u32, most: usize) -> bool {
    held.contains(&number) || held.len() < most
}

/// Keeps `number` in `held`, or drops it.
pub(super) fn hold(held: &mut Vec<u32>, number: u32, kept: bool) {
    held.retain(|known| *known != number);
    if kept {
        held.push(number);
    }
}

/// Sets an image of a `bwr_open_self` session by `set`, within the images a session holds as for a `bwr_open` session.
fn set_own_image(session: &mut BwrSession, image: u32, kept: bool, set: impl FnOnce(usize) -> Result<(), bwrapi_game::DrawError>) -> BwrStatus {
    use bwrapi_protocol::overlay::IMAGE_PLACES;
    if kept && !room(&session.link.images, image, IMAGE_PLACES) {
        return fail(session, BwrStatus::Failed, "the session holds 4096 images: remove one first");
    }
    let status = drawn(session, set(owner(session)));
    if status == BwrStatus::Ok {
        hold(&mut session.link.images, image, kept);
    }
    status
}

pub(crate) fn image_set(session: &mut BwrSession, image: u32, width: usize, height: usize, pixels: Option<&[u8]>, flags: u32) -> BwrStatus {
    if !session.is_self {
        return overlay::image_set(session, image, width, height, pixels, flags);
    }
    set_own_image(session, image, pixels.is_some(), |owner| bwrapi_game::set_image(owner, image, width, height, pixels, flags))
}

pub(crate) fn image_share(session: &mut BwrSession, image: u32, handle: *mut c_void, flags: u32) -> BwrStatus {
    if !session.is_self {
        return overlay::image_share(session, image, handle as u64, flags);
    }
    set_own_image(session, image, true, |owner| bwrapi_game::share_image(owner, image, handle, flags))
}

pub(crate) fn image_state(session: &mut BwrSession, image: u32) -> Result<u32, BwrStatus> {
    if !session.is_self {
        return overlay::image_state(session, image);
    }
    bwrapi_game::image_state(owner(session), image).map_err(|error| refused(session, error))
}

pub(crate) fn hide_ui(session: &mut BwrSession, parts: u32) -> BwrStatus {
    if !session.is_self {
        return overlay::hide_ui(session, parts);
    }
    let result = bwrapi_game::set_hidden_ui(owner(session), parts);
    scene_status(session, result)
}

pub(crate) use bwrapi_game::scene::{CursorScale, UnitTint};

fn scene_status(session: &mut BwrSession, result: Result<(), &'static str>) -> BwrStatus {
    result.map_or_else(|text| fail(session, BwrStatus::Unsupported, text), |()| BwrStatus::Ok)
}

pub(crate) fn tint_ui(session: &mut BwrSession, parts: u32, rgba: [f32; 4]) -> BwrStatus {
    if !session.is_self {
        return overlay::tint_ui(session, parts, rgba);
    }
    let result = bwrapi_game::set_ui_tint(owner(session), parts, rgba);
    scene_status(session, result)
}

pub(crate) fn tint_units(session: &mut BwrSession, units: &[u64], tint: Option<UnitTint>) -> BwrStatus {
    if !session.is_self {
        return overlay::tint_units(session, units, tint);
    }
    let result = bwrapi_game::set_unit_tint(owner(session), units, tint);
    scene_status(session, result)
}

pub(crate) fn cursor_scale(session: &mut BwrSession, scale: Option<CursorScale>) -> BwrStatus {
    if !session.is_self {
        return overlay::cursor_scale(session, scale);
    }
    let result = bwrapi_game::set_cursor_scale(owner(session), scale);
    scene_status(session, result)
}

pub(crate) fn world_share(session: &mut BwrSession, share: Option<f32>) -> BwrStatus {
    if !session.is_self {
        return overlay::world_share(session, share);
    }
    let result = bwrapi_game::set_world_share(owner(session), share);
    scene_status(session, result)
}

/// The last screen update's cursor; `BWR_FAILED` before one was seen, `BWR_UNSUPPORTED` without the frame hook or the build's places.
pub(crate) fn cursor_place(session: &mut BwrSession) -> Result<Option<bwrapi_game::scene::Cursor>, BwrStatus> {
    if !session.is_self {
        return overlay::cursor_place(session);
    }
    match bwrapi_game::cursor_place(owner(session)) {
        Ok(place) => Ok(place),
        Err(text) if bwrapi_game::scene_supported() => Err(fail(session, BwrStatus::Failed, text)),
        Err(text) => Err(fail(session, BwrStatus::Unsupported, text)),
    }
}

/// The target's rectangle at the last screen update; `BWR_FAILED` before one was seen after the first call for it,
/// `BWR_UNSUPPORTED` without the frame hook or the build's places.
pub(crate) fn target_read(
    session: &mut BwrSession,
    key: &bwrapi_protocol::overlay::TargetKey,
) -> Result<Option<bwrapi_protocol::scene::CursorPlace>, BwrStatus> {
    if !session.is_self {
        return overlay::target_read(session, key);
    }
    match bwrapi_game::target_rect(owner(session), key) {
        Ok(place) => Ok(place),
        Err(text) if bwrapi_game::scene_supported() => Err(fail(session, BwrStatus::Failed, text)),
        Err(text) => Err(fail(session, BwrStatus::Unsupported, text)),
    }
}

pub(crate) fn image_game(session: &mut BwrSession, image: u32, kind: u32, id: u32, flags: u32) -> BwrStatus {
    if !session.is_self {
        return overlay::image_game(session, image, kind, id, flags);
    }
    set_own_image(session, image, true, |owner| bwrapi_game::set_game_image(owner, image, kind, id, flags))
}

pub(crate) fn set_filter(session: &mut BwrSession, kind: u32, strength: f32, params: &[f32]) -> BwrStatus {
    if !session.is_self {
        return overlay::set_filter(session, kind, strength, params);
    }
    match bwrapi_game::set_filter(owner(session), kind, strength, params) {
        Ok(()) => BwrStatus::Ok,
        Err(error) => fail(session, BwrStatus::Unsupported, error.message()),
    }
}

pub(crate) fn panel_html_set(session: &mut BwrSession, panel: &str, html: Option<&[u8]>) -> BwrStatus {
    if !session.is_self {
        return overlay::panel_html_set(session, panel, html);
    }
    match bwrapi_game::set_panel_html(owner(session), panel, html) {
        Ok(()) => BwrStatus::Ok,
        Err(text) => fail(session, BwrStatus::Unsupported, text),
    }
}

/// What the in-game DLL of this process gives the tables its sessions read.
pub(crate) fn give_read_inputs(session: &mut BwrSession) {
    bwrapi_game::give_read_inputs(&mut session.engine);
}

pub(crate) fn frame_hook_installed() -> bool {
    bwrapi_game::frame_hook_installed()
}

/// What a submit on this thread does with a full lane: the game thread inside a frame callback drains it here, outside
/// one it has no one to wait for.
pub(crate) fn when_full() -> WhenFull {
    if bwrapi_game::drain_in_callback() {
        WhenFull::Retry
    } else if bwrapi_game::on_game_thread() {
        WhenFull::Refuse
    } else {
        WhenFull::Wait
    }
}
