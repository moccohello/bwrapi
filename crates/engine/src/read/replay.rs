use bwrapi_layout::Layout;

use super::{u16_at, u32_at};
use crate::columns::Text;
use crate::engine::Target;
use crate::tables::*;

const HEADER_MAX: usize = 0x300;
const _: () = assert!(Layout::X64.replay.bytes <= HEADER_MAX && Layout::X86.replay.bytes <= HEADER_MAX);

pub(super) fn header(target: &Target, table: &mut ReplayHeader) -> bool {
    let replay = &target.layout.replay;
    let mut raw = [0; HEADER_MAX];
    let raw = &mut raw[..replay.bytes];
    if target.read_module(replay.header, raw).is_err() {
        return false;
    }
    table.push(ReplayHeaderRow {
        engine: raw[replay.engine],
        frames: u32_at(raw, replay.frames),
        title: Text::from_game(&raw[replay.title..replay.title + replay.title_bytes]),
        map_width: u16_at(raw, replay.map_width),
        map_height: u16_at(raw, replay.map_height),
        slots: raw[replay.slots],
        speed: raw[replay.speed],
        game_type: u16_at(raw, replay.game_type),
        game_sub_type: u16_at(raw, replay.game_sub_type),
        host: Text::from_game(&raw[replay.host..replay.host + replay.host_bytes]),
        map_name: Text::from_game(&raw[replay.map_name..replay.map_name + replay.map_name_bytes]),
    });
    true
}
