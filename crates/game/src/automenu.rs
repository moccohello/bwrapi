use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool,
    Ordering::{Acquire, Release},
};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bwrapi_engine::lobby::{open_type, slot_id, Seat, PLAYER_SLOTS, SLOTS};
use bwrapi_layout::{packet, Layout};
use bwrapi_memory::InProcessMemory;
use windows_sys::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, FindNextFileW, FILE_ATTRIBUTE_DIRECTORY, WIN32_FIND_DATAW};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CHAR};

use crate::battlenet::{self, Driver, Settings};
use crate::config::{game_type_value, pick_for_instance, race, Race};
use crate::dialog::Dialogs;
use crate::ini;
use crate::lobby::slot_type;
use crate::mapfile::{self, FileKind};
use crate::menu_flow::{self, rule, Act, CreateStep, Deadline, Due, Front, Kind, LobbyStep, Phase, Popup, Seen, Want, RECOVER};
use crate::random::{CrtRand, Mt19937};
use crate::screen::{
    self,
    controls::create::{slot_entry, RACE_COMBO, SLOT_COMBO},
    Screen,
};

pub(crate) use crate::menu_flow::Network;

/// A press runs the control's handler, past the game's own input, and no screen shows when it has finished opening: a
/// screen is pressed once it has stood this long.
const SETTLE: Duration = Duration::from_millis(1500);
/// The host starts once its start button stood enabled, and the lobby's slots unchanged, this long: the game enables the
/// button once it has added a joined player, and the player's own first requests, such as a move to an observer slot,
/// come after that.
const LOBBY_SETTLE: Duration = Duration::from_secs(3);
/// The same limit as BWAPI.
const MAX_MAP_FAILURES: u32 = 50;
/// The same limit as BWAPI, counted in bytes of the name.
const CHARACTER_BYTES: usize = 24;
const NEW_CHARACTER: &str = "bwapi";
const EMPTY_CHARACTER: &str = "empty";
/// What the new-ID popup keeps of a typed name besides ASCII letters and digits; it drops `- & + ^` and garbles the rest.
const CHARACTER_PUNCTUATION: &str = " _.!#$%'(),@[]`{}~";
/// The map list's root folder as the game's label shows it.
const MAP_ROOT: &str = "Maps";
const SHARED_FOLDER: &str = "BWRAPI";

fn character_refusal(name: &str) -> Option<String> {
    let character = name.chars().find(|character| !character.is_ascii_alphanumeric() && !CHARACTER_PUNCTUATION.contains(*character))?;
    Some(format!(
        "character_name {name} has {character:?}, which the game does not take in a character name: use ASCII letters, digits and the characters {CHARACTER_PUNCTUATION:?}"
    ))
}

fn prefix(mut text: String, bytes: usize) -> String {
    text.truncate(text.floor_char_boundary(bytes));
    text
}

/// What the menus are driven to: nothing, a single player game, or a game of the connection entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Off,
    SinglePlayer,
    Network,
}

/// The order the maps of a pattern are played in; `None` in a `Config` plays none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MapOrder {
    Random,
    Sequence,
}

/// The game a network lobby goes to: its own, the first the list shows, or one by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Game {
    #[default]
    Host,
    First,
    Named(String),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Config {
    mode: Mode,
    restart: bool,
    game: Game,
    character: String,
    map: String,
    iteration: Option<MapOrder>,
    /// The connection entry: Battle.net's, or else the local network's.
    battle_net: bool,
    race: Option<Race>,
    enemy_races: [Option<Race>; 8],
    enemy_count: u32,
    game_type: Option<u32>,
    game_type_extra: String,
    start: Start,
    observer: bool,
    /// A host opens its lobby's observer slots, which the game starts closed, so that players can join to watch.
    opens_observers: bool,
}

/// When a host starts the match of its lobby.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Start {
    /// When the request to start comes.
    #[default]
    Asked,
    /// BWAPI's `wait_for_min_players`, `wait_for_max_players` and `wait_for_time`.
    Players { min: u32, max: u32, wait_ms: i32 },
}

impl Start {
    /// BWAPI's rule, which counts the players in the player slots, and the observers here too: the host does not start
    /// before `min` are in the lobby unless no slot is open, and then starts once `max` are in, or no player slot is open,
    /// or the time is over.
    fn due(self, asked: bool, rows: &[(u8, u8)], waited: impl FnOnce(i32) -> bool) -> bool {
        let Self::Players { min, max, wait_ms } = self else { return asked };
        let (players, observers) = rows.split_at(PLAYER_SLOTS.min(rows.len()));
        let count = |slots: &[(u8, u8)], kind: u8| slots.iter().filter(|(shown, _)| *shown == kind).count() as u32;
        let people = count(players, slot_type::HUMAN) + count(observers, slot_type::OBSERVER);
        let open_players = count(players, slot_type::OPEN);
        let open = open_players + count(observers, slot_type::OBSERVER_OPEN);
        (people >= min || open == 0) && (people >= max || open_players == 0 || waited(wait_ms))
    }
}

impl Config {
    pub(crate) fn load(instance: usize) -> Self {
        let upper = |key: &str, default: &str| ini::upper("auto_menu", key, default);
        let text = |key: &str, default: &str| ini::string("auto_menu", key, default);
        let mut enemy_races: [String; 8] = Default::default();
        enemy_races[0] = upper("enemy_race", "RANDOM");
        for (index, race) in enemy_races.iter_mut().enumerate().skip(1) {
            *race = upper(&format!("enemy_race_{index}"), "DEFAULT");
        }
        let first = enemy_races[0].clone();
        for race in enemy_races.iter_mut().skip(1).filter(|race| race.as_str() == "DEFAULT") {
            race.clone_from(&first);
        }
        let mode = upper("auto_menu", "OFF");
        let restart = upper("auto_restart", "OFF");
        Self {
            battle_net: mode == "BATTLE_NET" || menu_flow::names_battle_net(&text("lan_mode", "Local Area Network (UDP)")),
            mode: match mode.as_str() {
                "" | "OFF" => Mode::Off,
                "SINGLE_PLAYER" => Mode::SinglePlayer,
                _ => Mode::Network,
            },
            restart: !restart.is_empty() && restart != "OFF",
            game: match text("game", "").as_str() {
                "" => Game::Host,
                "JOIN_FIRST" => Game::First,
                name => Game::Named(name.to_owned()),
            },
            character: prefix(text("character_name", "FIRST"), CHARACTER_BYTES),
            map: text("map", "").replace('/', "\\"),
            iteration: match upper("mapiteration", "RANDOM").as_str() {
                "RANDOM" => Some(MapOrder::Random),
                "SEQUENCE" => Some(MapOrder::Sequence),
                _ => None,
            },
            race: Race::named(&pick_for_instance(&upper("race", "RANDOM"), instance)),
            enemy_races: enemy_races.map(|name| Race::named(&name)),
            enemy_count: (ini::int("auto_menu", "enemy_count", 1) as u32).min(7),
            game_type: game_type_value(&upper("game_type", "MELEE")),
            game_type_extra: text("game_type_extra", ""),
            start: Start::Players {
                min: ini::int("auto_menu", "wait_for_min_players", 2) as u32,
                max: ini::int("auto_menu", "wait_for_max_players", 8) as u32,
                wait_ms: ini::int("auto_menu", "wait_for_time", 30000),
            },
            observer: upper("observer", "OFF") == "ON",
            opens_observers: true,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.mode != Mode::Off
    }

    fn single_player(&self) -> bool {
        self.mode == Mode::SinglePlayer
    }

    fn restarts(&self) -> bool {
        self.restart
    }

    fn lobby(lobby: &Lobby) -> Self {
        Self {
            mode: if lobby.network == Network::SinglePlayer { Mode::SinglePlayer } else { Mode::Network },
            restart: true,
            game: match lobby.network {
                Network::Join if lobby.game.is_empty() => Game::First,
                Network::Join => Game::Named(lobby.game.clone()),
                _ => Game::Host,
            },
            character: "FIRST".to_owned(),
            map: lobby.map.replace('/', "\\"),
            iteration: Some(MapOrder::Sequence),
            battle_net: lobby.battle_net_entry,
            race: Some(Race::number(lobby.race)),
            enemy_races: [Some(Race::number(race::RANDOM)); 8],
            enemy_count: 1,
            game_type: Some(lobby.game_type),
            game_type_extra: String::new(),
            start: Start::Asked,
            observer: false,
            opens_observers: false,
        }
    }

    /// The local player in slot 0 with its race, `enemy_count` computers after it with theirs, and every other slot closed.
    fn slots(&self, picked: &Picked) -> [SlotWish; SLOTS] {
        std::array::from_fn(|slot| match slot {
            0 => SlotWish { kind: SlotKind::Human, race: picked.own },
            _ if slot <= self.enemy_count as usize => SlotWish { kind: SlotKind::Computer, race: picked.enemy[slot] },
            _ => SlotWish { kind: SlotKind::Closed, race: None },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotKind {
    Human,
    Computer,
    Open,
    Closed,
}

impl SlotKind {
    pub(crate) fn from_slot_type(raw: u32) -> Self {
        match u8::try_from(raw) {
            Ok(slot_type::HUMAN) => Self::Human,
            Ok(slot_type::COMPUTER) => Self::Computer,
            Ok(slot_type::OPEN) => Self::Open,
            _ => Self::Closed,
        }
    }

    fn slot_type(self) -> u8 {
        match self {
            Self::Human => slot_type::HUMAN,
            Self::Computer => slot_type::COMPUTER,
            Self::Open => slot_type::OPEN,
            Self::Closed => slot_type::CLOSED,
        }
    }
}

/// `race` is BWAPI's race number; `None` leaves the race the screen shows, as BWAPI leaves it for a name that is no race.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotWish {
    pub kind: SlotKind,
    pub race: Option<u32>,
}

impl SlotWish {
    /// What a screen that does not take a wish shows instead.
    fn shown((kind, race): (u8, u8)) -> Self {
        let kind = match kind {
            slot_type::HUMAN | slot_type::OBSERVER => SlotKind::Human,
            slot_type::COMPUTER => SlotKind::Computer,
            slot_type::OPEN | slot_type::OBSERVER_OPEN => SlotKind::Open,
            _ => SlotKind::Closed,
        };
        Self { kind, race: (race != u8::MAX).then_some(u32::from(race)) }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Lobby {
    pub network: Network,
    pub battle_net_entry: bool,
    pub map: String,
    pub game_type: u32,
    pub game: String,
    pub settings: Settings,
    /// The local player's race.
    pub race: u32,
}

impl Lobby {
    fn opens_as(&self, other: &Lobby) -> bool {
        let key = |lobby: &Lobby| {
            let Settings { password, private, turn_rate, .. } = &lobby.settings;
            (lobby.network, lobby.battle_net_entry, lobby.map.clone(), lobby.game_type, lobby.game.clone(), password.clone(), *private, *turn_rate)
        };
        key(self) == key(other)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    Working,
    Ready,
    Failed(String),
}

/// The slot, its wish and whether it was asked before the last `set_slot`, and the local player's race before it.
struct SlotUndo {
    slot: usize,
    before: SlotWish,
    was_asked: bool,
    race: Option<(Option<Race>, Option<u32>)>,
}

/// The slots a lobby is driven to, from the settings or a request, and as the lobby last showed them.
struct Seats {
    wish: [SlotWish; SLOTS],
    /// The slots asked for and not yet shown, which a lobby's host sends for; a slot shown as asked is the lobby's again,
    /// for the players who join or move into it. A slot no one asked for takes what a screen that fixes it shows.
    asked: [bool; SLOTS],
    shown: [(u8, u8); SLOTS],
    undo: Option<SlotUndo>,
}

impl Seats {
    fn new(wish: [SlotWish; SLOTS]) -> Self {
        Self { wish, asked: [false; SLOTS], shown: [(0, u8::MAX); SLOTS], undo: None }
    }

    fn ask(&mut self, slot: usize, wish: SlotWish) {
        self.wish[slot] = wish;
        self.asked[slot] = true;
    }

    fn slots_shown(&mut self) {
        self.undo = None;
        self.asked = [false; SLOTS];
    }
}

struct LobbyRun {
    lobby: Lobby,
    go: bool,
    ready: bool,
    error: Option<String>,
    /// False while the lobby waits for the next request and leaves the screens to the player.
    driving: bool,
    lobby_screen: Option<usize>,
    rejoins_left: u32,
    /// The refusal popup now open was counted in `rejoins_left`.
    refused: bool,
}

const REJOINS: u32 = 3;

impl LobbyRun {
    fn new(lobby: Lobby) -> Self {
        Self { lobby, go: false, ready: false, error: None, driving: false, lobby_screen: None, rejoins_left: REJOINS, refused: false }
    }

    /// The first failure stands.
    fn fail(&mut self, reason: String) {
        self.error.get_or_insert(reason);
    }

    fn progress(&self) -> Progress {
        match (&self.error, self.ready) {
            (Some(reason), _) => Progress::Failed(reason.clone()),
            (None, true) => Progress::Ready,
            (None, false) => Progress::Working,
        }
    }
}

/// The map draw's engine, seeded once as BWAPI seeds it: `seed_override`, or else the system clock in its 100 ns ticks.
fn map_engine(seed: Option<i32>) -> Mt19937 {
    let clock = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u32);
    Mt19937::new(seed.map_or(clock, |seed| seed as u32))
}

struct Saved {
    config: Config,
    maps: Maps,
}

#[derive(Default)]
pub(crate) struct Maps {
    source: String,
    folders: Vec<String>,
    pool: Vec<(String, FileKind)>,
    iteration: Option<MapOrder>,
    cursor: usize,
    chosen: String,
    chosen_kind: FileKind,
    /// The directory of the files when it is outside the game's map folders, which the game does not list:
    /// the chosen file is copied into the BWRAPI map folder and picked there.
    outside: Option<PathBuf>,
}

struct Menu {
    config: Config,
    maps: Maps,
    draw: Mt19937,
    failures: u32,
    phase: Phase,
    front: Front,
    /// The races a random choice drew, once per configuration.
    picked: Picked,
    /// The directory, the file in it and the name the copy in the BWRAPI folder takes.
    copy: Option<(PathBuf, String, String)>,
    instance: usize,
    seats: Seats,
    run: Option<LobbyRun>,
    saved: Option<Saved>,
    /// The lobby commands of the step, sent once the lock is released: the game's code can handle the next menu message
    /// inside them and come back here.
    deferred: Vec<Send>,
    /// The last failure written to the log, which a setting-driven menu has no request to report to.
    logged: String,
    /// The last press that opened a network lobby created a game, not a join: a game whose `bwapi.ini` names a map joins too.
    hosting: bool,
    /// The character name typed into the new-ID popup and not yet chosen on the login screen.
    typed: Option<String>,
}

enum Send {
    Drop(u32),
    Command(Vec<u8>),
}

#[derive(Default)]
struct Picked {
    own: Option<u32>,
    enemy: [Option<u32>; 8],
}

static MENU: Mutex<Option<Menu>> = Mutex::new(None);
static ENABLED: AtomicBool = AtomicBool::new(false);
static COPY_PENDING: AtomicBool = AtomicBool::new(false);

fn menu() -> std::sync::MutexGuard<'static, Option<Menu>> {
    crate::lock(&MENU)
}

pub(crate) fn configure(instance: usize, seed: Option<i32>) {
    let config = Config::load(instance);
    let scanned = scan_if_new(&config);
    menu().get_or_insert_with(|| Menu::new(instance, seed)).configure(config, scanned);
}

/// The settings are read again at every match start and end; a match end also draws the next map.
pub(crate) fn reload(match_ended: bool) {
    let config = Config::load(ini::instance_number());
    let scanned = scan_if_new(&config);
    if let Some(menu) = menu().as_mut() {
        menu.configure(config, scanned);
        if match_ended && menu.run.is_none() {
            menu.choose_new_map();
        }
    }
}

fn scan_if_new(config: &Config) -> Option<Maps> {
    let current = menu().as_ref().map(|menu| menu.saved.as_ref().map_or(&menu.maps, |saved| &saved.maps).source.clone());
    (current.as_deref() != Some(config.map.as_str())).then(|| Maps::scan(&config.map))
}

pub(crate) fn copy_chosen() {
    if !COPY_PENDING.swap(false, Acquire) {
        return;
    }
    let Some(job) = menu().as_ref().and_then(|menu| menu.copy.clone()) else { return };
    std::thread::spawn(move || {
        let copied = shared_folder()
            .ok_or_else(|| std::io::Error::other("the Documents folder is unknown"))
            .and_then(|to| std::fs::create_dir_all(&to).and_then(|()| std::fs::copy(job.0.join(&job.1), to.join(&job.2))));
        if let Some(menu) = menu().as_mut().filter(|menu| menu.copy.as_ref() == Some(&job)) {
            menu.copy = None;
            if let Err(error) = copied {
                menu.copy_failed(format!("{} could not be copied into the BWRAPI map folder: {error}", job.1));
            }
        }
    });
}

pub(crate) fn active() -> bool {
    ENABLED.load(Acquire)
}

pub(crate) fn begin_lobby(lobby: Lobby, scanned: Maps) -> Result<(), String> {
    let mut guard = menu();
    let menu = guard.get_or_insert_with(|| Menu::new(ini::instance_number(), None));
    menu.begin_lobby(lobby, scanned)
}

pub(crate) fn lobby_progress() -> Option<(Progress, bool)> {
    menu().as_ref()?.run.as_ref().map(|run| (run.progress(), run.go))
}

pub(crate) fn lobby_view() -> Option<[(u8, u8); SLOTS]> {
    let guard = menu();
    let menu = guard.as_ref()?;
    menu.run.as_ref().map(|_| menu.seats.shown)
}

pub(crate) fn clear_lobby_failure() {
    if let Some(menu) = menu().as_mut() {
        if let Phase::Lobby { step, .. } = &mut menu.phase {
            if matches!(step, LobbyStep::Starting) {
                *step = LobbyStep::Ready;
            }
        }
        if let Some(run) = menu.run.as_mut() {
            run.error = None;
            run.go = false;
        }
    }
}

pub(crate) fn set_driving(driving: bool) {
    if let Some(run) = menu().as_mut().and_then(|menu| menu.run.as_mut()) {
        run.driving = driving;
    }
}

/// True when the player left a lobby that stood as asked.
pub(crate) fn watch_lobby(memory: &InProcessMemory, layout: &Layout, outside_match: bool) -> bool {
    let Some(mut guard) = crate::try_lock(&MENU) else { return false };
    let Some(menu) = guard.as_mut() else { return false };
    if matches!(menu.phase, Phase::BackingOut) {
        return false;
    }
    let Some(run) = menu.run.as_mut() else { return false };
    let seen = see(&Dialogs::new(memory, layout));
    let lobby = match run.lobby.network {
        Network::SinglePlayer => seen.addr(Screen::Create).filter(|_| seen.single_create),
        _ => seen.addr(Screen::Chat),
    };
    if let Some(lobby) = lobby {
        if run.ready {
            run.lobby_screen = Some(lobby);
        }
        return false;
    }
    if !outside_match || !menu_flow::left(run.lobby_screen, &seen) {
        return false;
    }
    menu.end_lobby();
    true
}

pub(crate) fn set_slot(memory: &InProcessMemory, layout: &Layout, slot: usize, wish: SlotWish) -> Result<(), String> {
    let local = bwrapi_engine::lobby::open_local_slot(memory, layout);
    let mut guard = menu();
    let menu = guard.as_mut().ok_or("no lobby is open")?;
    menu.set_slot(slot, wish, local)
}

/// Sends the move of the player in slot `from` toward slot `to`; the slots are no longer wishes of `set_slot`.
pub(crate) fn move_player(memory: &InProcessMemory, layout: &Layout, from: usize, to: usize) -> Result<Moved, String> {
    let mut guard = menu();
    let menu = guard.as_mut().filter(|menu| menu.run.is_some()).ok_or("no lobby is open")?;
    let network = menu.run.as_ref().map_or(Network::SinglePlayer, |run| run.lobby.network);
    let seats = bwrapi_engine::lobby::seats(memory, layout).ok_or("the game shows no player table")?;
    let local = bwrapi_engine::lobby::local_slot(memory, layout);
    let (command, moved) = plan_move(network, &seats, local, from, to)?;
    menu.seats.asked[from] = false;
    menu.seats.asked[to] = false;
    drop(guard);
    crate::commands::lobby_command(memory, layout, &command);
    Ok(moved)
}

pub(crate) fn start_lobby() -> Result<(), String> {
    let mut guard = menu();
    let run = guard.as_mut().and_then(|menu| menu.run.as_mut()).ok_or("no lobby is open")?;
    run.go = true;
    Ok(())
}

pub(crate) fn cancel_lobby() {
    let mut guard = menu();
    let menu = guard.get_or_insert_with(|| Menu::new(ini::instance_number(), None));
    menu.cancel_lobby();
}

pub(crate) fn stop_cancelling() {
    if let Some(menu) = menu().as_mut().filter(|menu| matches!(menu.phase, Phase::BackingOut)) {
        menu.phase = Phase::Walking;
    }
}

pub(crate) fn end_lobby() {
    if let Some(menu) = menu().as_mut() {
        menu.end_lobby();
    }
}

pub(crate) fn lobby_map() -> String {
    menu().as_ref().map(|menu| menu.maps.chosen.clone()).unwrap_or_default()
}

/// Whether the lobby's chosen file is a replay, as its content tells.
pub(crate) fn lobby_plays_replay() -> bool {
    menu().as_ref().is_some_and(|menu| menu.maps.chosen_kind == FileKind::Replay)
}

pub(crate) fn step(memory: &InProcessMemory, layout: &Layout, window: HWND, in_match: bool) {
    if in_match {
        return;
    }
    // The state is locked while the step is decided; its presses run after the lock is released, because a press runs the
    // game's code, which can handle the next menu message inside it and come back here.
    let Some(mut guard) = crate::try_lock(&MENU) else { return };
    let Some(menu) = guard.as_mut() else { return };
    if menu.run.as_ref().is_some_and(|run| !run.driving) {
        return;
    }
    if !menu.config.enabled() || menu.failures > MAX_MAP_FAILURES {
        return;
    }
    let dialogs = Dialogs::recording(memory, layout);
    menu.run(&dialogs, memory, layout, window);
    let plan = dialogs.take_plan();
    let sends = std::mem::take(&mut menu.deferred);
    drop(guard);
    for send in sends {
        match send {
            Send::Drop(storm) => crate::commands::lobby_drop(memory, layout, storm),
            Send::Command(command) => crate::commands::lobby_command(memory, layout, &command),
        }
    }
    Dialogs::new(memory, layout).perform(&plan);
}

fn see(dialogs: &Dialogs) -> Seen {
    let mut seen = Seen { open: Vec::new(), single_create: false, popup_ok: None, stranger: None };
    for dialog in dialogs.list() {
        let name = dialogs.name(dialog);
        match Screen::named(&name) {
            Some(screen) => seen.open.push((screen, dialog)),
            None => {
                seen.stranger.get_or_insert((name, dialog));
            }
        }
    }
    if let Some(create) = seen.addr(Screen::Create) {
        seen.single_create = dialogs.child(create, SLOT_COMBO).is_some();
    }
    if let Some((position, popup)) = seen.popup() {
        seen.popup_ok = dialogs.child(popup, screen::POPUPS[position].1).filter(|button| dialogs.is_visible(*button));
    }
    seen
}

enum Tick {
    Idle,
    Try,
    Chosen,
    Failed,
}

impl Menu {
    fn new(instance: usize, seed: Option<i32>) -> Self {
        Self {
            config: Config::default(),
            maps: Maps::default(),
            draw: map_engine(seed),
            failures: 0,
            phase: Phase::Walking,
            front: Front::new(Instant::now()),
            picked: Picked::default(),
            copy: None,
            instance,
            seats: Seats::new(Config::default().slots(&Picked::default())),
            run: None,
            saved: None,
            deferred: Vec::new(),
            logged: String::new(),
            hosting: false,
            typed: None,
        }
    }

    fn configure(&mut self, config: Config, scanned: Option<Maps>) {
        if let Some(saved) = self.saved.as_mut() {
            if let Some(maps) = scanned {
                saved.maps = maps;
            }
            saved.config = config;
        } else {
            ENABLED.store(config.enabled(), Release);
            self.reload(config, scanned);
        }
    }

    fn reload(&mut self, config: Config, maps: Option<Maps>) {
        self.failures = 0;
        let mut changed = false;
        if let Some(maps) = maps.filter(|maps| maps.source != self.maps.source) {
            self.maps = maps;
            changed = true;
        }
        if self.maps.iteration != config.iteration {
            self.maps.iteration = config.iteration;
            self.maps.cursor = 0;
            changed = true;
        }
        self.config = config;
        // BWAPI draws the races with the C runtime's rand, which it seeds with the tick count each time it reads the settings.
        let mut rand = CrtRand::new(unsafe { GetTickCount() });
        let mut pick = |race: Race| race.pick(|count| rand.next() % count);
        self.picked.own = self.config.race.map(&mut pick);
        for slot in 1..8 {
            self.picked.enemy[slot] = self.config.enemy_races[slot].map(&mut pick);
        }
        self.seats = Seats::new(self.config.slots(&self.picked));
        if changed {
            self.choose_new_map();
        }
    }

    fn choose_new_map(&mut self) {
        let maps = &mut self.maps;
        if maps.pool.is_empty() {
            return;
        }
        let index = match maps.iteration {
            Some(MapOrder::Random) => self.draw.sample_one(maps.pool.len()),
            Some(MapOrder::Sequence) => {
                if maps.cursor >= maps.pool.len() {
                    maps.cursor = 0;
                }
                maps.cursor += 1;
                maps.cursor - 1
            }
            None => return,
        };
        let (file, kind) = maps.pool[index].clone();
        maps.chosen = if maps.outside.is_some() { listed_name(&file, kind) } else { file.clone() };
        maps.chosen_kind = kind;
        self.copy = maps.outside.clone().map(|directory| (directory, file, maps.chosen.clone()));
        COPY_PENDING.store(self.copy.is_some(), Release);
        self.restart_pick();
    }

    fn restart_pick(&mut self) {
        if let Phase::Creating { step, opened_from, .. } = &mut self.phase {
            *step = CreateStep::Climb;
            *opened_from = None;
        }
    }

    fn begin_lobby(&mut self, lobby: Lobby, scanned: Maps) -> Result<(), String> {
        if lobby.network != Network::Join && scanned.pool.is_empty() {
            return Err(format!("no map file matches {}", lobby.map));
        }
        let stands = self.run.as_ref().is_some_and(|run| run.lobby_screen.is_some() && run.lobby.opens_as(&lobby));
        if self.saved.is_none() {
            self.saved = Some(Saved { config: self.config.clone(), maps: std::mem::take(&mut self.maps) });
        }
        self.maps = scanned;
        self.reload(Config::lobby(&lobby), None);
        self.typed = None;
        self.phase = if stands { Phase::Walking } else { Phase::Begin };
        self.run = Some(LobbyRun::new(lobby));
        ENABLED.store(true, Release);
        Ok(())
    }

    fn cancel_lobby(&mut self) {
        if self.run.is_none() {
            self.saved = Some(Saved { config: self.config.clone(), maps: std::mem::take(&mut self.maps) });
            self.failures = 0;
            let lobby = Lobby {
                network: Network::SinglePlayer,
                battle_net_entry: false,
                map: String::new(),
                game_type: 0,
                game: String::new(),
                settings: Settings::default(),
                race: race::RANDOM,
            };
            self.run = Some(LobbyRun::new(lobby));
            self.config = Config { mode: Mode::SinglePlayer, ..Config::default() };
            ENABLED.store(true, Release);
        }
        if let Some(run) = self.run.as_mut() {
            run.go = false;
            run.error = None;
        }
        self.phase = Phase::BackingOut;
    }

    /// `local` is the network lobby's slot of the local player; a single player game's create screen has it in slot 0.
    fn set_slot(&mut self, slot: usize, wish: SlotWish, local: Option<usize>) -> Result<(), String> {
        let run = self.run.as_mut().ok_or("no lobby is open")?;
        let local = if run.lobby.network == Network::SinglePlayer { Some(0) } else { local };
        let own = local == Some(slot);
        if slot >= PLAYER_SLOTS && run.lobby.network == Network::SinglePlayer {
            return Err("a single player game has no observer slots".to_owned());
        }
        if slot >= PLAYER_SLOTS && !matches!(wish.kind, SlotKind::Open | SlotKind::Closed) {
            return Err("an observer slot is open or closed: it takes no computer and has no race to choose".to_owned());
        }
        if run.lobby.network == Network::Join && !own {
            return Err("only the host changes the other slots of a network lobby".to_owned());
        }
        if run.lobby.network == Network::SinglePlayer && wish.kind == SlotKind::Open {
            return Err("a single player game's slots are a computer or closed".to_owned());
        }
        if own != (wish.kind == SlotKind::Human) {
            return Err(match local {
                _ if own => format!("slot {slot} is the local player's"),
                Some(local) => format!("the only human slot asked for is the local player's, slot {local}"),
                None => "the local player sits in no slot of the lobby".to_owned(),
            });
        }
        let race = own.then_some((self.config.race, self.picked.own));
        let seats = &mut self.seats;
        seats.undo = Some(SlotUndo { slot, before: seats.wish[slot], was_asked: seats.asked[slot], race });
        seats.ask(slot, wish);
        run.ready = false;
        let now = Instant::now();
        match &mut self.phase {
            Phase::Creating { step, deadline, .. } if matches!(step, CreateStep::Settings | CreateStep::Ready) => {
                *step = CreateStep::Settings;
                *deadline = Deadline::start(rule::SINGLE_SLOTS, now);
            }
            Phase::Lobby { step, deadline, .. } if own => {
                *step = LobbyStep::Race;
                *deadline = Deadline::now(rule::RACE, now);
            }
            Phase::Lobby { step, deadline, .. } => {
                *step = LobbyStep::Slots;
                *deadline = Deadline::now(rule::HOST_SLOTS, now);
            }
            _ => {}
        }
        if let Some(race) = wish.race.filter(|_| own) {
            self.config.race = Some(Race::number(race));
            self.picked.own = Some(race);
        }
        Ok(())
    }

    /// Takes back the last `set_slot`; false when there is none.
    fn undo_slot(&mut self) -> bool {
        let Some(SlotUndo { slot, before, was_asked, race }) = self.seats.undo.take() else { return false };
        self.seats.wish[slot] = before;
        self.seats.asked[slot] = was_asked;
        if let Some((config, picked)) = race {
            self.config.race = config;
            self.picked.own = picked;
        }
        true
    }

    /// A slot the lobby does not take goes back to the wish before the last `set_slot`, or else stays as the screen shows it.
    fn give_up_slot(&mut self, slot: usize) {
        if !self.undo_slot() {
            self.seats.wish[slot] = SlotWish::shown(self.seats.shown[slot]);
            self.seats.asked[slot] = false;
        }
    }

    fn end_lobby(&mut self) {
        self.run = None;
        self.phase = Phase::Walking;
        let Some(Saved { config, maps }) = self.saved.take() else { return };
        ENABLED.store(config.enabled(), Release);
        self.reload(config, Some(maps));
    }

    fn fail(&mut self, reason: String) {
        if matches!(self.phase, Phase::Battle { .. }) {
            self.phase = Phase::Walking;
        }
        match self.run.as_mut() {
            Some(run) => run.fail(reason),
            None => self.log_once(reason),
        }
    }

    fn log_once(&mut self, reason: String) {
        if self.logged != reason {
            crate::bwapi::log(&format!("auto_menu: {reason}"));
            self.logged = reason;
        }
    }

    fn hosts(&self) -> bool {
        self.hosting
    }

    fn new_name(&self) -> &str {
        match self.config.character.as_str() {
            "FIRST" => NEW_CHARACTER,
            "" => EMPTY_CHARACTER,
            name => name,
        }
    }

    fn creating(&self) -> bool {
        !self.maps.source.is_empty()
    }

    fn want(&self) -> Want {
        Want {
            single: self.config.single_player(),
            request: self.run.as_ref().map(|run| (run.lobby.network, run.lobby.battle_net_entry)),
            creating: self.creating(),
            rejoins_left: self.run.as_ref().map_or(0, |run| run.rejoins_left),
            refused: self.run.as_ref().is_some_and(|run| run.refused),
            errored: self.run.as_ref().is_some_and(|run| run.error.is_some()),
            restarts: self.config.restarts(),
            host_ready: !self.maps.chosen.is_empty() && self.copy.is_none(),
        }
    }

    fn enter(&mut self, kind: Kind, now: Instant) {
        if kind != self.phase.kind() {
            if let Some(phase) = Phase::enter(kind, self.instance, now) {
                self.phase = phase;
            }
        }
    }

    fn run(&mut self, dialogs: &Dialogs, memory: &InProcessMemory, layout: &Layout, window: HWND) {
        let now = Instant::now();
        let seen = see(dialogs);
        if let Some(run) = self.run.as_mut() {
            run.ready = false;
            run.refused &= seen.popup().is_some();
        }
        if let Phase::Battle { driver } = &self.phase {
            driver.show_password(seen.has(Screen::Password));
        }
        if let Some(reason) = match &self.phase {
            Phase::Battle { driver } => driver.failure(),
            _ => None,
        } {
            self.fail(reason);
        }
        let want = self.want();
        let (kind, act) = menu_flow::next(self.phase.kind(), &seen, &want);
        self.enter(kind, now);
        if !matches!(act, Act::BackOut) {
            if let Some((_, dialog)) = seen.front(&want) {
                self.front.watch(dialog, now);
            }
        }
        match act {
            Act::Wait => {}
            Act::BackOut => self.cancel_step(dialogs, &seen, now),
            Act::Press { screen, button, settle, then } => {
                if let Some(dialog) = seen.addr(screen) {
                    if self.front.settled(dialog, settle.wait(SETTLE), now) {
                        self.enter(then, now);
                        if let Some(control) = dialogs.child(dialog, button) {
                            dialogs.press(control);
                        }
                    }
                }
            }
            Act::NewName => {
                if self.config.character != "WAIT" && seen.addr(Screen::NewName).is_some_and(|dialog| self.front.settled(dialog, SETTLE, now)) {
                    if let Some(name) = self.typed.clone() {
                        self.fail(format!("the game did not create the character {name}: its new-ID popup stayed open"));
                        return;
                    }
                    let name = self.new_name().to_owned();
                    post_text(window, &name);
                    post_char(window, 0x0d);
                    post_char(window, 0x0d);
                    self.typed = Some(name);
                }
            }
            Act::Popup { how, then } => self.popup(dialogs, &seen, how, then, now),
            Act::Login => {
                if let Some(dialog) = seen.addr(Screen::Login) {
                    self.login(dialogs, dialog, now);
                }
            }
            Act::Connection => {
                if let Some(dialog) = seen.addr(Screen::ConnSel) {
                    self.connection(dialogs, dialog, now);
                }
            }
            Act::ConnectionEnded => {
                if seen.addr(Screen::ConnSel).is_some_and(|dialog| self.front.settled(dialog, SETTLE, now)) {
                    self.enter(Kind::Walking, now);
                    let network = if self.config.battle_net { "the Battle.net sign-in" } else { "the local network" };
                    self.fail(format!("{network} ended on the connection screen without connecting"));
                }
            }
            Act::Stuck => {
                if let Some((name, dialog)) = &seen.stranger {
                    if self.front.settled(*dialog, SETTLE, now) && crate::lobby::in_menus(memory, layout) {
                        self.fail(format!("the menu is on a screen this request cannot leave: {name}"));
                    }
                }
            }
            Act::GameList => {
                if let Some(dialog) = seen.addr(Screen::GameSel) {
                    self.game_list(dialogs, dialog, now);
                }
            }
            Act::Create => {
                if let Some(dialog) = seen.addr(Screen::Create) {
                    self.create_screen(dialogs, dialog, now);
                }
            }
            Act::Lobby => {
                if let Some(dialog) = seen.addr(Screen::Chat) {
                    self.lobby(dialogs, memory, layout, dialog, now);
                }
            }
            Act::Host => {
                if let Some(run) = self.run.as_ref() {
                    let driver =
                        Driver::host(run.lobby.game_type, run.lobby.settings.clone(), self.maps.chosen.clone(), self.maps.folders.clone(), MAP_ROOT);
                    self.phase = Phase::Battle { driver };
                    self.hosting = true;
                }
            }
            Act::Join => {
                if let Some(run) = self.run.as_ref() {
                    self.phase = Phase::Battle {
                        driver: Driver::join(run.lobby.game.clone(), run.lobby.settings.password.clone(), run.rejoins_left < REJOINS),
                    };
                    self.hosting = false;
                }
            }
        }
    }

    fn popup(&mut self, dialogs: &Dialogs, seen: &Seen, how: Popup, then: Kind, now: Instant) {
        let (Some((position, popup)), Some(button)) = (seen.popup(), seen.popup_ok) else { return };
        if !self.front.settled(popup, SETTLE / 3, now) {
            return;
        }
        let (name, ok) = screen::POPUPS[position];
        let text = dialogs.message(popup, ok);
        let refused = matches!(how, Popup::Rejoin)
            && matches!(&self.phase, Phase::Battle { driver } if battlenet::is_refusal(&text, driver.refusal().as_deref()));
        let (how, then) = if refused { (Popup::Fail, self.phase.kind()) } else { (how, then) };
        self.enter(then, now);
        match how {
            Popup::Rejoin => {
                if let Some(run) = self.run.as_mut() {
                    if !run.refused {
                        run.refused = true;
                        run.rejoins_left = run.rejoins_left.saturating_sub(1);
                    }
                }
            }
            Popup::Fail => {
                self.fail(if text.is_empty() { format!("the game showed a {name} message") } else { text });
                if let Phase::Lobby { step, .. } = &mut self.phase {
                    if matches!(step, LobbyStep::Starting) {
                        *step = LobbyStep::Ready;
                    }
                }
            }
            Popup::Chat => {
                if let Phase::Lobby { step, deadline, .. } = &mut self.phase {
                    *step = LobbyStep::Recovering;
                    *deadline = Deadline::start(RECOVER, now);
                }
            }
            Popup::Create => {
                self.failures += 1;
                self.log_once(format!("the game refused the map {}: {text}", self.maps.chosen));
                self.choose_new_map();
            }
            Popup::List | Popup::Plain => {}
        }
        dialogs.press(button);
    }

    fn cancel_step(&mut self, dialogs: &Dialogs, seen: &Seen, now: Instant) {
        if seen.has(Screen::SignIn) {
            return;
        }
        let Some((screen, cancel)) = screen::BACK_OUT.into_iter().find(|(screen, _)| seen.has(*screen)) else {
            if let Some(run) = self.run.as_mut() {
                run.ready = true;
            }
            return;
        };
        if let Some((_, popup)) = seen.popup() {
            if let Some(button) = seen.popup_ok.filter(|_| self.front.settled(popup, SETTLE / 3, now)) {
                dialogs.press(button);
            }
            return;
        }
        let Some(dialog) = seen.addr(screen) else { return };
        if self.front.settled(dialog, SETTLE / 2, now) {
            if let Some(button) = dialogs.child(dialog, cancel) {
                dialogs.press(button);
            }
        }
    }

    fn login(&mut self, dialogs: &Dialogs, dialog: usize, now: Instant) {
        let character = self.config.character.clone();
        if character == "WAIT" {
            return;
        }
        if let Some(reason) = character_refusal(&character) {
            self.fail(reason);
            return;
        }
        let (Some(list), Some(ok)) = (dialogs.child(dialog, screen::controls::login::LIST), dialogs.child(dialog, screen::controls::login::OK))
        else {
            return;
        };
        let first = character == "FIRST";
        if dialogs.count(list) == 0 {
            if first {
                self.new_character(dialogs, dialog, now);
            }
            return;
        }
        if !first {
            match dialogs.find_entry(list, &character) {
                Some(index) => {
                    if dialogs.selected(list) != index {
                        dialogs.select_index(list, index);
                        return;
                    }
                }
                None => {
                    self.new_character(dialogs, dialog, now);
                    return;
                }
            }
        }
        if self.front.settled(dialog, SETTLE, now) {
            self.typed = None;
            dialogs.press(ok);
        }
    }

    /// A name typed once that the list still lacks was refused by the game, as one it holds already: it is not typed again.
    fn new_character(&mut self, dialogs: &Dialogs, dialog: usize, now: Instant) {
        let Some(new) = dialogs.child(dialog, screen::controls::login::NEW) else { return };
        if !self.front.settled(dialog, SETTLE, now) {
            return;
        }
        if let Some(name) = self.typed.clone() {
            self.fail(format!("the game did not create the character {name}: the login screen came back without it"));
            return;
        }
        dialogs.press(new);
    }

    /// The entry is found by its provider: the game itself takes the provider whose name is the chosen entry's text.
    fn connection(&mut self, dialogs: &Dialogs, dialog: usize, now: Instant) {
        let (Some(list), Some(ok)) =
            (dialogs.child(dialog, screen::controls::connection::LIST), dialogs.child(dialog, screen::controls::connection::OK))
        else {
            return;
        };
        let battle_net = self.config.battle_net;
        let name = dialogs.providers().into_iter().find(|(id, _)| bwrapi_layout::is_battle_net(*id) == battle_net).map(|(_, name)| name);
        let Some(wanted) = name.and_then(|name| dialogs.find_entry(list, &name)) else {
            if dialogs.count(list) > 0 {
                let kind = if battle_net { "Battle.net" } else { "local network" };
                self.fail(format!("the connection list has no {kind} entry"));
            }
            return;
        };
        if dialogs.selected(list) != wanted {
            dialogs.select_index(list, wanted);
            return;
        }
        if self.front.settled(dialog, SETTLE, now) {
            self.enter(Kind::Connecting(dialog, false), now);
            dialogs.press(ok);
        }
    }

    fn game_list(&mut self, dialogs: &Dialogs, dialog: usize, now: Instant) {
        let (Some(list), Some(ok)) =
            (dialogs.child(dialog, screen::controls::game_list::LIST), dialogs.child(dialog, screen::controls::game_list::OK))
        else {
            return;
        };
        // The game hides the OK button while it joins the chosen game; another press or choice then starts the join over.
        if !dialogs.is_visible(ok) {
            return;
        }
        let joining = self.config.game != Game::Host;
        let target = match &self.config.game {
            Game::Host => None,
            Game::First => (dialogs.count(list) > 0).then_some(0),
            Game::Named(name) => dialogs.find_game(list, name),
        };
        // The game gives a player who joins the lowest free network id below the map's player count, and at the match start
        // moves an observer holding one above them, which games of the other bit width take at different times. An observer
        // that joins once the player slots are taken gets an id above them.
        if self.config.observer && target.is_some_and(|index| !players_full(&dialogs.entry_text(list, index))) {
            return;
        }
        if joining && target.is_none() {
            // The game may still be announced.
            let Phase::Listing { wait, .. } = &mut self.phase else { return };
            if wait.due(rule::join_wait(self.instance), now) == Due::Wait {
                return;
            }
        }
        if let Some(index) = target {
            self.maps.chosen.clear();
            if dialogs.selected(list) != index {
                dialogs.select_index(list, index);
                return;
            }
            if !dialogs.is_disabled(ok) && self.front.settled(dialog, SETTLE, now) {
                self.hosting = false;
                dialogs.press(ok);
            }
        } else if self.creating() && self.front.settled(dialog, SETTLE, now) {
            if let Some(create) = dialogs.child(dialog, screen::controls::game_list::CREATE) {
                self.hosting = true;
                dialogs.press(create);
            }
        }
    }

    fn create_screen(&mut self, dialogs: &Dialogs, dialog: usize, now: Instant) {
        if self.maps.chosen.is_empty() {
            return;
        }
        let (Some(list), Some(ok)) = (dialogs.child(dialog, screen::controls::create::LIST), dialogs.child(dialog, screen::controls::create::OK))
        else {
            return;
        };
        if !self.pick_map(dialogs, dialog, list, ok, now) {
            return;
        }
        let mut stands = true;
        if self.maps.chosen_kind == FileKind::Map {
            let Some(types) = dialogs.child(dialog, screen::controls::create::GAME_TYPE).filter(|types| dialogs.count(*types) > 0) else { return };
            match self.type_entry(dialogs, types) {
                Some(index) if dialogs.selected(types) != index => {
                    dialogs.select_index(types, index);
                    return;
                }
                None if self.config.game_type.is_some() => {
                    self.fail("the create screen does not list the game type".to_owned());
                    return;
                }
                _ => {}
            }
            if let Some(extra) = dialogs.child(dialog, screen::controls::create::GAME_TYPE_EXTRA) {
                if !self.config.game_type_extra.is_empty() && dialogs.is_visible(extra) {
                    if dialogs.count(extra) == 0 {
                        return;
                    }
                    if !dialogs.entry_text(extra, dialogs.selected(extra)).eq_ignore_ascii_case(&self.config.game_type_extra) {
                        dialogs.select_text(extra, &self.config.game_type_extra);
                        return;
                    }
                }
            }
            if self.config.single_player() {
                stands = self.single_player_slots(dialogs, dialog, now);
            }
        }
        if self.config.single_player() {
            let ready = stands && !dialogs.has_acts();
            if let Some(run) = self.run.as_mut() {
                run.ready = ready;
            }
            let started = self.config.start != Start::Asked || self.run.as_ref().is_some_and(|run| run.go);
            if !(ready && started) {
                return;
            }
        }
        if self.front.settled(dialog, SETTLE * 2, now) {
            dialogs.press(ok);
        }
    }

    /// True once every slot stands as wished; a slot that does not within its time is given up.
    fn single_player_slots(&mut self, dialogs: &Dialogs, dialog: usize, now: Instant) -> bool {
        let mut wrong = None;
        for index in 0..PLAYER_SLOTS {
            let (shown, stands) = drive_slot(dialogs, dialog, index, self.seats.wish[index], self.seats.asked[index]);
            self.seats.shown[index] = shown;
            if !stands {
                wrong.get_or_insert(index);
            }
        }
        let Phase::Creating { step, deadline, .. } = &mut self.phase else { return wrong.is_none() };
        let Some(slot) = wrong else {
            self.seats.slots_shown();
            *step = CreateStep::Ready;
            *deadline = Deadline::start(rule::SINGLE_SLOTS, now);
            return true;
        };
        if *step == CreateStep::Ready {
            *step = CreateStep::Settings;
        }
        if deadline.due(rule::SINGLE_SLOTS, now) == Due::Over {
            *deadline = Deadline::start(rule::SINGLE_SLOTS, now);
            let wish = self.seats.wish[slot];
            let (kind, race) = self.seats.shown[slot];
            let race_asked = wish.race.map_or_else(|| "its race".to_owned(), |race| format!("race {race}"));
            self.give_up_slot(slot);
            self.fail(if kind == slot_type::NONE {
                format!("the map hides the boxes of slot {slot}, so it cannot be set to {:?}", wish.kind)
            } else if wish.kind != SlotKind::Closed && race == u8::MAX {
                format!("the create screen shows no race box for slot {slot}, so {race_asked} cannot be set")
            } else {
                format!("the create screen does not show slot {slot} as {:?} with {race_asked}", wish.kind)
            });
        }
        false
    }

    fn type_entry(&self, dialogs: &Dialogs, types: usize) -> Option<usize> {
        let wanted = self.config.game_type?;
        let listed: &[u32] = if self.config.single_player() { &screen::create::SINGLE_PLAYER_TYPES } else { &screen::create::NETWORK_TYPES };
        if listed.len() != dialogs.count(types) {
            return None;
        }
        listed.iter().position(|kind| *kind == wanted)
    }

    /// True once the chosen map stands selected.
    fn pick_map(&mut self, dialogs: &Dialogs, dialog: usize, list: usize, ok: usize, now: Instant) -> bool {
        let Phase::Creating { step, deadline, opened_from, .. } = &mut self.phase else { return false };
        let label = dialogs.child(dialog, screen::controls::create::MAP_LABEL).map(|label| dialogs.name(label)).unwrap_or_default();
        if self.copy.is_some() || opened_from.as_ref() == Some(&label) {
            return false;
        }
        *opened_from = None;
        match *step {
            CreateStep::Climb => {
                if label.eq_ignore_ascii_case(MAP_ROOT) {
                    *step = CreateStep::Descend(0);
                } else if dialogs.count(list) > 0 {
                    dialogs.select_index(list, 0);
                    dialogs.press(ok);
                    *opened_from = Some(label);
                }
                false
            }
            CreateStep::Descend(done) => {
                let Some(folder) = self.maps.folders.get(done) else {
                    *step = CreateStep::Pick;
                    return false;
                };
                match dialogs.find_entry(list, &format!("[{folder}]")) {
                    Some(index) => {
                        dialogs.select_index(list, index);
                        dialogs.press(ok);
                        *opened_from = Some(label);
                        *step = CreateStep::Descend(done + 1);
                    }
                    None => self.map_failed(),
                }
                false
            }
            CreateStep::Pick | CreateStep::Settings | CreateStep::Ready => match dialogs.find_entry(list, &self.maps.chosen) {
                Some(index) if dialogs.selected(list) == index => {
                    if *step == CreateStep::Pick {
                        *step = CreateStep::Settings;
                        *deadline = Deadline::start(rule::SINGLE_SLOTS, now);
                    }
                    true
                }
                Some(index) => {
                    dialogs.select_index(list, index);
                    *step = CreateStep::Pick;
                    false
                }
                None => {
                    self.map_failed();
                    false
                }
            },
        }
    }

    fn copy_failed(&mut self, reason: String) {
        self.fail(reason);
        if self.run.is_none() {
            self.failures += 1;
            self.choose_new_map();
        }
    }

    fn map_failed(&mut self) {
        if self.run.is_some() {
            let reason = format!("the game's map list does not hold {}", self.maps.chosen);
            self.fail(reason);
            return;
        }
        self.failures += 1;
        self.choose_new_map();
        self.restart_pick();
    }

    fn lobby(&mut self, dialogs: &Dialogs, memory: &InProcessMemory, layout: &Layout, dialog: usize, now: Instant) {
        let watches = self.config.observer;
        if let Phase::Lobby { step, deadline, .. } = &mut self.phase {
            if matches!(step, LobbyStep::Recovering) && deadline.due(RECOVER, now) == Due::Over {
                *step = LobbyStep::Race;
                *deadline = Deadline::now(rule::RACE, now);
            }
            if watches && matches!(step, LobbyStep::Race) {
                *step = LobbyStep::Watch;
                *deadline = Deadline::now(rule::WATCH, now);
            }
        }
        let counting_out = dialogs
            .child(dialog, screen::controls::chat::COUNTDOWN)
            .is_some_and(|countdown| dialogs.name(countdown).bytes().next().is_some_and(|digit| digit < b'2'));
        if !self.race(memory, layout, counting_out, now) {
            return;
        }
        if let Some(rows) = bwrapi_engine::lobby::rows(memory, layout) {
            for (shown, row) in self.seats.shown.iter_mut().zip(rows) {
                *shown = row;
            }
        }
        if self.lobby_slots(memory, layout, now) {
            self.lobby_start(dialogs, memory, layout, dialog, now);
        }
    }

    /// True once the race is chosen and the slots stand as asked, with no start pressed yet.
    fn lobby_slots(&mut self, memory: &InProcessMemory, layout: &Layout, now: Instant) -> bool {
        let hosting = self.hosts();
        let Phase::Lobby { step, deadline, observers_opened, .. } = &mut self.phase else { return false };
        if matches!(step, LobbyStep::Race | LobbyStep::Watch) {
            return false;
        }
        if matches!(step, LobbyStep::Starting) {
            if let Some(run) = self.run.as_mut() {
                run.ready = true;
            }
            return false;
        }
        let seats = bwrapi_engine::lobby::seats(memory, layout).unwrap_or_default();
        if hosting && self.config.opens_observers && !*observers_opened && !seats.is_empty() {
            *observers_opened = true;
            for slot in (PLAYER_SLOTS..SLOTS.min(seats.len())).filter(|slot| seats[*slot].kind == slot_type::CLOSED) {
                self.seats.ask(slot, SlotWish { kind: SlotKind::Open, race: None });
            }
        }
        let local = bwrapi_engine::lobby::local_slot(memory, layout);
        let team_game = hosting && crate::commands::lobby_team_game(memory, layout);
        let pending = slot_changes(&self.seats, hosting, &seats, local, team_game);
        let ready = pending.is_empty();
        if let Some(run) = self.run.as_mut() {
            run.ready = ready;
        }
        if ready {
            self.seats.slots_shown();
            if matches!(step, LobbyStep::Slots) {
                *step = LobbyStep::Ready;
            }
            return !matches!(step, LobbyStep::Recovering);
        }
        if !matches!(step, LobbyStep::Slots) {
            *step = LobbyStep::Slots;
            *deadline = Deadline::now(rule::HOST_SLOTS, now);
        }
        let left_alone = pending.iter().find(|(_, acts)| acts.is_empty()).map(|(slot, _)| *slot);
        let failure = match (left_alone, deadline.due(rule::HOST_SLOTS, now)) {
            (Some(slot), _) => {
                Some((slot, format!("the lobby leaves slot {slot} as it is: the local player sits in it or, in a team game, in its team")))
            }
            (None, Due::Wait) => None,
            (None, Due::Again) => {
                for act in pending.iter().flat_map(|(_, acts)| acts) {
                    self.deferred.push(match *act {
                        LobbyAct::Drop(storm) => Send::Drop(storm),
                        LobbyAct::Command(command) => Send::Command(command.to_vec()),
                    });
                }
                None
            }
            (None, Due::Over) => Some((pending[0].0, format!("the lobby did not take the request for slot {}", pending[0].0))),
        };
        if let Some((slot, reason)) = failure {
            *deadline = Deadline::now(rule::HOST_SLOTS, now);
            self.give_up_slot(slot);
            self.fail(reason);
        }
        false
    }

    fn lobby_start(&mut self, dialogs: &Dialogs, memory: &InProcessMemory, layout: &Layout, dialog: usize, now: Instant) {
        // A joined player's lobby hides the start button but leaves it enabled for a moment after joining; pressed then, it ends
        // the game for every player.
        let Some(start) = dialogs.child(dialog, screen::controls::chat::START).filter(|start| self.hosts() && dialogs.is_visible(*start)) else {
            return;
        };
        let Some(rows) = bwrapi_engine::lobby::rows(memory, layout) else { return };
        let asked = self.run.as_ref().is_some_and(|run| run.go);
        let rule = self.config.start;
        let Phase::Lobby { step, entered, slots, .. } = &mut self.phase else { return };
        let kinds: Vec<u8> = rows.iter().map(|(kind, _)| *kind).collect();
        if slots.0 != kinds || dialogs.is_disabled(start) {
            *slots = (kinds, now);
        }
        let waited = |wait_ms| {
            let now_tick = unsafe { GetTickCount() };
            wait_over(now_tick, now_tick.wrapping_sub(entered.elapsed().as_millis() as u32), wait_ms)
        };
        if !rule.due(asked, &rows, waited) || now.duration_since(slots.1) < LOBBY_SETTLE {
            return;
        }
        match start_players(&rows) {
            Ok(()) => {
                *step = LobbyStep::Starting;
                dialogs.press(start);
            }
            Err(reason) => self.fail(reason),
        }
    }
    /// True once the local player sits in an observer slot, which has no race to choose.
    fn watch(&mut self, memory: &InProcessMemory, layout: &Layout, now: Instant) -> bool {
        let network = if self.hosts() { Network::Host } else { Network::Join };
        let local = bwrapi_engine::lobby::local_slot(memory, layout);
        let Phase::Lobby { step, deadline, .. } = &mut self.phase else { return true };
        if local.is_some_and(|slot| slot >= PLAYER_SLOTS) {
            *step = LobbyStep::Slots;
            *deadline = Deadline::now(rule::HOST_SLOTS, now);
            return true;
        }
        let command = bwrapi_engine::lobby::seats(memory, layout).and_then(|seats| watch_command(network, &seats, local));
        if let Some(command) = command.filter(|_| deadline.due(rule::WATCH, now) == Due::Again) {
            self.deferred.push(Send::Command(command));
        }
        false
    }

    fn race(&mut self, memory: &InProcessMemory, layout: &Layout, counting_out: bool, now: Instant) -> bool {
        if matches!(&self.phase, Phase::Lobby { step: LobbyStep::Watch, .. }) {
            return self.watch(memory, layout, now);
        }
        let Phase::Lobby { step, deadline, .. } = &mut self.phase else { return true };
        let tick = match step {
            LobbyStep::Race => match deadline.due(rule::RACE, now) {
                Due::Wait => Tick::Idle,
                Due::Again => Tick::Try,
                Due::Over => {
                    *deadline = Deadline::start(rule::RACE, now);
                    // A map that fixes the races takes no other: the lobby does not allow the race asked.
                    match own_race_allowed(memory, layout, self.picked.own) {
                        Some(false) => Tick::Chosen,
                        _ => Tick::Failed,
                    }
                }
            },
            _ => Tick::Idle,
        };
        let chosen = match tick {
            Tick::Idle => false,
            Tick::Chosen => true,
            // A race name the game does not know leaves the lobby's race as it is.
            Tick::Try => match self.config.race.zip(self.picked.own) {
                Some((wanted, race)) => !counting_out && choose_race(memory, layout, wanted, race, &mut self.deferred),
                None => true,
            },
            Tick::Failed => {
                self.undo_slot();
                self.fail("the lobby did not take the race asked for".to_owned());
                if let Phase::Lobby { step, deadline, .. } = &mut self.phase {
                    *step = LobbyStep::Race;
                    *deadline = Deadline::now(rule::RACE, now);
                }
                return false;
            }
        };
        if chosen {
            if let Phase::Lobby { step, deadline, .. } = &mut self.phase {
                *step = LobbyStep::Slots;
                *deadline = Deadline::now(rule::HOST_SLOTS, now);
            }
        }
        true
    }
}

/// The host opens the first closed observer slot when none is open; a player moves toward an open one.
fn watch_command(network: Network, seats: &[Seat], local: Option<usize>) -> Option<Vec<u8>> {
    let local = local?;
    let observer_slots = PLAYER_SLOTS..SLOTS.min(seats.len());
    match observer_slots.clone().find(|slot| seats[*slot].kind == slot_type::OBSERVER_OPEN) {
        Some(to) => plan_move(network, seats, Some(local), local, to).ok().map(|(command, _)| command),
        None if network == Network::Host => {
            let closed = observer_slots.clone().find(|slot| seats[*slot].kind == slot_type::CLOSED)?;
            Some(vec![packet::CHANGE_SLOT, slot_id(closed), packet::SLOT_TO_OPEN])
        }
        None => None,
    }
}

/// The game starts no match without a player in a player slot, an observer's slot not counted.
fn start_players(rows: &[(u8, u8)]) -> Result<(), String> {
    match rows.iter().any(|(kind, _)| *kind == slot_type::HUMAN) {
        true => Ok(()),
        false => Err("no player sits in a player slot, and the game starts no match without one".to_owned()),
    }
}

/// A game list entry shows the game's name, a control character, its players and open player slots as `players/slots`,
/// and then its observers in parentheses.
fn players_full(entry: &str) -> bool {
    let counts = entry.split(char::is_control).nth(1).unwrap_or_default();
    let mut numbers = counts.split(|c: char| !c.is_ascii_digit()).filter(|number| !number.is_empty()).map(str::parse::<u32>);
    match (numbers.next(), numbers.next()) {
        (Some(Ok(players)), Some(Ok(slots))) => players >= slots,
        _ => true,
    }
}

/// BWAPI's `GetTickCount() > createdTimer + wait_for_time`, in unsigned 32-bit arithmetic: a negative time wraps.
fn wait_over(now: u32, created: u32, wait_ms: i32) -> bool {
    now > created.wrapping_add(wait_ms as u32)
}

/// True when the lobby already has the race, or the local player sits in an observer slot, which has none.
fn choose_race(memory: &InProcessMemory, layout: &Layout, wanted: Race, race: u32, deferred: &mut Vec<Send>) -> bool {
    if bwrapi_engine::lobby::local_slot(memory, layout).is_some_and(|slot| slot >= PLAYER_SLOTS) {
        return true;
    }
    let Some((slot, current)) = crate::lobby::local_slot(memory, layout) else { return false };
    if wanted.accepts(race, u32::from(current)) {
        return true;
    }
    deferred.push(Send::Command(vec![packet::CHANGE_RACE, slot, race as u8]));
    false
}

fn own_race_allowed(memory: &InProcessMemory, layout: &Layout, race: Option<u32>) -> Option<bool> {
    let ((slot, _), race) = crate::lobby::local_slot(memory, layout).zip(race)?;
    Some(crate::commands::lobby_race_allowed(memory, layout, slot, race as u8))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LobbyAct {
    /// The game's own removal of the player with that storm id.
    Drop(u32),
    Command([u8; 3]),
}

/// The host's slots not yet as asked, each with what the lobby's slot menus send for it: they leave the local player's
/// slot, and in a team game its team, as they are; they remove the players who sit in the slot (in a team game, a
/// computer takes the team's every slot) and then send the slot's lobby command, and a computer's race after it.
fn slot_changes(wished: &Seats, hosting: bool, seats: &[Seat], local: Option<usize>, team_game: bool) -> Vec<(usize, Vec<LobbyAct>)> {
    if !hosting {
        return Vec::new();
    }
    let team_of = |slot: usize| seats.get(slot).map(|seat| seat.team);
    let mut changes = Vec::new();
    for slot in (1..SLOTS).filter(|slot| wished.asked[*slot]) {
        let wish = wished.wish[slot];
        let (kind, race) = wished.shown[slot];
        let action = match wish.kind {
            SlotKind::Computer => (kind != slot_type::COMPUTER).then_some(packet::SLOT_TO_COMPUTER),
            SlotKind::Open => (kind != open_type(slot)).then_some(packet::SLOT_TO_OPEN),
            SlotKind::Closed => (kind != slot_type::CLOSED).then_some(packet::SLOT_TO_CLOSED),
            SlotKind::Human => None,
        };
        let race_off = wish.race.filter(|wanted| wish.kind == SlotKind::Computer && u32::from(race) != *wanted);
        if action.is_none() && race_off.is_none() {
            continue;
        }
        let together = team_game && action == Some(packet::SLOT_TO_COMPUTER);
        let local_team = together && local.and_then(team_of).is_some_and(|team| Some(team) == team_of(slot));
        let blocked = local == Some(slot) || local_team;
        let mut acts = Vec::new();
        if let (Some(action), false) = (action, blocked) {
            let leaving: Vec<usize> = if together {
                (0..seats.len()).filter(|other| seats[*other].kind == slot_type::HUMAN && Some(seats[*other].team) == team_of(slot)).collect()
            } else if kind == slot_type::HUMAN || (kind == slot_type::OBSERVER && action != packet::SLOT_TO_COMPUTER) {
                vec![slot]
            } else {
                Vec::new()
            };
            acts.extend(leaving.iter().filter_map(|seat| seats.get(*seat)).map(|seat| LobbyAct::Drop(seat.storm)));
            acts.push(LobbyAct::Command([packet::CHANGE_SLOT, slot_id(slot), action]));
        }
        if let (Some(wanted), false) = (race_off, blocked) {
            acts.push(LobbyAct::Command([packet::CHANGE_RACE, slot_id(slot), wanted as u8]));
        }
        changes.push((slot, acts));
    }
    changes
}

/// How a move shows in the lobby's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// The host's swap: the player who sat in the first slot sits in `to`.
    Swapped {
        to: usize,
        storm: u32,
    },
    /// A joined player's own move, to the slot the host gives it: an observer slot, or a player slot of `team`.
    Watching,
    Playing {
        team: u8,
    },
}

impl Moved {
    pub(crate) fn shows(self, seats: &[Seat], local: Option<usize>) -> bool {
        match self {
            Self::Swapped { to, storm } => seats.get(to).is_some_and(|seat| seat.storm == storm && seated(seat.kind)),
            Self::Watching => local.is_some_and(|slot| slot >= PLAYER_SLOTS),
            Self::Playing { team } => local.is_some_and(|slot| slot < PLAYER_SLOTS && seats.get(slot).is_some_and(|seat| seat.team == team)),
        }
    }
}

fn seated(kind: u8) -> bool {
    matches!(kind, slot_type::HUMAN | slot_type::OBSERVER)
}

/// The host swaps two slots with the game's swap command; a joined player asks the host to move it between the player
/// and the observer slots, as the lobby's observer heading does.
fn plan_move(network: Network, seats: &[Seat], local: Option<usize>, from: usize, to: usize) -> Result<(Vec<u8>, Moved), String> {
    if network == Network::SinglePlayer {
        return Err("a single player game has no observer slots and moves no player".to_owned());
    }
    let seat = |slot: usize| seats.get(slot).copied().ok_or_else(|| format!("the lobby has no slot {slot}"));
    let moving = seat(from)?;
    let to_seat = seat(to)?;
    if !seated(moving.kind) {
        return Err(format!("no player sits in slot {from}"));
    }
    if network == Network::Host {
        return Ok((vec![packet::SWAP_SLOTS, slot_id(from), slot_id(to)], Moved::Swapped { to, storm: moving.storm }));
    }
    if local != Some(from) {
        return Err("only the host moves another player".to_owned());
    }
    match (from < PLAYER_SLOTS, to < PLAYER_SLOTS) {
        (true, false) => Ok((vec![packet::WATCH, packet::ANY_TEAM, 1, slot_id(from)], Moved::Watching)),
        (false, true) => Ok((vec![packet::WATCH, to_seat.team, 0, slot_id(from)], Moved::Playing { team: to_seat.team })),
        _ => Err("a joined player moves between the player and the observer slots, to the slot the host gives it".to_owned()),
    }
}

impl Maps {
    pub(crate) fn scan(map: &str) -> Self {
        let map = map.replace('/', "\\");
        let map = map.as_str();
        let mut maps = Self { source: map.to_owned(), ..Self::default() };
        if map.is_empty() {
            return maps;
        }
        let directory = map.rfind('\\').map_or("", |position| &map[..position]);
        let components: Vec<&str> = directory.split('\\').filter(|part| !part.is_empty() && *part != ".").collect();
        let after_root = components.iter().position(|part| part.eq_ignore_ascii_case(MAP_ROOT)).map_or(0, |at| at + 1);
        maps.folders = components[after_root..].iter().map(|part| (*part).to_owned()).collect();
        for root in search_roots() {
            let found = list_files(&root.join(map));
            if !found.is_empty() {
                let folder = root.join(directory);
                if !in_game_maps(&folder) {
                    maps.folders = vec![SHARED_FOLDER.to_owned()];
                    maps.outside = Some(folder.clone());
                }
                maps.pool = found.into_iter().filter_map(|name| mapfile::kind(&folder.join(&name)).map(|kind| (name, kind))).collect();
                break;
            }
        }
        maps
    }
}

/// The game lists a map by its extension and plays a file as a map or a replay by it too, so a copy takes the one its content has.
fn listed_name(file: &str, kind: FileKind) -> String {
    let (stem, extension) = file.rsplit_once('.').unwrap_or((file, ""));
    let extension = match kind {
        FileKind::Replay => "rep",
        FileKind::Map if extension.eq_ignore_ascii_case("scm") => "scm",
        FileKind::Map => "scx",
    };
    format!("{stem}.{extension}")
}

fn in_game_maps(folder: &Path) -> bool {
    let lower = |path: &Path| path.to_string_lossy().to_lowercase().replace('/', "\\");
    let folder = lower(folder);
    search_roots().iter().any(|root| {
        let maps = format!("{}\\{}", lower(root).trim_end_matches('\\'), MAP_ROOT.to_lowercase());
        folder == maps || folder.starts_with(&format!("{maps}\\"))
    })
}

fn shared_folder() -> Option<PathBuf> {
    Some(ini::documents_directory()?.join("StarCraft").join(MAP_ROOT).join(SHARED_FOLDER))
}

/// The file a map path the game holds names: the path as given, else, for a relative path, under each folder the game
/// finds maps in.
pub(crate) fn map_file(path: &Path) -> Option<PathBuf> {
    let roots = if path.is_relative() { search_roots() } else { Vec::new() };
    std::iter::once(path.to_path_buf()).chain(roots.into_iter().map(|root| root.join(path))).find(|file| file.is_file())
}

fn search_roots() -> Vec<PathBuf> {
    let install = ini::install_directory();
    let mut roots = vec![install.clone()];
    if let Some(parent) = install.parent() {
        roots.push(parent.to_path_buf());
    }
    if let Some(documents) = ini::documents_directory() {
        roots.push(documents.join("StarCraft"));
    }
    roots
}

fn list_files(pattern: &Path) -> Vec<String> {
    let wide = bwrapi_protocol::names::wide_os(pattern.as_os_str());
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    let mut names = Vec::new();
    if handle == INVALID_HANDLE_VALUE {
        return names;
    }
    loop {
        if data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            let length = data.cFileName.iter().position(|unit| *unit == 0).unwrap_or(data.cFileName.len());
            names.push(String::from_utf16_lossy(&data.cFileName[..length]));
        }
        if unsafe { FindNextFileW(handle, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(handle) };
    names
}

/// Returns `(player type, race)` as shown and whether the slot stands as wished; a slot no one asked for stands as a
/// screen that fixes it shows it. A tick that changed a box is never final: the boxes it brings in (a computer's race)
/// appear a tick later.
fn drive_slot(dialogs: &Dialogs, dialog: usize, index: usize, wish: SlotWish, asked: bool) -> ((u8, u8), bool) {
    let usable = |combo: usize| (dialogs.is_visible(combo) && !dialogs.is_disabled(combo)).then_some(combo);
    let kind_box = |id: i16| dialogs.child(dialog, id + index as i16);
    let mut changed = false;
    if let Some(combo) = kind_box(SLOT_COMBO).filter(|_| index > 0).and_then(usable) {
        let kind = if wish.kind == SlotKind::Computer { slot_entry::COMPUTER } else { slot_entry::CLOSED };
        if dialogs.selected(combo) != kind {
            dialogs.select_index(combo, kind);
            changed = true;
        }
    }
    if let (Some(combo), Some(race), true) = (kind_box(RACE_COMBO).and_then(usable), wish.race, wish.kind != SlotKind::Closed) {
        if dialogs.entry_value(combo, dialogs.selected(combo)) != race {
            dialogs.select_value(combo, race);
            changed = true;
        }
    }
    let listed_kind = kind_box(SLOT_COMBO).filter(|combo| index > 0 && dialogs.is_visible(*combo));
    let kind = match (index, listed_kind) {
        (0, _) => slot_type::HUMAN,
        (_, Some(combo)) if dialogs.selected(combo) == slot_entry::COMPUTER => slot_type::COMPUTER,
        (_, Some(_)) => slot_type::CLOSED,
        (_, None) => slot_type::NONE,
    };
    let race = kind_box(RACE_COMBO)
        .filter(|combo| kind != slot_type::NONE && kind != slot_type::CLOSED && dialogs.is_visible(*combo))
        .map_or(u8::MAX, |combo| dialogs.entry_value(combo, dialogs.selected(combo)) as u8);
    let kind_shown = !asked || index == 0 || listed_kind.is_some() && kind == wish.kind.slot_type();
    let race_shown = !asked || wish.kind == SlotKind::Closed || wish.race.is_none_or(|wanted| u32::from(race) == wanted);
    ((kind, race), !changed && kind_shown && race_shown)
}

fn post_char(window: HWND, code: usize) {
    unsafe { PostMessageW(window, WM_CHAR, code, 0) };
}

fn post_text(window: HWND, text: &str) {
    for unit in text.encode_utf16() {
        post_char(window, usize::from(unit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_over_by_unsigned_tick_arithmetic() {
        assert!(!wait_over(1000, 1000, 30000));
        assert!(wait_over(31001, 1000, 30000));
        assert!(!wait_over(31000, 1000, 30000));
        assert!(wait_over(1000, 1000, -1));
        assert!(!wait_over(500, 1000, -1));
        assert!(!wait_over(1, 0, -1));
        assert!(!wait_over(5, u32::MAX - 10, 30000));
        assert!(wait_over(30000, u32::MAX - 10, 30000));
    }

    fn lobby_run(network: Network) -> LobbyRun {
        let lobby = Lobby {
            network,
            battle_net_entry: false,
            map: String::new(),
            game_type: 2,
            game: String::new(),
            settings: Settings::default(),
            race: race::RANDOM,
        };
        LobbyRun::new(lobby)
    }

    fn wished() -> Seats {
        Seats::new(Config::default().slots(&Picked::default()))
    }

    use LobbyAct::{Command, Drop};

    fn seats(shown: &[(u8, u8)], teams: &[u8]) -> Vec<Seat> {
        let team = |slot: usize| teams.get(slot).copied().unwrap_or(0);
        shown.iter().enumerate().map(|(slot, (kind, _))| Seat { kind: *kind, team: team(slot), storm: 10 + slot as u32 }).collect()
    }

    #[test]
    fn the_host_asks_for_each_slot_by_lobby_command_and_then_its_race() {
        let mut run = wished();
        run.shown[..8].copy_from_slice(&[
            (slot_type::HUMAN, 0),
            (slot_type::OPEN, u8::MAX),
            (slot_type::OPEN, u8::MAX),
            (slot_type::COMPUTER, 6),
            (slot_type::CLOSED, 0),
            (slot_type::COMPUTER, 0),
            (slot_type::OPEN, 0),
            (slot_type::OPEN, 0),
        ]);
        run.wish[1] = SlotWish { kind: SlotKind::Computer, race: Some(race::ZERG) };
        run.wish[2] = SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) };
        run.wish[3] = SlotWish { kind: SlotKind::Computer, race: Some(race::PROTOSS) };
        run.wish[4] = SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) };
        run.wish[5] = SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) };
        run.wish[6] = SlotWish { kind: SlotKind::Computer, race: Some(race::TERRAN) };
        run.asked[1..=5].fill(true);
        let table = seats(&run.shown, &[0; 8]);
        assert_eq!(
            slot_changes(&run, true, &table, Some(0), false),
            [
                (1, vec![Command([packet::CHANGE_SLOT, 1, 0]), Command([packet::CHANGE_RACE, 1, 0])]),
                (2, vec![Command([packet::CHANGE_SLOT, 2, 2])]),
                (3, vec![Command([packet::CHANGE_RACE, 3, 2])]),
                (4, vec![Command([packet::CHANGE_SLOT, 4, 1])]),
                (5, vec![Command([packet::CHANGE_SLOT, 5, 1])]),
            ]
        );
        run.shown[1] = (slot_type::COMPUTER, 0);
        run.shown[2] = (slot_type::CLOSED, 0);
        run.shown[3] = (slot_type::COMPUTER, 2);
        run.shown[4] = (slot_type::OPEN, 0);
        run.shown[5] = (slot_type::OPEN, 0);
        assert!(slot_changes(&run, true, &table, Some(0), false).is_empty());
    }

    #[test]
    fn a_player_in_the_slot_is_removed_before_the_slot_changes() {
        let mut run = wished();
        run.shown[0] = (slot_type::HUMAN, 0);
        for slot in 1..4 {
            run.shown[slot] = (slot_type::HUMAN, 1);
            run.asked[slot] = true;
        }
        run.wish[1] = SlotWish { kind: SlotKind::Computer, race: Some(race::TERRAN) };
        run.wish[2] = SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) };
        run.wish[3] = SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) };
        let table = seats(&run.shown, &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(
            slot_changes(&run, true, &table, Some(0), false),
            [
                (1, vec![Drop(11), Command([packet::CHANGE_SLOT, 1, 0])]),
                (2, vec![Drop(12), Command([packet::CHANGE_SLOT, 2, 1])]),
                (3, vec![Drop(13), Command([packet::CHANGE_SLOT, 3, 2])]),
            ]
        );
    }

    #[test]
    fn a_team_game_computer_removes_the_team_and_leaves_the_local_team_alone() {
        let mut run = wished();
        run.shown[..8].copy_from_slice(&[
            (slot_type::HUMAN, 0),
            (slot_type::OPEN, 0),
            (slot_type::HUMAN, 0),
            (slot_type::HUMAN, 0),
            (slot_type::OPEN, 0),
            (slot_type::OPEN, 0),
            (slot_type::OPEN, 0),
            (slot_type::OPEN, 0),
        ]);
        let table = seats(&run.shown, &[0, 0, 1, 1, 1, 2, 2, 2]);
        run.wish[1] = SlotWish { kind: SlotKind::Computer, race: Some(race::RANDOM) };
        run.wish[4] = SlotWish { kind: SlotKind::Computer, race: Some(race::RANDOM) };
        run.asked[1] = true;
        run.asked[4] = true;
        assert_eq!(
            slot_changes(&run, true, &table, Some(0), true),
            [(1, vec![]), (4, vec![Drop(12), Drop(13), Command([packet::CHANGE_SLOT, 4, 0]), Command([packet::CHANGE_RACE, 4, 6])])]
        );
    }

    #[test]
    fn the_local_players_slot_is_left_as_it_is() {
        let mut run = wished();
        run.shown[2] = (slot_type::HUMAN, 0);
        run.wish[2] = SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) };
        run.asked[2] = true;
        let table = seats(&run.shown, &[0; 8]);
        assert_eq!(slot_changes(&run, true, &table, Some(2), false), [(2, vec![])]);
    }

    #[test]
    fn only_the_host_sends_slot_commands() {
        let mut run = wished();
        run.asked[1] = true;
        assert!(slot_changes(&run, false, &[], None, false).is_empty());
    }

    #[test]
    fn a_single_player_game_takes_no_open_slot() {
        let mut menu = Menu::new(1, Some(1));
        menu.run = Some(lobby_run(Network::SinglePlayer));
        assert!(menu.set_slot(1, SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) }, Some(0)).is_err());
        menu.run = Some(lobby_run(Network::Host));
        assert!(menu.set_slot(1, SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) }, Some(0)).is_ok());
    }

    #[test]
    fn the_host_opens_and_closes_an_observer_slot_by_its_number_and_removes_the_observer_in_it() {
        let mut run = wished();
        run.shown[0] = (slot_type::HUMAN, 0);
        run.shown[8..].copy_from_slice(&[
            (slot_type::CLOSED, 0),
            (slot_type::OBSERVER_OPEN, 0),
            (slot_type::OBSERVER, 0),
            (slot_type::OBSERVER_OPEN, 0),
        ]);
        run.wish[8] = SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) };
        run.wish[9] = SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) };
        run.wish[10] = SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) };
        run.wish[11] = SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) };
        run.asked[8..].fill(true);
        let table = seats(&run.shown, &[]);
        assert_eq!(
            slot_changes(&run, true, &table, Some(0), true),
            [
                (8, vec![Command([packet::CHANGE_SLOT, 0x80, 1])]),
                (9, vec![Command([packet::CHANGE_SLOT, 0x81, 2])]),
                (10, vec![Drop(20), Command([packet::CHANGE_SLOT, 0x82, 2])]),
            ]
        );
        assert_eq!(
            slot_changes(&run, true, &table, Some(10), true),
            [(8, vec![Command([packet::CHANGE_SLOT, 0x80, 1])]), (9, vec![Command([packet::CHANGE_SLOT, 0x81, 2])]), (10, vec![])]
        );
    }

    #[test]
    fn an_observer_slot_takes_no_computer_and_a_single_player_game_has_none() {
        let mut menu = Menu::new(1, Some(1));
        menu.run = Some(lobby_run(Network::Host));
        assert!(menu.set_slot(8, SlotWish { kind: SlotKind::Computer, race: Some(race::RANDOM) }, Some(0)).is_err());
        assert!(menu.set_slot(11, SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) }, Some(0)).is_ok());
        menu.run = Some(lobby_run(Network::SinglePlayer));
        assert!(menu.set_slot(8, SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) }, Some(0)).is_err());
        menu.run = Some(lobby_run(Network::Join));
        assert!(menu.set_slot(8, SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) }, Some(0)).is_err());
    }

    #[test]
    fn a_slot_request_that_showed_is_not_sent_again_to_the_player_who_then_sits_there() {
        let mut menu = Menu::new(1, Some(1));
        menu.run = Some(lobby_run(Network::Host));
        menu.set_slot(1, SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) }, Some(0)).unwrap();
        menu.set_slot(8, SlotWish { kind: SlotKind::Open, race: Some(race::RANDOM) }, Some(0)).unwrap();
        let run = &mut menu.seats;
        run.shown[0] = (slot_type::HUMAN, 0);
        run.shown[1] = (slot_type::OPEN, 0);
        run.shown[8] = (slot_type::OBSERVER_OPEN, 0);
        assert!(slot_changes(run, true, &seats(&run.shown, &[]), Some(0), false).is_empty());
        run.slots_shown();
        run.shown[1] = (slot_type::HUMAN, 1);
        run.shown[8] = (slot_type::OBSERVER, 0);
        menu.set_slot(2, SlotWish { kind: SlotKind::Computer, race: Some(race::ZERG) }, Some(0)).unwrap();
        let run = &menu.seats;
        assert_eq!(
            slot_changes(run, true, &seats(&run.shown, &[]), Some(0), false),
            [(2, vec![Command([packet::CHANGE_SLOT, 2, 0]), Command([packet::CHANGE_RACE, 2, 0])])]
        );
    }

    #[test]
    fn a_player_who_moved_chooses_the_race_of_the_slot_it_sits_in_now() {
        let human = |race| SlotWish { kind: SlotKind::Human, race: Some(race) };
        let mut menu = Menu::new(1, Some(1));
        menu.run = Some(lobby_run(Network::Join));
        assert!(menu.set_slot(3, human(race::ZERG), Some(3)).is_ok());
        assert_eq!(menu.picked.own, Some(race::ZERG));
        assert!(menu.set_slot(0, human(race::TERRAN), Some(3)).is_err());
        assert!(menu.set_slot(2, SlotWish { kind: SlotKind::Closed, race: Some(race::RANDOM) }, Some(3)).is_err());
        assert!(menu.set_slot(3, human(race::TERRAN), None).is_err());
        menu.undo_slot();
        assert_eq!(menu.picked.own, None);
        menu.run = Some(lobby_run(Network::Host));
        assert!(menu.set_slot(5, human(race::PROTOSS), Some(5)).is_ok());
        assert!(menu.set_slot(0, human(race::PROTOSS), Some(5)).is_err());
        assert!(menu.set_slot(0, SlotWish { kind: SlotKind::Computer, race: Some(race::PROTOSS) }, Some(5)).is_ok());
        assert!(menu.set_slot(9, human(race::PROTOSS), Some(9)).is_err());
        menu.run = Some(lobby_run(Network::SinglePlayer));
        assert!(menu.set_slot(0, human(race::TERRAN), None).is_ok());
    }

    #[test]
    fn a_lobby_whose_players_all_watch_cannot_start_and_a_request_for_its_start_fails() {
        let mut rows = [(slot_type::CLOSED, 0); SLOTS];
        rows[1] = (slot_type::COMPUTER, 0);
        rows[2] = (slot_type::OPEN, 0);
        rows[8] = (slot_type::OBSERVER, 0);
        rows[9] = (slot_type::OBSERVER_OPEN, 0);
        let refused = start_players(&rows).unwrap_err();
        rows[3] = (slot_type::HUMAN, 0);
        assert_eq!(start_players(&rows), Ok(()));
        let mut run = lobby_run(Network::Host);
        run.fail(refused.clone());
        run.fail("later".to_owned());
        assert_eq!(run.progress(), Progress::Failed(refused));
    }

    fn lobby_rows(players: &[u8], observers: &[u8]) -> Vec<(u8, u8)> {
        let mut rows = vec![(slot_type::NONE, 0); SLOTS];
        for (row, kind) in rows.iter_mut().zip(players) {
            row.0 = *kind;
        }
        for (row, kind) in rows[PLAYER_SLOTS..].iter_mut().zip(observers) {
            row.0 = *kind;
        }
        rows
    }

    #[test]
    fn the_settings_start_counts_the_observers_and_waits_for_them_while_an_observer_slot_is_open() {
        use slot_type::{HUMAN, OBSERVER, OBSERVER_OPEN, OPEN};
        let rule = |min, max| Start::Players { min, max, wait_ms: 30000 };
        let due = |rule: Start, rows: &[(u8, u8)], waited: bool| rule.due(false, rows, |_| waited);
        let full = lobby_rows(&[HUMAN, HUMAN], &[OBSERVER_OPEN; 4]);
        assert!(due(rule(2, 8), &full, false));
        assert!(!due(rule(3, 8), &full, true));
        let watched = lobby_rows(&[HUMAN, HUMAN], &[OBSERVER, OBSERVER_OPEN, OBSERVER_OPEN, OBSERVER_OPEN]);
        assert!(due(rule(3, 8), &watched, false));
        assert!(!due(rule(4, 8), &watched, true));
        let open = lobby_rows(&[HUMAN, HUMAN, OPEN, OPEN], &[OBSERVER, OBSERVER_OPEN]);
        assert!(!due(rule(3, 8), &open, false));
        assert!(due(rule(3, 8), &open, true));
        assert!(due(rule(3, 3), &open, false));
        assert!(!due(rule(4, 8), &open, true));
        let closed = lobby_rows(&[HUMAN, OPEN], &[]);
        assert!(!due(rule(2, 8), &closed, true));
        assert!(due(rule(1, 8), &closed, true));
        assert!(Start::Asked.due(true, &[], |_| false) && !Start::Asked.due(false, &full, |_| true));
    }

    #[test]
    fn a_game_list_entry_is_full_once_its_players_take_its_open_player_slots() {
        assert!(!players_full("bwrapi\u{12}1/2"));
        assert!(!players_full("bwrapi\u{12}1/2 (0/1)"));
        assert!(players_full("bwrapi\u{12}2/2 (0/1)"));
        assert!(players_full("bwrapi\u{12}2/2 (1/1)"));
        assert!(!players_full("4p 8/8\u{12}3/4"));
        assert!(players_full("bwrapi"));
    }

    #[test]
    fn the_settings_seat_their_computers_and_close_the_rest_and_a_slot_no_one_asked_for_takes_what_the_screen_shows() {
        let config = Config { enemy_count: 2, ..Config::default() };
        let picked = Picked { own: None, enemy: [None, Some(race::ZERG), None, None, None, None, None, None] };
        let slots = config.slots(&picked);
        assert_eq!(slots[0], SlotWish { kind: SlotKind::Human, race: None });
        assert_eq!(slots[1], SlotWish { kind: SlotKind::Computer, race: Some(race::ZERG) });
        assert_eq!(slots[2], SlotWish { kind: SlotKind::Computer, race: None });
        assert!(slots[3..].iter().all(|slot| *slot == SlotWish { kind: SlotKind::Closed, race: None }));
        let mut menu = Menu::new(1, Some(1));
        menu.seats = Seats::new(slots);
        menu.seats.shown[2] = (slot_type::CLOSED, u8::MAX);
        menu.give_up_slot(2);
        assert_eq!(menu.seats.wish[2], SlotWish { kind: SlotKind::Closed, race: None });
        menu.run = Some(lobby_run(Network::SinglePlayer));
        menu.set_slot(3, SlotWish { kind: SlotKind::Computer, race: Some(race::TERRAN) }, None).unwrap();
        menu.give_up_slot(3);
        assert_eq!((menu.seats.wish[3].kind, menu.seats.asked[3]), (SlotKind::Closed, false));
    }

    fn seat(kind: u8, team: u8, storm: u32) -> Seat {
        Seat { kind, team, storm }
    }

    #[test]
    fn the_host_swaps_two_slots_and_the_move_shows_once_the_player_sits_in_the_other() {
        let mut table = vec![seat(slot_type::OPEN, 0, 0); SLOTS];
        table[0] = seat(slot_type::HUMAN, 0, 0);
        table[3] = seat(slot_type::HUMAN, 1, 7);
        table[9] = seat(slot_type::OBSERVER_OPEN, 0, 0);
        let (command, moved) = plan_move(Network::Host, &table, Some(0), 3, 9).unwrap();
        assert_eq!((command, moved), (vec![packet::SWAP_SLOTS, 3, 0x81], Moved::Swapped { to: 9, storm: 7 }));
        assert!(!moved.shows(&table, Some(0)));
        table.swap(3, 9);
        table[9].kind = slot_type::OBSERVER;
        assert!(moved.shows(&table, Some(0)));
        assert_eq!(plan_move(Network::Host, &table, Some(0), 0, 8).unwrap().0, [packet::SWAP_SLOTS, 0, 0x80]);
        assert!(plan_move(Network::Host, &table, Some(0), 3, 8).is_err());
        assert!(plan_move(Network::SinglePlayer, &table, Some(0), 0, 8).is_err());
    }

    #[test]
    fn the_host_opens_an_observer_slot_before_it_moves_there() {
        let mut table = vec![seat(slot_type::OPEN, 0, 0); SLOTS];
        table[0] = seat(slot_type::HUMAN, 0, 1);
        table[8..].fill(seat(slot_type::CLOSED, 0, 0));
        assert_eq!(watch_command(Network::Host, &table, Some(0)), Some(vec![packet::CHANGE_SLOT, 0x80, 1]));
        table[8] = seat(slot_type::OBSERVER_OPEN, 0, 0);
        assert_eq!(watch_command(Network::Host, &table, Some(0)), Some(vec![packet::SWAP_SLOTS, 0, 0x80]));
        assert_eq!(watch_command(Network::Host, &table, None), None);
    }

    #[test]
    fn a_joined_player_waits_for_an_open_observer_slot_and_then_asks_to_watch() {
        let mut table = vec![seat(slot_type::OPEN, 0, 0); SLOTS];
        table[2] = seat(slot_type::HUMAN, 1, 5);
        table[8..].fill(seat(slot_type::CLOSED, 0, 0));
        assert_eq!(watch_command(Network::Join, &table, Some(2)), None);
        table[10] = seat(slot_type::OBSERVER_OPEN, 0, 0);
        assert_eq!(watch_command(Network::Join, &table, Some(2)), Some(vec![packet::WATCH, packet::ANY_TEAM, 1, 2]));
    }

    #[test]
    fn a_joined_player_asks_to_watch_or_to_play_for_a_team_and_moves_only_itself() {
        let mut table = vec![seat(slot_type::OPEN, 0, 0); SLOTS];
        table[2] = seat(slot_type::HUMAN, 1, 5);
        table[5] = seat(slot_type::OPEN, 2, 0);
        table[4] = seat(slot_type::HUMAN, 0, 6);
        let (command, moved) = plan_move(Network::Join, &table, Some(2), 2, 10).unwrap();
        assert_eq!((command, moved), (vec![packet::WATCH, packet::ANY_TEAM, 1, 2], Moved::Watching));
        assert!(!moved.shows(&table, Some(2)));
        assert!(moved.shows(&table, Some(8)));
        assert!(plan_move(Network::Join, &table, Some(2), 4, 10).is_err());
        assert!(plan_move(Network::Join, &table, Some(2), 2, 3).is_err());
        table[9] = seat(slot_type::OBSERVER, 0, 5);
        let (command, moved) = plan_move(Network::Join, &table, Some(9), 9, 5).unwrap();
        assert_eq!((command, moved), (vec![packet::WATCH, 2, 0, 0x81], Moved::Playing { team: 2 }));
        assert!(!moved.shows(&table, Some(4)));
        assert!(moved.shows(&table, Some(5)));
        assert!(plan_move(Network::Join, &table, Some(9), 9, 10).is_err());
    }

    #[test]
    fn a_character_name_has_only_what_the_game_keeps() {
        for name in ["FIRST", "", "bwapi", "a b_c.d", "Name(1)@[x]`{y}~!#$%',"] {
            assert_eq!(character_refusal(name), None, "{name}");
        }
        for name in ["a-b", "a&b", "a+b", "a^b", "한글", "naïve"] {
            assert!(character_refusal(name).is_some_and(|reason| reason.contains("character_name")), "{name}");
        }
    }

    #[test]
    fn a_name_keeps_at_most_the_bytes_of_the_limit_and_whole_characters() {
        assert_eq!(prefix("가나다라마바사아자".to_owned(), CHARACTER_BYTES), "가나다라마바사아");
        assert_eq!(prefix("abcdefghijklmnopqrstuvwxyz".to_owned(), CHARACTER_BYTES), "abcdefghijklmnopqrstuvwx");
        assert_eq!(prefix("a가나다라마바사아".to_owned(), CHARACTER_BYTES), "a가나다라마바사");
    }

    fn pool_of(count: usize) -> Maps {
        let pool = (0..count).map(|at| (format!("m{at}.scx"), FileKind::Map)).collect();
        Maps { source: "maps\\*.scx".to_owned(), pool, ..Maps::default() }
    }

    fn config_of(iteration: MapOrder) -> Config {
        Config { map: "maps\\*.scx".to_owned(), iteration: Some(iteration), ..Config::default() }
    }

    fn chosen_after_each_end(menu: &mut Menu, matches: usize) -> Vec<String> {
        (0..matches)
            .map(|_| {
                menu.choose_new_map();
                menu.maps.chosen.clone()
            })
            .collect()
    }

    #[test]
    fn the_first_map_is_drawn_once_when_the_settings_are_first_read() {
        let mut menu = Menu::new(1, Some(77));
        menu.reload(config_of(MapOrder::Sequence), Some(pool_of(3)));
        assert_eq!(menu.maps.chosen, "m0.scx");
        assert_eq!(chosen_after_each_end(&mut menu, 4), ["m1.scx", "m2.scx", "m0.scx", "m1.scx"]);
    }

    #[test]
    fn an_unchanged_setting_draws_nothing_and_a_changed_one_draws_once() {
        let mut menu = Menu::new(1, Some(77));
        menu.reload(config_of(MapOrder::Sequence), Some(pool_of(3)));
        menu.reload(config_of(MapOrder::Sequence), Some(pool_of(3)));
        assert_eq!(menu.maps.chosen, "m0.scx");
        menu.reload(config_of(MapOrder::Random), None);
        let mut engine = Mt19937::new(77);
        assert_eq!(menu.maps.chosen, format!("m{}.scx", engine.sample_one(3)));
    }

    #[test]
    fn random_draws_one_sample_per_pick_from_the_seeded_engine() {
        let mut menu = Menu::new(1, Some(5489));
        menu.reload(config_of(MapOrder::Random), Some(pool_of(7)));
        let mut engine = Mt19937::new(5489);
        let expected: Vec<String> = (0..4).map(|_| format!("m{}.scx", engine.sample_one(7))).collect();
        let mut drawn = vec![menu.maps.chosen.clone()];
        drawn.extend(chosen_after_each_end(&mut menu, 3));
        assert_eq!(drawn, expected);
    }

    #[test]
    fn an_empty_pool_draws_nothing_and_a_pool_of_one_always_gives_it() {
        let mut menu = Menu::new(1, Some(5489));
        menu.reload(config_of(MapOrder::Random), Some(pool_of(0)));
        assert!(menu.maps.chosen.is_empty());
        menu.reload(config_of(MapOrder::Random), Some(Maps { source: "other".to_owned(), ..pool_of(1) }));
        assert_eq!(chosen_after_each_end(&mut menu, 3), ["m0.scx"; 3]);
    }
}
