//! The game's numbers of game types.

pub const TEAM_MELEE: u32 = 11;
pub const TEAM_FREE_FOR_ALL: u32 = 12;
pub const TEAM_CAPTURE_THE_FLAG: u32 = 13;
/// The game types whose lobby sets up teams.
pub const TEAM_TYPES: [u32; 3] = [TEAM_MELEE, TEAM_FREE_FOR_ALL, TEAM_CAPTURE_THE_FLAG];
