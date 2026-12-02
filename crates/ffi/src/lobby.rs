use std::ffi::{c_char, CStr};

use bwrapi_protocol::requests::{kind, Request};

use super::{
    copy_text, fail, global_failure, guarded, guarded_global, invalid, platform, read_sized, require_running, write_prefix, write_sized, BwrSession,
    BwrStatus, Extensible,
};

constants! {
    /// `BwrStage.stage` values; `UINT32_MAX` is a stage this ABI does not name,
    /// readable in `game_mode`.
    /// - `STARTUP`: The game has not reached its main menu.
    /// - `MENU`: The menus run: the main menu, the lobby screens and the score
    ///   screen after a match.
    /// - `LOADING`: A match is being loaded, or its loop has not begun.
    /// - `MATCH`: A match runs, a replay included. The result dialog of a won or
    ///   lost match stands over the running match, so it is `MATCH` too.
    /// - `ENDING`: A match ended in victory or defeat and the game leaves it for
    ///   the score screen, for a moment. Leaving a match goes from `LOADING` to
    ///   `MENU` without it.
    pub const STAGE_KINDS: [(&str, u32); 5] = {
        use bwrapi_engine::stage::kind::*;
        [("STARTUP", STARTUP), ("MENU", MENU), ("LOADING", LOADING), ("MATCH", MATCH), ("ENDING", ENDING)]
    };
}

constants! {
    /// `BwrStage.flags` bits.
    /// - `IMAGES_READY`: The game loaded its animations. This comes some seconds
    ///   after the main menu is up, and the menus take no request before it.
    /// - `SESSION`: A game has been created or started since the game launched:
    ///   set from the moment a single player game is started or a network game is
    ///   created, through the match and the menus after it.
    /// - `NETWORK`: The game is on a network: a network lobby or match.
    /// - `REPLAY`: A replay file is chosen in the create screen or being played;
    ///   the game clears it when it returns to the menus.
    pub const STAGE_FLAGS: [(&str, u32); 4] = {
        use bwrapi_engine::stage::stage_flag::*;
        [("IMAGES_READY", IMAGES_READY), ("SESSION", SESSION), ("NETWORK", NETWORK), ("REPLAY", REPLAY)]
    };
}

constants! {
    /// `bwr_capabilities` bits: what this session and its game can do now. A call that needs a bit fails while the bit is
    /// 0, with the status its entry names, so a program asks for the bit instead of for how the DLL got into the game.
    /// A later DLL may set bits not in this table: a program ignores the bits it does not know.
    /// - `COMMANDS`: The game runs the in-game DLL of this build. Without it `bwr_submit`, the requests (`bwr_lobby_*`,
    ///   `bwr_menu_press`, `bwr_menu_select`, `bwr_file_copy`, `bwr_game_save`, `bwr_config_apply`), the result calls,
    ///   `bwr_mouse` and `bwr_key` with a modifier fail with `BWR_NO_DLL`.
    /// - `CALLBACKS`: The session is a `bwr_open_self` session in a process that runs the frame hook. Without it
    ///   `bwr_set_frame_callback`, `bwr_set_loop_callback`, `bwr_set_input_callback` and `bwr_set_render_callback` fail
    ///   with `BWR_UNSUPPORTED`.
    /// - `SCREEN`: The session can draw on the game screen and capture the player's input: the game runs the in-game DLL of
    ///   this build, for a `bwr_open` session of another process too. Without it `bwr_draw`, `bwr_image_set`,
    ///   `bwr_image_share`, `bwr_image_game`, `bwr_image_state`, `bwr_font_set`, `bwr_text_size`, `bwr_hide_ui`,
    ///   `bwr_set_filter`, `bwr_input_capture`, `bwr_render_wait` and the calls of `SCREEN_PARTS` (`bwr_tint_*`,
    ///   `bwr_cursor_*`, `bwr_target_read`) fail with `BWR_NO_DLL`, or `BWR_UNSUPPORTED` in a process that runs no frame
    ///   hook.
    /// - `CHAT`: The session can capture chat. Without it `bwr_chat_capture` and `bwr_chat_next` fail with
    ///   `BWR_UNSUPPORTED`.
    /// - `EVERY_FRAME`: The in-game DLL patched the game's code (it loaded before the game's own code ran): a frame
    ///   callback runs on every step of the match loop, a loop callback on the steps that advance no frame (a paused
    ///   match, a paused or finished replay), once per frame time, and a match left early ends inside the game's leave
    ///   call. Without it a frame callback runs on the game's write of each frame number, and once per pass of the game's
    ///   loop, which may cover more than one game frame, while that write is not watched (the first frame of a match, or
    ///   a page the DLL could not protect); the watch thread posts the loop callback's passes.
    /// - `RELAY`: The game hooked its turn functions and reached the relay server the `[relay]` section of `bwapi.ini`
    ///   names (https://github.com/moccohello/bwrapi/blob/main/docs/BWAPI-INI.md#relay): its network matches take their turns from the relay, not
    ///   from the game's own network. Needs `EVERY_FRAME`.
    /// - `LAN_TUNNEL`: The in-game DLL is in the relay's room (`[relay] room`, https://github.com/moccohello/bwrapi/blob/main/docs/BWAPI-INI.md#lan-tunnel): the
    ///   game's LAN rooms and the datagrams of its LAN sessions go through the relay. It stays 0 while the tunnel is
    ///   out of the room.
    /// - `SCREEN_PARTS`: Besides `SCREEN`, the game's build is one whose own screen parts the in-game DLL tells apart in
    ///   the game's draw queue, for a `bwr_open` session of another process too. Without it `bwr_tint_ui`,
    ///   `bwr_tint_units`, `bwr_cursor_scale`, `bwr_cursor_read`, `bwr_target_read`, `bwr_world_height` and the
    ///   `bwr_hide_ui` parts past `HUD` fail with `BWR_UNSUPPORTED`, and a shape placed on a `target` draws nothing.
    /// - `COMPOSER`: The game's Direct3D 11 device composes the shapes the game's renderer draws, with smoothed, rounded
    ///   and faded edges, and opens the textures of `bwr_image_share`. It is set once the device was taken, which the
    ///   first sprite, `BWR_RESOLUTION_RENDER` list or image of any session asks for at the next screen update. Without
    ///   it those shapes are drawn as rectangles of the game's renderer (see `BwrShape`).
    /// - `EVENTS`: The in-game DLL tells game events (`bwr_events_subscribe`), for a `bwr_open` session of another process too.
    /// - `SOUND`: The in-game DLL plays the sessions' sounds (`bwr_sound_set`, `bwr_sound_play`), for a `bwr_open` session too.
    /// - `GAME_SOUNDS`: The in-game DLL detoured the game's sound play function at its install, which it does where the
    ///   game's code takes its patches (as for `EVERY_FRAME`), so sessions follow, mute and replace the game's own sounds
    ///   (`bwr_sound_rule`, the `GAME_SOUND` event). Without it those fail with `BWR_UNSUPPORTED`.
    /// - `PANEL_HTML`: The in-game DLL detoured the game's Winsock sends at its install, early or late, so the HTML of
    ///   `bwr_panel_html_set` goes into the pages of the game's web panels, for a `bwr_open` session of another process too.
    ///   Without it `bwr_panel_html_set` fails with `BWR_UNSUPPORTED`, or `BWR_NO_DLL` while the game runs no in-game DLL.
    pub const CAPABILITIES: [(&str, u64); 13] = [
        ("COMMANDS", 1),
        ("CALLBACKS", 2),
        ("SCREEN", 4),
        ("CHAT", 8),
        ("EVERY_FRAME", 16),
        ("RELAY", 32),
        ("LAN_TUNNEL", 64),
        ("SCREEN_PARTS", 128),
        ("COMPOSER", 256),
        ("EVENTS", 512),
        ("SOUND", 1024),
        ("GAME_SOUNDS", 2048),
        ("PANEL_HTML", 4096),
    ];
}

constants! {
    /// `BwrLobbyConfig.mode` values.
    /// - `SINGLE_PLAYER`: A single player game against computers.
    /// - `LAN_HOST`: Host a game on the local network.
    /// - `LAN_JOIN`: Join a game on the local network. A join the game drops with
    ///   an error once in the lobby is tried again, up to three times.
    /// - `BATTLE_NET_HOST`: Host a game through the Battle.net entry of the game's connection list.
    /// - `BATTLE_NET_JOIN`: Join a game through the Battle.net entry of the game's connection list.
    ///   A join the game refuses is tried again, up to three times.
    pub const LOBBY_MODES: [(&str, u32); 5] = {
        use bwrapi_protocol::requests::network::*;
        [("SINGLE_PLAYER", SINGLE_PLAYER), ("LAN_HOST", LAN_HOST), ("LAN_JOIN", LAN_JOIN), ("BATTLE_NET_HOST", BATTLE_NET_HOST), ("BATTLE_NET_JOIN", BATTLE_NET_JOIN)]
    };
}

constants! {
    /// `BwrLobbyConfig.visibility` values.
    /// - `PUBLIC`: The game is listed for every player.
    /// - `PRIVATE`: The game is not listed; players join it by its name.
    pub const VISIBILITIES: [(&str, u32); 2] = {
        use bwrapi_protocol::requests::visibility::*;
        [("PUBLIC", PUBLIC), ("PRIVATE", PRIVATE)]
    };
}

constants! {
    /// `BwrLobbyConfig.game_type` values, BWAPI's game types. A type the create
    /// screen does not offer (a single-player game offers `MELEE`, `FREE_FOR_ALL` and
    /// `USE_MAP_SETTINGS`, a network game every type but `LADDER`) ends the request
    /// `BWR_RESULT_FAILED`. The types with an extra setting keep the game's default
    /// for it.
    /// - `MELEE`: Every player for themselves, with the standard start.
    /// - `FREE_FOR_ALL`: Every player for themselves, on the map's start.
    /// - `ONE_ON_ONE`: Two players against each other.
    /// - `CAPTURE_THE_FLAG`: Teams capture each other's flag.
    /// - `GREED`: Teams win by gathering a set amount of resources.
    /// - `SLAUGHTER`: Teams win by surviving a set time.
    /// - `SUDDEN_DEATH`: A player loses with the first building lost.
    /// - `LADDER`: The ladder rules.
    /// - `USE_MAP_SETTINGS`: The map decides.
    /// - `TEAM_MELEE`: Teams, with the standard start.
    /// - `TEAM_FREE_FOR_ALL`: Teams, on the map's start.
    /// - `TEAM_CAPTURE_THE_FLAG`: Teams capture each other's flag, with allies.
    /// - `TOP_VS_BOTTOM`: The top half of the map plays the bottom half.
    pub const GAME_TYPES: [(&str, u32); 13] = [
        ("MELEE", 2),
        ("FREE_FOR_ALL", 3),
        ("ONE_ON_ONE", 4),
        ("CAPTURE_THE_FLAG", 5),
        ("GREED", 6),
        ("SLAUGHTER", 7),
        ("SUDDEN_DEATH", 8),
        ("LADDER", 9),
        ("USE_MAP_SETTINGS", 10),
        ("TEAM_MELEE", bwrapi_layout::game_type::TEAM_MELEE),
        ("TEAM_FREE_FOR_ALL", bwrapi_layout::game_type::TEAM_FREE_FOR_ALL),
        ("TEAM_CAPTURE_THE_FLAG", bwrapi_layout::game_type::TEAM_CAPTURE_THE_FLAG),
        ("TOP_VS_BOTTOM", 15),
    ];
}

constants! {
    /// `BwrLobbySlot.kind` and `BwrLobby.kind` values, the game's slot types.
    /// - `NONE`: The slot does not exist, as the observer slots of a lobby that has none.
    /// - `HUMAN`: A player in a player slot.
    /// - `COMPUTER`: A computer player.
    /// - `OPEN`: A player slot open for a player to join; `bwr_lobby_set_slot` opens an observer slot with it too.
    /// - `CLOSED`: Closed.
    /// - `OBSERVER`: A player who watches from an observer slot.
    /// - `OBSERVER_OPEN`: An observer slot open for a player to join.
    pub const SLOT_KINDS: [(&str, u32); 7] =
        [("NONE", 0), ("HUMAN", 2), ("COMPUTER", 5), ("OPEN", 6), ("CLOSED", 8), ("OBSERVER", 9), ("OBSERVER_OPEN", 12)];
}

const _: () = {
    use bwrapi_layout::slot_type;
    assert!(slot_type::NONE as u32 == named!(SLOT_KINDS, "NONE") && slot_type::HUMAN as u32 == named!(SLOT_KINDS, "HUMAN"));
    assert!(slot_type::COMPUTER as u32 == named!(SLOT_KINDS, "COMPUTER") && slot_type::OPEN as u32 == named!(SLOT_KINDS, "OPEN"));
    assert!(slot_type::CLOSED as u32 == named!(SLOT_KINDS, "CLOSED") && slot_type::OBSERVER as u32 == named!(SLOT_KINDS, "OBSERVER"));
    assert!(slot_type::OBSERVER_OPEN as u32 == named!(SLOT_KINDS, "OBSERVER_OPEN"));
};

/// The lobby's slots: the player slots 0 to 7, then the observer slots 8 to 11 (top left, top right, bottom left,
/// bottom right as the lobby shows them).
pub(crate) const LOBBY_SLOTS: usize = bwrapi_engine::lobby::SLOTS;
/// The lobby state and the slots as the game shows them.
pub(crate) type ShownLobby = (u32, [(u8, u8); LOBBY_SLOTS]);
const PLAYER_SLOTS: usize = bwrapi_engine::lobby::PLAYER_SLOTS;

constants! {
    /// `BwrLobbyConfig.race` and `BwrLobbySlot.race` values, BWAPI's race numbers.
    /// - `ZERG`: Zerg.
    /// - `TERRAN`: Terran.
    /// - `PROTOSS`: Protoss.
    /// - `RANDOM`: The game draws one of the three when the match starts.
    pub const RACES: [(&str, u32); 4] = {
        use bwrapi_layout::race::{PROTOSS, RANDOM, TERRAN, ZERG};
        [("ZERG", ZERG as u32), ("TERRAN", TERRAN as u32), ("PROTOSS", PROTOSS as u32), ("RANDOM", RANDOM as u32)]
    };
}

constants! {
    /// `BwrLobby.state` values.
    /// - `NONE`: No lobby of a request is open.
    /// - `SETTING_UP`: A request is bringing the game's screens to the lobby it
    ///   named.
    /// - `READY`: The lobby stands as asked and waits for `bwr_lobby_start`.
    /// - `STARTING`: The start was asked for.
    pub const LOBBY_STATES: [(&str, u32); 4] = {
        use bwrapi_protocol::requests::lobby_state::*;
        [("NONE", NONE), ("SETTING_UP", SETTING_UP), ("READY", READY), ("STARTING", STARTING)]
    };
}

constants! {
    /// `BwrMenuControl.flags` bits.
    /// - `SCREEN`: The row is the screen itself, not one of its controls.
    /// - `VISIBLE`: The game shows the control (or the screen).
    /// - `DISABLED`: The control is greyed out and takes no press.
    pub const MENU_FLAGS: [(&str, u32); 3] = [("SCREEN", 1), ("VISIBLE", 2), ("DISABLED", 4)];
}

#[cfg(windows)]
pub(crate) const CAP_COMMANDS: u64 = named!(CAPABILITIES, "COMMANDS");
#[cfg(windows)]
pub(crate) const CAP_IN_GAME: u64 = named!(CAPABILITIES, "CALLBACKS") | named!(CAPABILITIES, "SCREEN") | named!(CAPABILITIES, "CHAT");
#[cfg(windows)]
pub(crate) const CAP_EVERY_FRAME: u64 = named!(CAPABILITIES, "EVERY_FRAME");
#[cfg(windows)]
pub(crate) const CAP_RELAY: u64 = named!(CAPABILITIES, "RELAY");
#[cfg(windows)]
pub(crate) const CAP_LAN_TUNNEL: u64 = named!(CAPABILITIES, "LAN_TUNNEL");
#[cfg(windows)]
pub(crate) const CAP_SCREEN: u64 = named!(CAPABILITIES, "SCREEN");
#[cfg(windows)]
pub(crate) const CAP_COMPOSER: u64 = named!(CAPABILITIES, "COMPOSER");
#[cfg(windows)]
pub(crate) const CAP_SCREEN_PARTS: u64 = named!(CAPABILITIES, "SCREEN_PARTS");
#[cfg(windows)]
pub(crate) const CAP_SIGNALS: u64 = named!(CAPABILITIES, "EVENTS") | named!(CAPABILITIES, "SOUND");
#[cfg(windows)]
pub(crate) const CAP_GAME_SOUNDS: u64 = named!(CAPABILITIES, "GAME_SOUNDS");
#[cfg(windows)]
pub(crate) const CAP_PANEL_HTML: u64 = named!(CAPABILITIES, "PANEL_HTML");
pub(crate) const LOBBY_STATE_NONE: u32 = named!(LOBBY_STATES, "NONE");
const MODE_LAN_JOIN: u32 = named!(LOBBY_MODES, "LAN_JOIN");
const MODE_BATTLE_NET_HOST: u32 = named!(LOBBY_MODES, "BATTLE_NET_HOST");
const MODE_BATTLE_NET_JOIN: u32 = named!(LOBBY_MODES, "BATTLE_NET_JOIN");
const VISIBILITY_PRIVATE: u32 = named!(VISIBILITIES, "PRIVATE");
const SLOT_NONE: u32 = named!(SLOT_KINDS, "NONE");
const SLOT_HUMAN: u32 = named!(SLOT_KINDS, "HUMAN");
const SLOT_COMPUTER: u32 = named!(SLOT_KINDS, "COMPUTER");
const SLOT_OPEN: u32 = named!(SLOT_KINDS, "OPEN");
const SLOT_CLOSED: u32 = named!(SLOT_KINDS, "CLOSED");
const MENU_SCREEN: u32 = named!(MENU_FLAGS, "SCREEN");
const MENU_VISIBLE: u32 = named!(MENU_FLAGS, "VISIBLE");
const MENU_DISABLED: u32 = named!(MENU_FLAGS, "DISABLED");

pub(crate) const MENU_SCREEN_BYTES: usize = 64;

extensible!(BwrStage, game_mode);
extensible!(BwrLobbyConfig, turn_rate);
extensible!(BwrLobbySlot, race);
extensible!(BwrLobby, reserved);
extensible!(BwrMenuControl, kind);

abi_struct! {
    /// The stage the game is in, from `bwr_stage`.
    #[repr(C)]
    pub struct BwrStage {
        /// The caller's `sizeof(BwrStage)`, set before the call; the call sets it
        /// to the bytes it wrote (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_STAGE_*`, or `UINT32_MAX` for a stage this ABI does not name.
        #[csharp = "BwrStageKind"]
        pub stage: u32,
        /// `BWR_STAGE_FLAG_*` bits.
        #[csharp = "BwrStageFlags"]
        pub flags: u32,
        /// The match count of the in-game DLL, as `BwrFrame.match_id`;
        /// `UINT32_MAX` when the game runs none.
        pub match_id: u32,
        /// The game's own main-loop state the stage is told from.
        pub game_mode: u32,
    }
}

abi_struct! {
    /// What `bwr_lobby_create` opens: the game, its map and the local player.
    #[repr(C)]
    pub struct BwrLobbyConfig {
        /// The caller's `sizeof(BwrLobbyConfig)` (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_LOBBY_*`.
        #[csharp = "BwrLobbyMode"]
        pub mode: u32,
        /// `BWR_GAME_TYPE_*`. Ignored when joining.
        #[csharp = "BwrGameType"]
        pub game_type: u32,
        /// The local player's race, BWAPI's number: 0 Zerg, 1 Terran, 2 Protoss,
        /// 6 Random.
        #[csharp = "BwrRace"]
        pub race: u32,
        /// NUL-terminated UTF-8 map path, less than 512 bytes, as `bwapi.ini` writes
        /// `map`: relative to the game's folder, the folder above it or the user's
        /// StarCraft folder, or absolute; a pattern with `*` picks the first match
        /// by name. A file outside the game's Maps folders is copied to the BWRAPI
        /// folder in the user's Maps folder (`Documents\StarCraft\Maps\BWRAPI`),
        /// which the game lists, and picked there, under a name whose extension its
        /// content gives (`.rep` for a replay, `.scm` or `.scx` for a map), so the
        /// extension it has does not matter. A file inside the game's Maps folders
        /// is picked as the game lists it, by its extension: `.scm` and `.scx` for
        /// maps, `.rep` for replays. A replay opens in
        /// `BWR_LOBBY_SINGLE_PLAYER`: the game type and race are not set, and
        /// `bwr_lobby_start` plays it. NULL or empty when joining.
        pub map: *const c_char,
        /// NUL-terminated UTF-8 name of the game, less than 128 bytes: the game to
        /// join (NULL or empty joins the first the game lists), or the name a
        /// Battle.net host gives its game (NULL or empty keeps the name the create
        /// screen offers). NULL or empty for the other modes.
        pub game: *const c_char,
        /// NUL-terminated UTF-8 password, less than 128 bytes, a Battle.net host
        /// gives its game (a game is private when it has one, so a private game
        /// needs it and a public one takes none), or the password a Battle.net
        /// joiner answers a private game with; a join of a private game without
        /// one ends `BWR_RESULT_FAILED` with "the game needs a password". NULL or
        /// empty for the other modes.
        pub password: *const c_char,
        /// `BWR_VISIBILITY_*` of a Battle.net host's game. `BWR_VISIBILITY_PUBLIC`
        /// for the other modes.
        #[csharp = "BwrVisibility"]
        pub visibility: u32,
        /// The turn rate a Battle.net host's game is created with, as the create
        /// screen shows it (a number of turns per second), or `UINT32_MAX` for the
        /// dynamic rate; 0 keeps the screen's. A rate the screen does not offer
        /// ends the request `BWR_RESULT_FAILED` with the offered rates. 0 for the
        /// other modes.
        pub turn_rate: u32,
    }
}

abi_struct! {
    /// One slot of a lobby, for `bwr_lobby_set_slot`.
    #[repr(C)]
    pub struct BwrLobbySlot {
        /// The caller's `sizeof(BwrLobbySlot)` (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_SLOT_HUMAN` for the local player's slot (`BwrLobby.local_slot`;
        /// slot 0 in a single player game), `BWR_SLOT_COMPUTER`,
        /// `BWR_SLOT_OPEN` (a network lobby's host only) or `BWR_SLOT_CLOSED` for
        /// the other player slots; `BWR_SLOT_OPEN` or `BWR_SLOT_CLOSED` for an
        /// observer slot (a network lobby's host only).
        #[csharp = "BwrSlotKind"]
        pub kind: u32,
        /// BWAPI's race number: 0 Zerg, 1 Terran, 2 Protoss, 6 Random. An
        /// observer slot has no race and takes any of them.
        #[csharp = "BwrRace"]
        pub race: u32,
    }
}

abi_struct! {
    /// The slots of the game's lobby, from `bwr_lobby_read`.
    #[repr(C)]
    pub struct BwrLobby {
        /// The caller's `sizeof(BwrLobby)`, set before the call; the call sets it
        /// to the bytes it wrote (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_LOBBY_STATE_*`.
        #[csharp = "BwrLobbyState"]
        pub state: u32,
        /// `BWR_SLOT_*` of each of the 12 slots: the player slots 0 to 7, then
        /// the observer slots 8 to 11 (top left, top right, bottom left, bottom
        /// right as the lobby shows them); `BWR_SLOT_NONE` while the game has no
        /// player table.
        pub kind: [u8; 12],
        /// Each player slot's race as the lobby shows it, BWAPI's number;
        /// `UINT8_MAX` for a `BWR_SLOT_NONE` slot and while the game has no
        /// player table.
        pub race: [u8; 8],
        /// The slot the local player sits in, a player or an observer slot;
        /// `UINT8_MAX` while the game's player table names none, as in any lobby
        /// but a network lobby's; slot 0 is the local player's in a single
        /// player lobby.
        pub local_slot: u8,
        /// Always 0.
        pub reserved: [u8; 3],
    }
}

impl BwrLobby {
    fn set_slot(&mut self, slot: usize, kind: u8, race: u8) {
        self.kind[slot] = kind;
        if let Some(cell) = self.race.get_mut(slot) {
            *cell = if u32::from(kind) == SLOT_NONE { u8::MAX } else { race };
        }
    }
}

abi_struct! {
    /// One row of the game's open menu screens, from `bwr_menu_read`: a screen,
    /// or a control of the screen named in `screen`. An element of the array
    /// `bwr_menu_read` fills, whose `row_size` is its size.
    #[repr(C)]
    pub struct BwrMenuControl {
        /// `BWR_MENU_FLAG_*` bits.
        #[csharp = "BwrMenuFlags"]
        pub flags: u32,
        /// The control's id within its screen; the screen's own id for a screen
        /// row. `bwr_menu_press`, `bwr_menu_select` and `bwr_menu_entry` take it.
        pub id: i32,
        /// The number of entries of a list box or combo box; 0 for any other
        /// control.
        pub entries: u32,
        /// The chosen entry of a list box or combo box, an index below `entries`;
        /// `UINT32_MAX` when none is chosen and for any other control.
        pub selected: u32,
        /// NUL-terminated UTF-8 name of the screen the row belongs to, such as
        /// `MainMenu`.
        #[abi(text)]
        pub screen: [u8; 64],
        /// NUL-terminated UTF-8 text of the control as the game holds it (the
        /// screen's own name for a screen row), cut to fit. It is the game's text
        /// as it is, so a shortcut letter may stand before the label.
        #[abi(text)]
        pub text: [u8; 256],
        /// The left edge of the row's rectangle, in game screen pixels from the
        /// screen's top left (the menus are a 640 by 480 screen): the rectangle
        /// of a screen row is the screen's, that of a control row the control's,
        /// both on the game screen. The right and bottom edges are past the
        /// rectangle, as in `BwrTargetRect`. Whole pixels, as the game holds
        /// them. `INT32_MIN` for every edge when the game's memory could not be
        /// read.
        pub left: i32,
        /// The top edge of the rectangle, as `left`.
        pub top: i32,
        /// The right edge of the rectangle, as `left`.
        pub right: i32,
        /// The bottom edge of the rectangle, as `left`.
        pub bottom: i32,
        /// The game's own number for the control's type, `BWR_MENU_KIND_*` where
        /// this ABI names it; `UINT32_MAX` when the game's memory could not be read.
        #[csharp = "BwrMenuKind"]
        pub kind: u32,
    }
}

constants! {
    /// `BwrMenuControl.kind` values, the control type numbers the game holds; a number not listed here is the game's own.
    /// - `DIALOG`: A dialog.
    /// - `DEFAULT_BUTTON`: The default button of a dialog.
    /// - `BUTTON`: A button.
    /// - `OPTION`: An option button.
    /// - `CHECK_BOX`: A check box.
    /// - `IMAGE`: An image.
    /// - `HORIZONTAL_SCROLL_BAR`: A horizontal scroll bar.
    /// - `VERTICAL_SCROLL_BAR`: A vertical scroll bar.
    /// - `EDIT_BOX`: A box for typed text.
    /// - `LABEL_LEFT`: A text label aligned left.
    /// - `LABEL_CENTER`: A text label aligned in the center.
    /// - `LABEL_RIGHT`: A text label aligned right.
    /// - `LIST_BOX`: A list of entries.
    /// - `COMBO_BOX`: A drop-down list of entries.
    /// - `LIGHT_UP_BUTTON`: A button that lights up.
    /// - `WEB_UI`: A web UI control.
    pub const MENU_KINDS: [(&str, u32); 16] = [
        ("DIALOG", 0),
        ("DEFAULT_BUTTON", 1),
        ("BUTTON", 2),
        ("OPTION", 3),
        ("CHECK_BOX", 4),
        ("IMAGE", 5),
        ("HORIZONTAL_SCROLL_BAR", 6),
        ("VERTICAL_SCROLL_BAR", 7),
        ("EDIT_BOX", 8),
        ("LABEL_LEFT", 9),
        ("LABEL_CENTER", 10),
        ("LABEL_RIGHT", 11),
        ("LIST_BOX", 12),
        ("COMBO_BOX", 13),
        ("LIGHT_UP_BUTTON", 14),
        ("WEB_UI", 15),
    ];
}

constants! {
    /// `BwrStartOptions.flags` bits.
    /// - `OTHER_INSTANCES`: Before it starts the game, closes the game's single-instance event in every running process of
    ///   the same executable file name, so the new game runs beside them instead of ending at once. Each started game
    ///   holds the event again, so a program that starts several games sets this on every start after the first.
    pub const START_FLAGS: [(&str, u32); 1] = [("OTHER_INSTANCES", 1)];
}

pub(crate) const START_OTHER_INSTANCES: u32 = named!(START_FLAGS, "OTHER_INSTANCES");

abi_struct! {
    /// How `bwr_start` starts a game.
    #[repr(C)]
    pub struct BwrStartOptions {
        /// The caller's `sizeof(BwrStartOptions)` (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_START_FLAG_*` bits.
        #[csharp = "BwrStartFlags"]
        pub flags: u32,
        /// UTF-8 path of the game's executable.
        pub executable: *const c_char,
        /// The command line that follows the executable; NULL for `-launch`, the one a game started by a program needs, and the empty string for none.
        pub arguments: *const c_char,
        /// The working directory; NULL for the executable's folder.
        pub directory: *const c_char,
        /// The `bwrapi.dll` to load; NULL for the DLL that holds `bwr_start`.
        pub bwrapi: *const c_char,
        /// Variables the game gets on top of the caller's environment, a variable of the caller's of the same name (in
        /// any case) replaced: UTF-8 `NAME=value` entries, each NUL-terminated, and one more NUL after the last. NULL
        /// gives the game the caller's environment. The configuration the in-game DLL reads takes a
        /// `BWAPI_CONFIG_<SECTION>__<KEY>` variable before its file, so each game started gets its own settings this way.
        pub environment: *const c_char,
    }
}

extensible!(BwrStartOptions, environment);

abi_struct! {
    /// One running StarCraft process: an element of the array `bwr_games` fills,
    /// whose `row_size` is its size.
    #[repr(C)]
    pub struct BwrRunningGame {
        /// The process id; `bwr_open` and `bwr_inject` take it.
        pub pid: u32,
        /// The game's pointer width, 64 or 32; 0 when the system does not let
        /// the calling process query the game, as when the game runs at a higher
        /// privilege level.
        pub bits: u32,
        /// 1 when the in-game DLL of this build runs in the game with its frame
        /// hook installed, the state in which `bwr_capabilities` of a session on
        /// the game reports `BWR_CAP_COMMANDS`; otherwise 0.
        pub in_game_dll: u32,
        /// Always 0.
        pub reserved: u32,
        /// The game window's `HWND`, widened to 64 bits; 0 while the game has no
        /// window yet.
        pub window: u64,
    }
}
extensible!(BwrRunningGame, window);

pub(crate) fn command_line_arguments(given: Option<&str>) -> &str {
    given.unwrap_or(bwrapi_layout::process::DIRECT_LAUNCH_ARGUMENTS)
}

/// A `NAME=value` block ends at its first empty entry.
unsafe fn environment_entries(block: *const c_char) -> Result<Vec<(String, String)>, &'static str> {
    let mut entries = Vec::new();
    let mut at = block;
    loop {
        let entry = CStr::from_ptr(at);
        if entry.is_empty() {
            return Ok(entries);
        }
        let text = entry.to_str().map_err(|_| "BwrStartOptions.environment must be UTF-8")?;
        let (name, value) = text
            .split_once('=')
            .filter(|(name, _)| !name.is_empty())
            .ok_or("every BwrStartOptions.environment entry must be NAME=value with a name")?;
        entries.push((name.to_owned(), value.to_owned()));
        at = at.add(entry.to_bytes_with_nul().len());
    }
}

export! {
    /// Starts the game `options` names with `bwrapi.dll` loaded in it, and writes its process id to `*out_pid`.
    ///
    /// The paths are UTF-8. `options->arguments` is the command line after the executable: NULL gives the game `-launch`, which a game that Battle.net did not start needs (it ends within seconds without), and a string, the empty one among them, is used as it is. Relative paths (a bare file name among them) are taken from the caller's current directory, and the game loads the DLL by its absolute path, so both are the same file. `options->size` is set before the call (see `bwr_abi_version`).
    ///
    /// The game runs while the DLL loads, from the first moments of its start. The DLL installs the frame hook at the game window's first message as it does in a game injected with `bwr_inject`, and from there on both are the same: wait for `BWR_CAP_COMMANDS` in `bwr_capabilities`, then use the game as any other. A game that already runs takes `bwr_inject`.
    ///
    /// The DLL has the executable's pointer width, so a 64-bit caller starts an x86 game with the x86 `bwrapi.dll`. A 32-bit process cannot start an x64 game: it cannot list that game's modules to see the DLL load, so the start fails at once.
    ///
    /// Starts run one at a time on the machine, across processes, and the call returns once the new game holds its own single-instance event. Until then it closes that event in any other game that makes one, so a game that another program or a person starts at the same moment does not end the new one.
    ///
    /// A game that ends before it holds that event fails the call with `BWR_FAILED`. A game that is still running but holds it only after a long wait (a slow start) does not fail the call: it returns `BWR_OK` with the process id and the game goes on, so a program waits for `BWR_CAP_COMMANDS` as after any start.
    ///
    /// Returns `BWR_INVALID` for a NULL `options` or `out_pid`, a `size` below the `BwrStartOptions` of ABI 1.0, a bit of `flags` no `BWR_START_FLAG_*` sets, a NULL `executable`, a text that is not UTF-8, and an `environment` entry without `=` or a name. Returns `BWR_OTHER_GAME` before it starts anything when another StarCraft holds the single-instance event and `BWR_START_FLAG_OTHER_INSTANCES` is not set, since a game started beside it would end at once. Returns `BWR_FAILED` when the game cannot be started or loaded, or when another start keeps its turn for 120 seconds, with the reason (the Windows error among them) as the message, read with `bwr_last_error(NULL)`; no game is left running then. Returns `BWR_UNSUPPORTED` on a system other than Windows.
    ///
    /// # Safety
    /// `options` is valid for the reads its `size` names and its strings are NUL-terminated or NULL where allowed, its
    /// `environment` ending in an empty entry; `out_pid` is valid for one write.
    pub unsafe extern "C" fn bwr_start(#[csharp = "in BwrStartOptions options"] options: *const BwrStartOptions, out_pid: *mut u32) -> BwrStatus {
        guarded_global(|| {
            if options.is_null() || out_pid.is_null() {
                return global_failure(BwrStatus::Invalid, "options and out_pid must not be NULL");
            }
            *out_pid = 0;
            let Some(options) = read_sized(options) else {
                return global_failure(BwrStatus::Invalid, "BwrStartOptions.size is below the BwrStartOptions of ABI 1.0: set it to sizeof(BwrStartOptions)");
            };
            if options.flags & !START_OTHER_INSTANCES != 0 {
                return global_failure(BwrStatus::Invalid, "BwrStartOptions.flags has a bit no BWR_START_FLAG_ sets");
            }
            let text = |pointer: *const c_char| -> Result<Option<String>, ()> {
                if pointer.is_null() {
                    return Ok(None);
                }
                CStr::from_ptr(pointer).to_str().map(|text| Some(text.to_owned())).map_err(|_| ())
            };
            let (Ok(Some(executable)), Ok(arguments), Ok(directory), Ok(bwrapi)) =
                (text(options.executable), text(options.arguments), text(options.directory), text(options.bwrapi))
            else {
                return global_failure(BwrStatus::Invalid, "BwrStartOptions.executable must be set, and its strings must be UTF-8");
            };
            let environment = match (!options.environment.is_null()).then(|| environment_entries(options.environment)).transpose() {
                Ok(environment) => environment,
                Err(reason) => return global_failure(BwrStatus::Invalid, reason),
            };
            let started = platform::start(
                &executable,
                command_line_arguments(arguments.as_deref()),
                directory.as_deref(),
                bwrapi.as_deref(),
                environment.as_deref(),
                options.flags & START_OTHER_INSTANCES != 0,
            );
            match started {
                Ok(pid) => {
                    *out_pid = pid;
                    BwrStatus::Ok
                }
                Err((status, error)) => global_failure(status, error),
            }
        })
    }
}

export! {
    /// Lists the StarCraft processes that run on this machine, one `BwrRunningGame`
    /// row each: every process whose executable is named `StarCraft.exe`, in any
    /// case, of either pointer width and in any state. It lists the games
    /// `bwr_open` refuses too, a game of a build this ABI does not support and an
    /// x64 game seen from an x86 caller among them. It needs no session and no
    /// in-game DLL and works from any process, so a program finds the game it
    /// opens or injects by its `pid` without a process list of its own.
    ///
    /// The rows are `row_size` bytes apart, the program's `sizeof(BwrRunningGame)`
    /// (see `bwr_abi_version`). At most `capacity` rows are written, and
    /// `*out_count` is the number of games there are, so a call with `capacity` 0
    /// sizes the buffer; games start and end between two calls, so a program that
    /// sizes the buffer allows for more rows or calls again when `*out_count`
    /// exceeds `capacity`. `rows` may be NULL when `capacity` is 0. The order of
    /// the rows is the system's.
    ///
    /// `bits` is 0 and `window` is 0 where the game cannot be queried or has no
    /// window yet, and `in_game_dll` is 0 for a game that runs no in-game DLL of
    /// this build (see `BwrRunningGame`). The call ends no game: a program that
    /// is done with one ends the process with the system's own call on its `pid`.
    ///
    /// Fails with `BWR_INVALID` for a NULL `out_count`, a NULL `rows` with a
    /// `capacity` above 0 or a `row_size` below the `BwrRunningGame` of ABI 1.0,
    /// and with `BWR_UNSUPPORTED` on a system other than Windows.
    ///
    /// # Safety
    /// `rows` is valid for `capacity` rows of `row_size` bytes; `out_count` is
    /// valid for one write.
    pub unsafe extern "C" fn bwr_games(#[csharp = "BwrRunningGame* rows"] rows: *mut BwrRunningGame, capacity: u32, row_size: u32, out_count: *mut u32) -> BwrStatus {
        guarded_global(|| {
            if out_count.is_null() {
                return global_failure(BwrStatus::Invalid, "out_count must not be NULL");
            }
            *out_count = 0;
            if rows.is_null() && capacity != 0 {
                return global_failure(BwrStatus::Invalid, "rows must not be NULL with a capacity");
            }
            if capacity != 0 && (row_size as usize) < BwrRunningGame::MIN_SIZE {
                return global_failure(BwrStatus::Invalid, "row_size is below the BwrRunningGame of ABI 1.0: pass sizeof(BwrRunningGame)");
            }
            let games = match platform::running_games() {
                Ok(games) => games,
                Err((status, text)) => return global_failure(status, text),
            };
            for (index, game) in games.iter().take(capacity as usize).enumerate() {
                write_prefix(rows.cast::<u8>().add(index * row_size as usize), row_size as usize, game);
            }
            *out_count = u32::try_from(games.len()).unwrap_or(u32::MAX);
            BwrStatus::Ok
        })
    }
}

export! {
    /// Reads the stage of the game of `session` into `*out`. It reads the game's
    /// memory, so it works from any process and for a game that runs no in-game
    /// DLL; the stage tells when the menus take a request (`BWR_STAGE_MENU` with
    /// `BWR_STAGE_FLAG_IMAGES_READY`) and when a match runs. `out->size` is set
    /// before the call (see `bwr_abi_version`). Fails with `BWR_INVALID` for a
    /// NULL `out` or a `size` below the `BwrStage` of ABI 1.0, with `BWR_GONE`
    /// when the process exited, and with `BWR_FAILED` when its memory could not
    /// be read, as for `bwr_acquire`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one write.
    pub unsafe extern "C" fn bwr_stage(session: *mut BwrSession, #[csharp = "ref BwrStage stage"] out: *mut BwrStage) -> BwrStatus {
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            if let Err(status) = require_running(session) {
                return status;
            }
            let stage = match session.engine.stage() {
                Ok(stage) => stage,
                Err(error) => return fail(session, BwrStatus::Failed, error),
            };
            let stage = BwrStage {
                size: 0,
                stage: stage.stage,
                flags: stage.flags,
                match_id: platform::match_id(session),
                game_mode: stage.game_mode,
            };
            if !write_sized(out, stage) {
                return invalid(session, "BwrStage.size is below the BwrStage of ABI 1.0: set it to sizeof(BwrStage)");
            }
            BwrStatus::Ok
        })
    }
}

export! {
    /// Writes the `BWR_CAP_*` bits of what the game of `session` can do now to
    /// `*out`; the game may gain them later (an in-game DLL that is loading), so
    /// a program that waits for one calls this again. Fails with
    /// `BWR_INSTALL_FAILED` when the in-game DLL is in the game and could not
    /// install its frame hook (the message says why: it will not install later),
    /// with `BWR_NO_DLL` when the in-game DLL runs but is of another build than
    /// this program (its shared memory has another shape; the message says so, and
    /// the session reads frames from the game's memory instead of the DLL's), and
    /// with `BWR_GONE` when the game exited. `*out` is 0 whenever the call fails:
    /// every bit needs the in-game DLL of this build, which a game of another
    /// build's DLL does not run, and reading the game's memory needs no bit.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one write.
    pub unsafe extern "C" fn bwr_capabilities(session: *mut BwrSession, #[csharp = "out BwrCapabilities capabilities"] out: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            *out = 0;
            match platform::capabilities(session) {
                Ok(capabilities) => {
                    *out = capabilities;
                    BwrStatus::Ok
                }
                Err(status) => status,
            }
        })
    }
}

/// NULL is empty; text of `limit` bytes or more, or not UTF-8, is `None`.
unsafe fn config_text<'a>(text: *const c_char, limit: usize) -> Option<&'a [u8]> {
    let text = if text.is_null() { &[][..] } else { CStr::from_ptr(text).to_bytes() };
    (text.len() < limit && std::str::from_utf8(text).is_ok()).then_some(text)
}

export! {
    /// Opens a lobby: takes the game from wherever its menus are to the lobby `config` names and leaves it waiting there, set up as asked.
    ///
    /// The id written to `*out_id` names the request in `bwr_result_poll`, `bwr_result_wait` and `bwr_result_message`. The game must be in its menus with the images loaded (see `bwr_stage`); a request made earlier waits for that. One request runs at a time: `BWR_BUSY` while another has not ended, and also when the 16 request lanes are all held by other sessions of running programs (a session holds one from its first request until it closes). A program that stops or exits while posting holds up no other.
    ///
    /// The request ends `BWR_RESULT_OK` once the lobby's own screen shows the map, the game type and the local player's race: a single player game's create screen, or the game's network lobby (where a race the map fixes, which the lobby lets nobody change, stands for the race asked). Then `bwr_lobby_set_slot` changes slots and `bwr_lobby_start` starts.
    ///
    /// It waits for what the game's screens do not show yet, such as a list that is still filling or a game to join that no host has listed (one may yet appear), also when the host leaves before the request ends, and while the game signs in to Battle.net; `bwr_lobby_cancel` ends the wait. A Battle.net sign-in that ends back on the connection screen ends the request `BWR_RESULT_FAILED`, and so do menus that stand on a screen the request has no way out of, such as the hotkey or option screens, which the message names. After a sign-in the player closed, the game shows that it logged out and ends itself once that message is confirmed, which the next request does as with any error message.
    ///
    /// Slots and races are set where the create screen shows their boxes: a single player map that fixes them, as a `USE_MAP_SETTINGS` map usually does, hides them. The request does not check a slot nobody asked for, `bwr_lobby_set_slot` for such a slot ends `BWR_RESULT_FAILED`, and `bwr_lobby_read` shows no race for it.
    ///
    /// Messages the game puts up are copied into the failure and closed. The request starts from the screens that are open: it leaves the screens of another kind of lobby (a single player screen for a network request, a network screen for a single player request, a local network screen for a Battle.net request, the other way round) for the main menu, and leaves a network lobby that is open when it begins for the screen before that lobby, then goes on to its own lobby. A request that then fails leaves the menus where it stopped. A request for the lobby that an earlier request opened and that still stands, with the same mode, map, game type, game name, password, visibility and turn rate, keeps that lobby and sets its local player's race again. A lobby waits for the next request without touching the screens. It stands while the session whose request opened it is open, and ends when the player leaves its screen, when that session closes (`bwr_close`) or when its program exits.
    ///
    /// Returns `BWR_INVALID` for a NULL argument, a `size` below the `BwrLobbyConfig` of ABI 1.0, an unknown mode or race, an unknown game type when not joining, an empty map where one is needed or a map for a game to join, a text that is not UTF-8 or too long, an unknown visibility, a password for a public game or no password for a private one (a Battle.net joiner's password answers the private game it joins). Returns `BWR_UNSUPPORTED` for a name, password, private visibility or turn rate in a mode other than `BWR_LOBBY_BATTLE_NET_HOST`, `BWR_NO_DLL` when the game runs no in-game DLL, `BWR_INSTALL_FAILED` when that DLL could not install, and `BWR_GONE` when the game exited. The same holds for the other request calls.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `config` is valid for one
    /// read; `out_id` for one write.
    pub unsafe extern "C" fn bwr_lobby_create(
        session: *mut BwrSession,
        config: *const BwrLobbyConfig,
        out_id: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            if config.is_null() {
                return invalid(session, "config is NULL");
            }
            let Some(config) = read_sized(config) else {
                return invalid(session, "BwrLobbyConfig.size is below the BwrLobbyConfig of ABI 1.0");
            };
            let (Some(map), Some(game), Some(password)) = (
                config_text(config.map, REQUEST_TEXT_BYTES),
                config_text(config.game, NAME_BYTES),
                config_text(config.password, NAME_BYTES),
            ) else {
                return invalid(session, "BwrLobbyConfig.map must be UTF-8 of less than 512 bytes, and game and password UTF-8 of less than 128");
            };
            if !LOBBY_MODES.entries.iter().any(|(_, mode)| *mode == config.mode) {
                return invalid(session, "BwrLobbyConfig.mode is not a BWR_LOBBY_ mode");
            }
            if !RACES.entries.iter().any(|(_, race)| *race == config.race) {
                return invalid(session, "BwrLobbyConfig.race is not 0, 1, 2 or 6");
            }
            let joining = config.mode == MODE_LAN_JOIN || config.mode == MODE_BATTLE_NET_JOIN;
            if !joining && !GAME_TYPES.entries.iter().any(|(_, game_type)| *game_type == config.game_type) {
                return invalid(session, "BwrLobbyConfig.game_type is not a BWR_GAME_TYPE_ value");
            }
            if !joining && map.is_empty() {
                return invalid(session, "BwrLobbyConfig.map is empty");
            }
            if joining && !map.is_empty() {
                return invalid(session, "BwrLobbyConfig.map names a map, which a joined game does not choose");
            }
            if !VISIBILITIES.entries.iter().any(|(_, visibility)| *visibility == config.visibility) {
                return invalid(session, "BwrLobbyConfig.visibility is not a BWR_VISIBILITY_ value");
            }
            let battle_net_host = config.mode == MODE_BATTLE_NET_HOST;
            let named = !joining && !game.is_empty();
            let battle_net_join = config.mode == MODE_BATTLE_NET_JOIN;
            if !battle_net_host && (named || config.visibility != 0 || config.turn_rate != 0 || (!password.is_empty() && !battle_net_join)) {
                return fail(
                    session,
                    BwrStatus::Unsupported,
                    "only a Battle.net host names its game or sets its visibility and turn rate, and only a Battle.net host or joiner has a password",
                );
            }
            if battle_net_host && !password.is_empty() && config.visibility != VISIBILITY_PRIVATE {
                return invalid(session, "the game takes a password only for a private game (BWR_VISIBILITY_PRIVATE)");
            }
            if battle_net_host && password.is_empty() && config.visibility == VISIBILITY_PRIVATE {
                return invalid(session, "a private Battle.net game needs a password: the game is public without one");
            }
            let mut request = Request::new(kind::CREATE);
            request.network = config.mode;
            request.game_type = config.game_type;
            request.race = config.race;
            copy_text(&mut request.map, map);
            copy_text(&mut request.game, game);
            copy_text(&mut request.password, password);
            request.visibility = config.visibility;
            request.turn_rate = config.turn_rate;
            platform::post(session, request, out_id)
        })
    }
}

export! {
    /// Changes slot `slot` (0 to 11, as in `BwrLobby`) of the lobby that `bwr_lobby_create` opened: who sits in it and
    /// with which race. Id, `BWR_BUSY` and the messages are those of `bwr_lobby_create`, and so is the lobby: it stands only while the session whose request opened it is open, so a call after that session closed finds no lobby.
    ///
    /// Every lobby takes the local player in its own slot (its race changes): slot 0 of a single player game, and in a
    /// network lobby the player slot the game names as the local player's (`BwrLobby.local_slot`), wherever a move took
    /// it. A player who watches from an observer slot has no race. A network lobby joined takes only the local
    /// player's own slot.
    ///
    /// A single player game takes a computer or nobody (`BWR_SLOT_CLOSED`) in slots 1 to 7. The host of a network lobby
    /// takes a computer, an open slot or nobody, and in an observer slot (8 to 11, which a lobby with observers has) an
    /// open slot (`BWR_SLOT_OPEN`, read back as `BWR_SLOT_OBSERVER_OPEN`) or nobody.
    ///
    /// The host does what its slot menus do, without their question: a player who sits in the slot, or watches from
    /// it, leaves the lobby (in a team game a computer takes its team's slots and every player of the team leaves),
    /// then the game's lobby command for the slot is sent, which the game takes only from the host. The host's own
    /// slot is left as it is.
    ///
    /// The request ends `BWR_RESULT_OK` only once the lobby's screen shows the slot as asked. It ends
    /// `BWR_RESULT_FAILED` when no lobby is open, for an open slot or an observer slot in a single player game, for a
    /// computer or a race in an observer slot, for `BWR_SLOT_HUMAN` in a slot that is not the local player's (or while
    /// the lobby's screen names none), for a slot the screen does not show as asked (a slot the map lacks or hides the
    /// boxes of, a race it does not offer, an observer slot the lobby does not have), and when a match begins
    /// meanwhile.
    ///
    /// Fails with `BWR_INVALID` for a NULL argument, a `size` below the `BwrLobbySlot` of ABI 1.0, a slot above 11, an
    /// unknown race or a `kind` that is no `BWR_SLOT_*` value, and with `BWR_UNSUPPORTED` for a `BWR_SLOT_*` value that
    /// no request sets: only `BWR_SLOT_HUMAN`, `BWR_SLOT_COMPUTER`, `BWR_SLOT_OPEN` and `BWR_SLOT_CLOSED` are set.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `slot_config` is valid for
    /// one read; `out_id` for one write.
    pub unsafe extern "C" fn bwr_lobby_set_slot(
        session: *mut BwrSession,
        slot: u32,
        slot_config: *const BwrLobbySlot,
        out_id: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            if slot_config.is_null() {
                return invalid(session, "slot_config is NULL");
            }
            let Some(config) = read_sized(slot_config) else {
                return invalid(session, "BwrLobbySlot.size is below the BwrLobbySlot of ABI 1.0");
            };
            if slot as usize >= LOBBY_SLOTS || !RACES.entries.iter().any(|(_, race)| *race == config.race) {
                return invalid(session, "the slot is above 11 or the race is not 0, 1, 2 or 6");
            }
            if !SLOT_KINDS.entries.iter().any(|(_, kind)| *kind == config.kind) {
                return invalid(session, "BwrLobbySlot.kind is not a BWR_SLOT_ value");
            }
            if ![SLOT_HUMAN, SLOT_COMPUTER, SLOT_OPEN, SLOT_CLOSED].contains(&config.kind) {
                return fail(session, BwrStatus::Unsupported, "a slot is set to the local player, a computer, open or closed");
            }
            let mut request = Request::new(kind::SET_SLOT);
            request.slot = slot;
            request.slot_kind = config.kind;
            request.race = config.race;
            platform::post(session, request, out_id)
        })
    }
}

export! {
    /// Moves the player in slot `from` to slot `to` (slots 0 to 11, as in `BwrLobby`) of the network lobby that
    /// `bwr_lobby_create` opened, as the lobby's screen does. Id, `BWR_BUSY` and the messages are those of
    /// `bwr_lobby_create`.
    ///
    /// The host moves any player, itself included: the game's swap command for the two slots, which the game takes
    /// only from the host, swaps what they hold, so a player moved onto another trades places with it, and a player
    /// moved to an observer slot watches the match. A joined player moves only itself (`from` is its
    /// `BwrLobby.local_slot`), from a player slot to an observer slot or back, and the host gives it the slot: an open
    /// observer slot, or an open player slot of the team of `to`.
    ///
    /// The request ends `BWR_RESULT_OK` once the lobby's table shows the player in `to` (a joined player: in an
    /// observer slot, or in a player slot of that team). The command is sent once; a move that does not show within 10
    /// seconds, as onto a closed slot or with no open slot for a joined player, ends `BWR_RESULT_FAILED`. So does a
    /// request with no lobby open, in a single player game, for a slot no player sits in, or for a joined player's
    /// move of another player or within the player or the observer slots, and a match that begins meanwhile.
    ///
    /// Fails with `BWR_INVALID` for a NULL `out_id`, a slot above 11, or `from` equal to `to`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_lobby_move(session: *mut BwrSession, from: u32, to: u32, out_id: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            if from as usize >= LOBBY_SLOTS || to as usize >= LOBBY_SLOTS || from == to {
                return invalid(session, "from and to must be two different slots of 0 to 11");
            }
            let mut request = Request::new(kind::MOVE);
            request.slot = from;
            request.index = to;
            platform::post(session, request, out_id)
        })
    }
}

export! {
    /// Starts the game of the lobby that `bwr_lobby_create` opened: presses the
    /// start of its screen (in a network lobby only the host's, once every player
    /// is ready; a joined game starts when the host starts it). The request ends
    /// `BWR_RESULT_OK` once the stage is `BWR_STAGE_MATCH` and the match plays the
    /// map the lobby named. Id, `BWR_BUSY` and the messages are those of
    /// `bwr_lobby_create`. A request with no lobby open ends `BWR_RESULT_FAILED`,
    /// and so does a host's start with no player in a player slot (every player
    /// watches from an observer slot), which the game refuses; the start is not
    /// pressed then. A start the game answers with a message ends
    /// `BWR_RESULT_FAILED` too and leaves the lobby open for the next start.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_lobby_start(session: *mut BwrSession, out_id: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            platform::post(session, Request::new(kind::START), out_id)
        })
    }
}

export! {
    /// Backs out of the lobby screens the game shows, whether `bwr_lobby_create`
    /// opened them or the player did: closes the game's lobby screens (the lobby,
    /// the game and connection lists, the Battle.net channel and game search
    /// screens, the character list, the single player chooser) until the main
    /// menu's. Unlike the other
    /// requests it is taken while another is running, and ends that one
    /// `BWR_RESULT_FAILED` with the message `cancelled`. The request ends
    /// `BWR_RESULT_OK` once none of those screens is open, at once when none is,
    /// and `BWR_RESULT_FAILED` while a match runs or is loading. Id, `BWR_BUSY` and the messages are those of
    /// `bwr_lobby_create`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_lobby_cancel(session: *mut BwrSession, out_id: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            platform::post(session, Request::new(kind::CANCEL), out_id)
        })
    }
}

const CAP_RELAY_BIT: u64 = named!(CAPABILITIES, "RELAY");

abi_struct! {
    /// One player of the match `bwr_match_start` starts. An element of `BwrMatchConfig.players`, whose `player_size` is
    /// its size.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct BwrMatchPlayer {
        /// `BWR_SLOT_HUMAN` for a player, `BWR_SLOT_COMPUTER` for a computer player, `BWR_SLOT_OBSERVER` for an observer.
        #[csharp = "BwrSlotKind"]
        pub kind: u32,
        /// The player slot, 0 to 7 in the map's slot order; for an observer its observer slot, 0 to 3.
        pub slot: u32,
        /// The game's network id of a person, which is the relay slot its turns take: 0 to 7 for a player, different for
        /// every player of the match and free of gaps or not; 8 plus the observer slot for an observer. Not read for a
        /// computer.
        pub network_id: u32,
        /// The race, BWAPI's number: 0 Zerg, 1 Terran, 2 Protoss, 6 Random.
        #[csharp = "BwrRace"]
        pub race: u32,
        /// NUL-terminated UTF-8 name, 1 to 24 bytes for a person; NULL or empty lets the game name a computer.
        pub name: *const c_char,
    }
}

abi_struct! {
    /// The match `bwr_match_start` starts: the same in every game of the match but `local_network_id`.
    #[repr(C)]
    pub struct BwrMatchConfig {
        /// The caller's `sizeof(BwrMatchConfig)` (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_GAME_TYPE_*`.
        #[csharp = "BwrGameType"]
        pub game_type: u32,
        /// The game type's setting as the game keeps it with the type: 1 for `BWR_GAME_TYPE_MELEE`. A type and
        /// setting the game has no rules for end the request `BWR_RESULT_FAILED`.
        pub game_subtype: u32,
        /// The match's random seed: the start locations, the Random races and everything random in the match follow it.
        pub seed: u32,
        /// Turns a second, 1 to 24; 0 takes 24.
        pub turn_rate: u32,
        /// The latency setting: 0 low, 1 high, 2 extra high.
        pub latency: u32,
        /// The network id of this game's own person (`BwrMatchPlayer.network_id`).
        pub local_network_id: u32,
        /// Elements at `players`, 1 to 12: at most 8 players and computers and 4 observers.
        pub player_count: u32,
        /// NUL-terminated UTF-8 map path, less than 512 bytes: absolute, or relative to the game's folder, the folder
        /// above it or the user's StarCraft folder, as `bwapi.ini` writes `map`.
        pub map: *const c_char,
        /// NUL-terminated UTF-8 name of the game, less than 24 bytes, which the replay keeps; NULL or empty names it after the
        /// person with the lowest network id.
        pub game: *const c_char,
        /// The players, computers and observers, `player_size` bytes apart.
        pub players: *const BwrMatchPlayer,
        /// The caller's `sizeof(BwrMatchPlayer)` (see `bwr_abi_version`).
        pub player_size: u32,
        /// 0.
        pub reserved: u32,
    }
}

extensible!(BwrMatchConfig, reserved);
extensible!(BwrMatchPlayer, name);

export! {
    /// Starts a network match from the menus without the lobby: the game sets up the session, the map, the players and
    /// the seed `config` names as its lobby would have, and goes on to the match.
    ///
    /// Every game of the match starts it with the same `config` but its own `local_network_id`, and the games play the
    /// same match from its first frame: the same map file, players, slots, races, game type, seed, turn rate and
    /// latency give the same start. The program decides all of them (a matchmaking server, say); the DLL checks only
    /// that the game can play them. No game talks to another before the match: a match of more than one person takes its turns from the relay the `[relay]` section of `bwapi.ini` names (described in
    /// docs/BWAPI-INI.md), whose slot of each game is its `local_network_id`, and its first turn waits for every
    /// game. A match of one person and computers needs no relay.
    ///
    /// The id written to `*out_id` names the request as in `bwr_lobby_create`, and the game must be in its menus with
    /// the images loaded. The request backs out of the open menu screens to the main menu as `bwr_lobby_cancel` does,
    /// then makes its steps on the game thread one pass at a time, and ends `BWR_RESULT_OK` once the match runs
    /// (`BWR_STAGE_MATCH`) with the seed. It ends `BWR_RESULT_FAILED` with the step and the reason when the map file is
    /// not found or not loaded, when a player's slot is one the map gives no player (or, with the map's settings, the
    /// map's computer slot for a person), for a game type and setting the game does not have, when a match runs or the
    /// menus stand on a screen they cannot be backed out of, and when the game shows a message, whose text the reason
    /// holds. A request that fails, or that another request cancels, leaves the game as it was: what the steps wrote goes
    /// back and the session they made is left. When the match is over the game shows its score screen as always; once
    /// that is left the menus back out to the main menu, where the next request starts, and the player name the match
    /// gave the game is the one it held before.
    ///
    /// Returns `BWR_INVALID` for a NULL argument, a `size` or `player_size` below that of ABI 1.0, text that is not UTF-8
    /// or too long, an unknown game type, a team game type
    /// (`BWR_GAME_TYPE_TEAM_MELEE`, `BWR_GAME_TYPE_TEAM_FREE_FOR_ALL`, `BWR_GAME_TYPE_TEAM_CAPTURE_THE_FLAG`), a latency
    /// above 2, a turn rate above 24, and players the game cannot seat: none or more than 12, a kind that is none of
    /// `BWR_SLOT_HUMAN`, `BWR_SLOT_COMPUTER` and `BWR_SLOT_OBSERVER`, a player slot above 7 or an observer slot above 3,
    /// or one taken by another, an unknown race, a player's network id above 7 or an observer's other than 8 plus its
    /// slot, a network id taken by another, a person without a name, no player, or a `local_network_id` that is no
    /// person's. Returns `BWR_UNSUPPORTED` for more than one person when the game has
    /// no `BWR_CAP_RELAY`. `BWR_BUSY` and the other failures are those of `bwr_lobby_create`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `config` is valid for one read, its strings are NUL-terminated
    /// or NULL and `players` holds `player_count` elements of `player_size` bytes; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_match_start(session: *mut BwrSession, config: *const BwrMatchConfig, out_id: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            if config.is_null() {
                return invalid(session, "config is NULL");
            }
            let Some(config) = read_sized(config) else {
                return invalid(session, "BwrMatchConfig.size is below the BwrMatchConfig of ABI 1.0");
            };
            let request = match match_request(&config) {
                Ok(request) => request,
                Err(reason) => return invalid(session, &reason),
            };
            let people = request.roster.seats().iter().filter(|seat| u32::from(seat.kind) != SLOT_COMPUTER).count();
            if people > 1 {
                match platform::capabilities(session) {
                    Ok(capabilities) if capabilities & CAP_RELAY_BIT != 0 => {}
                    Ok(_) => {
                        return fail(
                            session,
                            BwrStatus::Unsupported,
                            "a match of more than one person takes its turns from the relay, and the game has none (BWR_CAP_RELAY)",
                        )
                    }
                    Err(status) => return status,
                }
            }
            platform::post(session, request, out_id)
        })
    }
}

/// The request of the match `config` names, or why it names none the game can seat.
pub(crate) unsafe fn match_request(config: &BwrMatchConfig) -> Result<Request, String> {
    use bwrapi_protocol::requests::{match_problem, Seat, MATCH_NAME_BYTES, ROSTER_SEATS, SEAT_NAME_BYTES};
    let (Some(map), Some(game)) = (config_text(config.map, REQUEST_TEXT_BYTES), config_text(config.game, MATCH_NAME_BYTES)) else {
        return Err("BwrMatchConfig.map must be UTF-8 of less than 512 bytes, and game UTF-8 of less than 24".to_owned());
    };
    if map.is_empty() {
        return Err("BwrMatchConfig.map is empty".to_owned());
    }
    if config.reserved != 0 {
        return Err("BwrMatchConfig.reserved is not 0".to_owned());
    }
    if !GAME_TYPES.entries.iter().any(|(_, game_type)| *game_type == config.game_type) {
        return Err("BwrMatchConfig.game_type is not a BWR_GAME_TYPE_ value".to_owned());
    }
    if config.player_count == 0 || config.player_count as usize > ROSTER_SEATS || config.players.is_null() {
        return Err(format!("BwrMatchConfig.players holds 1 to {ROSTER_SEATS} players"));
    }
    let Some(players) = super::elements::<BwrMatchPlayer>(config.players.cast(), config.player_count, config.player_size) else {
        return Err("BwrMatchConfig.player_size is below the BwrMatchPlayer of ABI 1.0: set it to sizeof(BwrMatchPlayer)".to_owned());
    };
    let mut request = Request::new(kind::MATCH);
    request.game_type = config.game_type;
    request.turn_rate = config.turn_rate;
    copy_text(&mut request.map, map);
    copy_text(&mut request.game, game);
    let roster = &mut request.roster;
    roster.seed = config.seed;
    roster.subtype = config.game_subtype;
    roster.latency = config.latency;
    roster.local = config.local_network_id;
    roster.count = config.player_count;
    for (index, (seat, player)) in roster.seats.iter_mut().zip(players.iter()).enumerate() {
        let byte = |value: u32| u8::try_from(value).ok();
        let name = config_text(player.name, SEAT_NAME_BYTES).ok_or_else(|| format!("player {index}: the name is UTF-8 of less than 25 bytes"))?;
        let person = player.kind != SLOT_COMPUTER;
        let network_id = if person { player.network_id } else { 0 };
        let (Some(kind), Some(slot), Some(storm), Some(race)) = (byte(player.kind), byte(player.slot), byte(network_id), byte(player.race)) else {
            return Err(format!("player {index}: a value is out of range"));
        };
        *seat = Seat { kind, slot, storm, race, name: [0; SEAT_NAME_BYTES] };
        copy_text(&mut seat.name, name);
    }
    match match_problem(&request) {
        Some(problem) => Err(problem),
        None => Ok(request),
    }
}

pub(crate) const REQUEST_TEXT_BYTES: usize = bwrapi_protocol::requests::MAP_BYTES;
pub(crate) const NAME_BYTES: usize = bwrapi_protocol::requests::GAME_BYTES;
const _: () = assert!(REQUEST_TEXT_BYTES == bwrapi_protocol::requests::PATH_BYTES && MENU_SCREEN_BYTES <= NAME_BYTES);

export! {
    /// Copies the file `name` of the game to the file `path` (both UTF-8; a relative `path` is taken from the game's
    /// working directory): the running map's own archive first, then the archives the game opened before it, read
    /// through the game's own archive functions on the game thread, then the game's data storage beside its
    /// executable, where a name is its full path such as `arr/units.dat`, `SD/font/font8.fnt` or
    /// `locales/koKR/Assets/rez/stat_txt.json` (case and slash direction do not matter).
    ///
    /// The id written to `*out_id` names the request as in `bwr_lobby_create`; it ends `BWR_RESULT_OK` once `path` is
    /// written and `BWR_RESULT_FAILED` when neither holds the file or `path` cannot be written. The game must run the
    /// in-game DLL; the request needs no lobby and no menu.
    ///
    /// Id, `BWR_BUSY` and failures are those of `bwr_lobby_create`; it also fails with `BWR_INVALID` for a NULL or
    /// empty `name` or `path`, a string that is not UTF-8, and a `name` or `path` of 512 bytes or more.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `name` and `path` are
    /// NUL-terminated; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_file_copy(
        session: *mut BwrSession,
        name: *const c_char,
        path: *const c_char,
        out_id: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            let text = |pointer: *const c_char| {
                (!pointer.is_null())
                    .then(|| CStr::from_ptr(pointer).to_bytes())
                    .filter(|text| !text.is_empty() && text.len() < REQUEST_TEXT_BYTES && std::str::from_utf8(text).is_ok())
            };
            let (Some(name), Some(path)) = (text(name), text(path)) else {
                return invalid(session, "name and path must be non-empty UTF-8 strings of less than 512 bytes");
            };
            let mut request = Request::new(kind::READ_FILE);
            copy_text(&mut request.map, name);
            copy_text(&mut request.path, path);
            platform::post(session, request, out_id)
        })
    }
}

export! {
    /// Saves the running match under `name` by the game's own save command, which replaces a saved game of that name.
    /// `name` is 1 to 27 bytes of UTF-8 (nine Hangul syllables, for one) with no control character and none of
    /// `\ / : * ? " < > |`; the game writes the file under exactly that name. The game must run the in-game DLL.
    ///
    /// The id written to `*out_id` names the request as in `bwr_lobby_create`; it ends `BWR_RESULT_OK` once the saved
    /// game file of that name is written: `Save\<character>\<name>.snx` of a single player match,
    /// `Maps\Save\<name>.mlx` of a network game, which only the host's request saves. It ends `BWR_RESULT_FAILED` when
    /// no match runs or the game does not save, as for a joined player and in a replay, and the match goes on.
    ///
    /// No menu opens, and the save dialog's state stays as it is. A paused game is saved all the same, and the game's
    /// save command resumes it.
    ///
    /// Id, `BWR_BUSY` and failures are those of `bwr_lobby_create`; it also fails with `BWR_INVALID` for a NULL or
    /// malformed `name`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `name` is NUL-terminated;
    /// `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_game_save(session: *mut BwrSession, name: *const c_char, out_id: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            let name = (!name.is_null()).then(|| CStr::from_ptr(name).to_str().ok()).flatten().filter(|name| {
                (1..=27).contains(&name.len()) && !name.chars().any(|character| character.is_control() || "\\/:*?\"<>|".contains(character))
            });
            let Some(name) = name else {
                return invalid(session, "name must be 1 to 27 bytes of UTF-8 without control characters or \\ / : * ? \" < > |");
            };
            let mut request = Request::new(kind::SAVE);
            copy_text(&mut request.map, name.as_bytes());
            platform::post(session, request, out_id)
        })
    }
}

/// A network lobby's slots are its table as the game holds it now; the in-game DLL publishes the slots of a single
/// player game's create screen, which has no table. Without either there is no lobby.
pub(crate) fn shown_slots(table: Option<Vec<(u8, u8)>>, published: Option<[(u8, u8); LOBBY_SLOTS]>) -> Vec<(u8, u8)> {
    table.or_else(|| published.map(Vec::from)).unwrap_or_default()
}

export! {
    /// Reads the lobby of the game of `session` into `*out`: the state of the
    /// lobby a request opened, the kind and race of each slot as its screen
    /// shows them, and the local player's slot. A network lobby's slots are read
    /// from the game's table at the call, whether a request opened the lobby or
    /// the player did; a single player game's are those of the create screen
    /// that a request opened, which stands only while the session whose request opened it is open (see `bwr_lobby_create`). With no lobby screen open every slot is
    /// `BWR_SLOT_NONE`. It reads the game's memory and the request memory of the in-game
    /// DLL; without the DLL the state is `BWR_LOBBY_STATE_NONE`. `out->size` is set before the call
    /// (see `bwr_abi_version`); a NULL `out` or a `size` below the `BwrLobby` of
    /// ABI 1.0 fails with `BWR_INVALID`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one write.
    pub unsafe extern "C" fn bwr_lobby_read(session: *mut BwrSession, #[csharp = "ref BwrLobby lobby"] out: *mut BwrLobby) -> BwrStatus {
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            let mut lobby = BwrLobby {
                size: 0,
                state: 0,
                kind: [0; LOBBY_SLOTS],
                race: [u8::MAX; PLAYER_SLOTS],
                local_slot: session.engine.lobby_local_slot().map_or(u8::MAX, |slot| slot as u8),
                reserved: [0; 3],
            };
            let shown = match platform::lobby_shown(session) {
                Ok(shown) => shown,
                Err(status) => return status,
            };
            lobby.state = shown.map_or(LOBBY_STATE_NONE, |(state, _)| state);
            for (slot, (kind, race)) in shown_slots(session.engine.lobby_rows(), shown.map(|(_, slots)| slots)).into_iter().enumerate() {
                lobby.set_slot(slot, kind, race);
            }
            if !write_sized(out, lobby) {
                return invalid(session, "BwrLobby.size is below the BwrLobby of ABI 1.0: set it to sizeof(BwrLobby)");
            }
            BwrStatus::Ok
        })
    }
}

export! {
    /// Reads the menu screens the game has open (the main
    /// menu, the lists, the lobby, the score screen and the popups over them)
    /// into `out`, in the game's screen order, each screen's row
    /// (`BWR_MENU_FLAG_SCREEN`) followed by the rows of its controls; the rows are
    /// `row_size` bytes apart, the program's `sizeof(BwrMenuControl)` (see
    /// `bwr_abi_version`). At most `capacity` rows are written, and `*out_count`
    /// is the number of rows there are, so a call with `capacity` 0 sizes the
    /// buffer; the screens may change between two calls. `out` may be NULL when
    /// `capacity` is 0. It reads the game's memory, so it works from any process
    /// and for a game that runs no in-game DLL, in the menus and over a running
    /// match alike. Fails with `BWR_INVALID` for a NULL `out_count`, a NULL `out`
    /// with a `capacity` above 0 or a `row_size` below the `BwrMenuControl` of ABI
    /// 1.0, and with `BWR_GONE` when the process exited.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for
    /// `capacity` rows of `row_size` bytes; `out_count` is valid for one write.
    pub unsafe extern "C" fn bwr_menu_read(
        session: *mut BwrSession,
        #[csharp = "BwrMenuControl* rows"] out: *mut BwrMenuControl,
        capacity: u32,
        row_size: u32,
        out_count: *mut u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_count.is_null() {
                return invalid(session, "out_count is NULL");
            }
            *out_count = 0;
            if out.is_null() && capacity != 0 {
                return invalid(session, "out is NULL");
            }
            let row_size = row_size as usize;
            if capacity != 0 && row_size < BwrMenuControl::MIN_SIZE {
                return invalid(session, "row_size is below the BwrMenuControl of ABI 1.0: pass sizeof(BwrMenuControl)");
            }
            if let Err(status) = require_running(session) {
                return status;
            }
            let menu = session.engine.menu();
            let mut total = 0u32;
            for dialog in menu.list() {
                let screen = menu.name(dialog);
                let origin = menu.row(dialog).area;
                let mut emit = |control: usize, flags: u32| {
                    if total < capacity {
                        let row = menu.row(control);
                        let area = screen_area(origin, (control != dialog).then_some(row.area));
                        let mut written = BwrMenuControl {
                            flags: flags | (u32::from(row.visible) * MENU_VISIBLE) | (u32::from(row.disabled) * MENU_DISABLED),
                            id: row.id,
                            entries: row.entries as u32,
                            selected: if row.selected < row.entries { row.selected as u32 } else { u32::MAX },
                            screen: [0; MENU_SCREEN_BYTES],
                            text: [0; 256],
                            left: area.map_or(i32::MIN, |area| area[0]),
                            top: area.map_or(i32::MIN, |area| area[1]),
                            right: area.map_or(i32::MIN, |area| area[2]),
                            bottom: area.map_or(i32::MIN, |area| area[3]),
                            kind: row.kind.map_or(u32::MAX, u32::from),
                        };
                        copy_text(&mut written.screen, screen.as_bytes());
                        copy_text(&mut written.text, row.text.as_bytes());
                        write_prefix(out.cast::<u8>().add(total as usize * row_size), row_size, &written);
                    }
                    total += 1;
                };
                emit(dialog, MENU_SCREEN);
                for control in menu.controls(dialog) {
                    emit(control, 0);
                }
            }
            *out_count = total;
            BwrStatus::Ok
        })
    }
}

export! {
    /// Writes the text of entry `index` of the list box or combo box `control_id` of the
    /// open screen `screen` to `buffer` and its length to `*out_length` as every
    /// call that writes text does (see Text in the overview); the number of
    /// entries is `BwrMenuControl.entries` of the control's row. `screen` is a
    /// name from `bwr_menu_read`, compared without regard to case. It reads the
    /// game's memory like `bwr_menu_read`. Fails with `BWR_INVALID` for a NULL
    /// `screen` or `out_length`, a NULL `buffer` with a `capacity` above 0 and a
    /// `screen` that is not UTF-8; with `BWR_FAILED` when the screen is not open
    /// (it may have closed since `bwr_menu_read`), has no control `control_id`, the control
    /// is no list box or combo box, or it has no entry `index`, the message saying
    /// which; and with `BWR_GONE` when the process exited.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `screen` is
    /// NUL-terminated; `buffer` is valid for `capacity` writes and `out_length` for one.
    pub unsafe extern "C" fn bwr_menu_entry(
        session: *mut BwrSession,
        screen: *const c_char,
        control_id: i32,
        index: u32,
        buffer: *mut c_char,
        capacity: u32,
        out_length: *mut u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if screen.is_null() || out_length.is_null() || (buffer.is_null() && capacity != 0) {
                return invalid(session, "screen and out_length must not be NULL, nor buffer with a capacity");
            }
            let Ok(screen) = CStr::from_ptr(screen).to_str() else {
                return invalid(session, "screen is not UTF-8");
            };
            if let Err(status) = require_running(session) {
                return status;
            }
            let menu = session.engine.menu();
            let Some(dialog) = menu.find(screen) else {
                return fail(session, BwrStatus::Failed, "the screen is not open");
            };
            let Some(control) = i16::try_from(control_id).ok().and_then(|id| menu.child(dialog, id)) else {
                return fail(session, BwrStatus::Failed, "the screen has no control with that id");
            };
            if !menu.has_entries(control) {
                return fail(session, BwrStatus::Failed, "the control is no list box or combo box");
            }
            if index as usize >= menu.count(control) {
                return fail(session, BwrStatus::Failed, "the control has no entry with that index");
            }
            crate::write_text(&menu.entry_text(control, index as usize), buffer, capacity, out_length);
            BwrStatus::Ok
        })
    }
}

/// A row's rectangle on the game screen, its right and bottom edges past it: the game's areas hold their last column
/// and row, and a control's counts from its screen's top left.
fn screen_area(screen: Option<[i16; 4]>, control: Option<Option<[i16; 4]>>) -> Option<[i32; 4]> {
    let [left, top, right, bottom] = screen?.map(i32::from);
    match control {
        None => Some([left, top, right + 1, bottom + 1]),
        Some(control) => control.map(|area| {
            let [l, t, r, b] = area.map(i32::from);
            [left + l, top + t, left + r + 1, top + b + 1]
        }),
    }
}

unsafe fn menu_screen<'a>(session: &mut BwrSession, screen: *const c_char) -> Option<&'a [u8]> {
    let name = (!screen.is_null())
        .then(|| CStr::from_ptr(screen).to_bytes())
        .filter(|name| !name.is_empty() && name.len() < MENU_SCREEN_BYTES && std::str::from_utf8(name).is_ok());
    if name.is_none() {
        invalid(session, "screen must be a non-empty UTF-8 string of less than 64 bytes");
    }
    name
}

export! {
    /// Presses the control `control_id` of the open screen `screen` (a name from
    /// `bwr_menu_read`, compared without regard to case), as the game's own menu
    /// code does when the player clicks it, on the game thread. The id written to
    /// `*out_id` names the request as in `bwr_lobby_create`; it ends
    /// `BWR_RESULT_OK` once the press was sent, and `BWR_RESULT_FAILED` when the
    /// screen is not open, has no control `control_id`, the control is disabled or takes
    /// no press. What the press does shows in the screens, not in the
    /// outcome. Id, `BWR_BUSY` and failures are those of `bwr_lobby_create`; it
    /// also fails with `BWR_INVALID` for a NULL, empty or non-UTF-8 `screen`, or
    /// one of 64 bytes or more.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `screen` is
    /// NUL-terminated; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_menu_press(
        session: *mut BwrSession,
        screen: *const c_char,
        control_id: i32,
        out_id: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            let Some(screen) = menu_screen(session, screen) else {
                return BwrStatus::Invalid;
            };
            let mut request = Request::new(kind::PRESS);
            copy_text(&mut request.game, screen);
            request.slot = control_id as u32;
            platform::post(session, request, out_id)
        })
    }
}

export! {
    /// Picks entry `index` of the list box or combo box `control_id` of the open screen
    /// `screen` (a name from `bwr_menu_read`, compared without regard to case), as
    /// the game's own menu code does when the player clicks the entry, on the game
    /// thread. The id written to `*out_id` names the request as in
    /// `bwr_lobby_create`; it ends `BWR_RESULT_OK` once the choice was sent, and
    /// `BWR_RESULT_FAILED` when the screen is not open, has no control `control_id`, the
    /// control is no list box or combo box, or it has no entry `index`. What the
    /// choice does shows in the screens, not in the outcome. Id, `BWR_BUSY` and
    /// failures are those of `bwr_menu_press`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `screen` is
    /// NUL-terminated; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_menu_select(
        session: *mut BwrSession,
        screen: *const c_char,
        control_id: i32,
        index: u32,
        out_id: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            let Some(screen) = menu_screen(session, screen) else {
                return BwrStatus::Invalid;
            };
            let mut request = Request::new(kind::SELECT);
            copy_text(&mut request.game, screen);
            request.slot = control_id as u32;
            request.index = index;
            platform::post(session, request, out_id)
        })
    }
}

pub(crate) const PANEL_NAME_BYTES: usize = 64;

unsafe fn panel_name<'a>(session: &mut BwrSession, panel: *const c_char) -> Option<&'a str> {
    let name = (!panel.is_null())
        .then(|| CStr::from_ptr(panel).to_bytes())
        .filter(|name| !name.is_empty() && name.len() < PANEL_NAME_BYTES && name.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_'));
    if name.is_none() {
        invalid(session, "panel must be a name of ASCII letters, digits and _ of less than 64 bytes");
    }
    name.and_then(|name| std::str::from_utf8(name).ok())
}

export! {
    /// Connects `session` to the web panel `panel` of its game, such as `GameCreatePanel`, `MapBrowserPanel` or
    /// `GameSearchPanel`. The Battle.net screens keep some of their settings in web panels. It works from any process
    /// and for a game that runs no in-game DLL. An earlier connection of the session to the panel is closed first.
    /// `panel` is ASCII letters, digits and `_`, less than 64 bytes.
    ///
    /// Right after connecting, the game sends the panel's whole current state, read with `bwr_panel_next` (the game
    /// list of `GameSearchPanel` comes as its table of messages tells). A change sent through a connection holds only
    /// while that connection is open: once it closes, the game's own panel puts its earlier choice back, so a program
    /// keeps the connection until the game has left the screen (for the create screen, until the lobby is open).
    ///
    /// The game answers only the newest connection to a panel: connecting takes the panel from its own page and from
    /// any earlier connection, and the page stays unanswered, showing no further changes and with buttons that do
    /// nothing, even after this connection closes, until the game loads the panel again (its screen or popup opens
    /// anew). A connection is likewise cut off when the page connects after it; a program that gets no answer to its
    /// `GetStrings` message opens the panel again.
    ///
    /// Fails with `BWR_INVALID` for a NULL or malformed `panel`, with `BWR_GONE` when the game exited, with `BWR_FAILED` when the game shows no such panel
    /// or it cannot be reached, the message saying which, and with `BWR_UNSUPPORTED` on a system other than Windows.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `panel` is NUL-terminated.
    pub unsafe extern "C" fn bwr_panel_open(session: *mut BwrSession, panel: *const c_char) -> BwrStatus {
        guarded(session, |session| {
            let Some(name) = panel_name(session, panel) else {
                return BwrStatus::Invalid;
            };
            platform::panel_open(session, name)
        })
    }
}

export! {
    /// Sends the message `endpoint` with `data_json` (a JSON value; NULL sends `{}`) to the game over the session's
    /// connection to `panel`, as the panel's own page does, for example `OnGameNameChanged` with `{"name":"bwrapi"}` to
    /// `GameCreatePanel`. What the message does shows in the game's answers and screens.
    ///
    /// Fails with `BWR_INVALID` for a NULL, malformed or non-UTF-8 argument and a `data_json` that is not JSON. It
    /// fails with `BWR_FAILED` when the session has no connection to the panel (it never opened one, or the
    /// connection closed, which leaves the session none) and when the connection closes during the call.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; the strings are
    /// NUL-terminated or NULL where allowed.
    pub unsafe extern "C" fn bwr_panel_send(
        session: *mut BwrSession,
        panel: *const c_char,
        endpoint: *const c_char,
        #[csharp = "string? dataJson"] data_json: *const c_char,
    ) -> BwrStatus {
        guarded(session, |session| {
            let Some(name) = panel_name(session, panel) else {
                return BwrStatus::Invalid;
            };
            let Some(endpoint) = (!endpoint.is_null()).then(|| CStr::from_ptr(endpoint).to_str().ok()).flatten().filter(|text| !text.is_empty()) else {
                return invalid(session, "endpoint must be a non-empty UTF-8 string");
            };
            let data = if data_json.is_null() { Ok("{}") } else { CStr::from_ptr(data_json).to_str() };
            let Ok(data) = data else {
                return invalid(session, "data_json is not UTF-8");
            };
            platform::panel_send(session, name, endpoint, data)
        })
    }
}

export! {
    /// Takes the next message the game sent over the session's connection to
    /// `panel`, the JSON `{"endpoint":...,"data":...}`, waiting up to
    /// `timeout_ms` for one (0 does not wait), and writes it to `buffer` and its
    /// length to `*out_length` (see Text in the overview). A message is taken
    /// whole or not at all: one that does not fit (`*out_length` is `capacity` or
    /// more) writes nothing and stays the next message, so a call with a bigger
    /// buffer gets it. `BWR_TIMEOUT`, with `*out_length` 0, when no message came.
    /// The call blocks the calling thread for its wait. Failures are those of
    /// `bwr_panel_send`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `panel` is NUL-terminated;
    /// `buffer` is valid for `capacity` writes; `out_length` for one write.
    pub unsafe extern "C" fn bwr_panel_next(
        session: *mut BwrSession,
        panel: *const c_char,
        buffer: *mut c_char,
        capacity: u32,
        out_length: *mut u32,
        timeout_ms: u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_length.is_null() || (buffer.is_null() && capacity != 0) {
                return invalid(session, "out_length must not be NULL, nor buffer with a capacity");
            }
            *out_length = 0;
            let Some(name) = panel_name(session, panel) else {
                return BwrStatus::Invalid;
            };
            let timeout = std::time::Duration::from_millis(u64::from(timeout_ms));
            platform::panel_next(session, name, timeout, &mut |text: &str| {
                *out_length = u32::try_from(text.len()).unwrap_or(u32::MAX);
                if text.len() >= capacity as usize {
                    return false;
                }
                std::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast::<u8>(), text.len());
                *buffer.add(text.len()) = 0;
                true
            })
        })
    }
}

export! {
    /// Closes the session's connection to `panel`; closing the session closes all
    /// of its connections. A panel the session has no connection to is no failure.
    /// Fails with `BWR_INVALID` for a NULL or malformed `panel`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `panel` is NUL-terminated.
    pub unsafe extern "C" fn bwr_panel_close(session: *mut BwrSession, panel: *const c_char) -> BwrStatus {
        guarded(session, |session| {
            let Some(name) = panel_name(session, panel) else {
                return BwrStatus::Invalid;
            };
            platform::panel_close(session, name);
            BwrStatus::Ok
        })
    }
}

export! {
    /// Sets the session's HTML for the page of the game's web panel `panel`: each time the game serves that page while
    /// the session is open, `html` goes in just before the page's `</head>`, as it is. `panel` names the panel as
    /// `bwr_panel_open` does and as the page names itself (`<route path="panel/<panel>">`), such as `OptionsPanel` (the
    /// settings screen of the main menu and of the in-match menu), `GameCreatePanel` or `MapBrowserPanel`; it is ASCII
    /// letters, digits and `_`, less than 64 bytes. A page the game's browser already shows keeps what it had; the panel
    /// takes the HTML the next time the game loads it (the screen or popup opens anew). Another call for the same panel
    /// replaces the session's HTML, and NULL or an empty `html` takes it off; closing the session, or the end of its
    /// process, takes off all of it. The HTML of several sessions for one panel goes in the order each first set it. A
    /// page the game serves as other than a complete `200` response of at most 64 KiB with a `</head>` goes out as the
    /// game wrote it.
    ///
    /// The HTML runs in the panel's page, which the game serves from `http://127.0.0.1:<port>` and lays out itself, so
    /// a script in it finds its place in the page's own structure. It works for `bwr_open` and `bwr_open_self` sessions
    /// when the game runs the in-game DLL (`BWR_CAP_PANEL_HTML`). Fails with `BWR_INVALID` for a NULL or malformed
    /// `panel`, with `BWR_UNSUPPORTED` while `BWR_CAP_PANEL_HTML` is 0 or for a `bwr_open_self` session in a process
    /// that is no game running the frame hook, and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `panel` is NUL-terminated, and `html` NUL-terminated or NULL.
    pub unsafe extern "C" fn bwr_panel_html_set(
        session: *mut BwrSession,
        panel: *const c_char,
        #[csharp = "string? html"] html: *const c_char,
    ) -> BwrStatus {
        guarded(session, |session| {
            let Some(name) = panel_name(session, panel) else {
                return BwrStatus::Invalid;
            };
            let html = (!html.is_null()).then(|| CStr::from_ptr(html).to_bytes()).filter(|html| !html.is_empty());
            platform::panel_html_set(session, name, html)
        })
    }
}
