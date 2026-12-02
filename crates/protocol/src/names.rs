//! The names of the objects the game and its sessions share.

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(windows)]
pub fn wide_os(text: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().chain(Some(0)).collect()
}

fn local_name(name: std::fmt::Arguments) -> Vec<u16> {
    wide(&format!("Local\\{name}"))
}

/// The mutex of the turn a game start takes on the machine.
pub fn start_turn_name() -> Vec<u16> {
    local_name(format_args!("bwrapi_start_game"))
}

pub fn status_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_{pid}"))
}

pub fn commands_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_commands_{pid}"))
}

pub fn requests_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_requests_{pid}"))
}

pub fn publish_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_publish_{pid}"))
}

pub fn publish_data_name(pid: u32, generation: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_publish_{pid}_{generation}"))
}

pub fn publish_event_name(pid: u32, slot: usize) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_publish_{pid}_event_{slot}"))
}

pub fn overlay_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_overlay_{pid}"))
}

/// The event the sessions of other processes set when they changed something.
pub fn overlay_wake_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_overlay_{pid}_wake"))
}

/// An object of the session `session` of process `holder` on game `pid`: `input`, `replies`, `render`,
/// `list<index>_<generation>`, `tables<index>_<generation>` or `image<token>`.
pub fn overlay_object_name(pid: u32, holder: u32, session: u32, what: std::fmt::Arguments) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_overlay_{pid}_{holder}_{session}_{what}"))
}

pub fn signals_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_signals_{pid}"))
}

/// The event the sessions of other processes set when they changed or queued something of the signal block.
pub fn signals_wake_name(pid: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_signals_{pid}_wake"))
}

/// The bytes of the sound `token` a process `holder` hands the game `pid`.
pub fn signals_sound_name(pid: u32, holder: u32, token: u32) -> Vec<u16> {
    local_name(format_args!("bwrapi_game_signals_{pid}_{holder}_sound{token}"))
}
