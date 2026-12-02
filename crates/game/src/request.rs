//! A request ends only once its effect shows in the game.
//! A message the game puts up while a request runs is copied into the request's failure and closed.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bwrapi_engine::stage::{self, stage_flag};
use bwrapi_engine::tables::source;
use bwrapi_engine::Engine;
use bwrapi_layout::Layout;
use bwrapi_memory::InProcessMemory;

use crate::automenu::{self, Lobby, Maps, Moved, Network, Progress, SlotKind, SlotWish};
use crate::battlenet::Settings;
use crate::dialog::{Act, Dialogs};
use crate::elapsed_ms;
use crate::ini;
use crate::mailbox::{self, kind, lobby_state, network, state, Request, RequestsBlock};

const STEP_MS: u64 = 40;

struct Running {
    id: u64,
    request: Request,
    begun: bool,
    since: Option<Instant>,
    checked: Instant,
    saved_before: Option<SystemTime>,
    probe: Option<std::thread::JoinHandle<Option<SystemTime>>>,
    scan: Option<std::thread::JoinHandle<Maps>>,
    write: Option<std::thread::JoinHandle<Result<(), String>>>,
    moved: Option<Moved>,
    setup: Option<crate::direct::Setup>,
}

const MAP_WAIT: Duration = Duration::from_secs(4);
/// A move is sent once, since a swap sent again would swap back; it waits as long as the host's slot changes do.
const MOVE_WAIT: Duration = Duration::from_secs(10);
const OWNER_CHECK_MS: u64 = 500;
/// How often a release that waits for a match's end looks at the game.
const RELEASE_WATCH_MS: u64 = 250;

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
/// Whether a request is running, readable without its lock.
static BUSY: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicU64 = AtomicU64::new(0);
static OWNER_CHECKED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn due(block: &RequestsBlock) -> bool {
    let release = crate::direct::release_phase();
    let busy =
        block.has_posted() || block.lobby_state.load(Relaxed) != lobby_state::NONE || BUSY.load(Relaxed) || release == crate::direct::phase::ACTIVE;
    if !busy && release != crate::direct::phase::WAITING {
        return false;
    }
    let now = elapsed_ms();
    let wait = if busy { STEP_MS } else { RELEASE_WATCH_MS };
    if now.saturating_sub(ASKED.load(Relaxed)) < wait {
        return false;
    }
    ASKED.store(now, Relaxed);
    true
}

pub(crate) fn step(block: &RequestsBlock, memory: &InProcessMemory, layout: &Layout, engine: &Mutex<Engine>, current: Option<stage::Stage>) {
    if !block.has_posted()
        && !BUSY.load(Relaxed)
        && block.lobby_state.load(Relaxed) == lobby_state::NONE
        && crate::direct::release_phase() == crate::direct::phase::NONE
    {
        return;
    }
    // The menu step's presses run the game's code, which can handle the next window message inside it and come back here:
    // that step is left for the one that is already running.
    let Some(mut running) = crate::try_lock(&RUNNING) else { return };
    // A release holds the menus until they stand as a request needs them: the request stays posted meanwhile.
    let posted = if crate::direct::release_phase() == crate::direct::phase::ACTIVE { None } else { block.take() };
    if let Some((id, request)) = posted {
        if let Some(old) = running.take() {
            block.finish(old.id, state::FAILED, "cancelled");
        }
        *running = Some(Running {
            id,
            request,
            begun: false,
            since: None,
            checked: Instant::now(),
            saved_before: None,
            write: None,
            probe: None,
            scan: None,
            moved: None,
            setup: None,
        });
    }
    if automenu::lobby_progress().is_some() && elapsed_ms().saturating_sub(OWNER_CHECKED.load(Relaxed)) >= OWNER_CHECK_MS {
        OWNER_CHECKED.store(elapsed_ms(), Relaxed);
        if block.lobby_owner_gone(bwrapi_protocol::owner::gone) {
            automenu::end_lobby();
        }
    }
    let outside_match = current.is_some_and(|s| s.stage != stage::kind::MATCH && s.stage != stage::kind::LOADING);
    let cancelling = running.as_ref().is_some_and(|running| running.request.kind == kind::CANCEL);
    if !cancelling && automenu::watch_lobby(memory, layout, outside_match) {
        if let Some(old) = running.take() {
            block.finish(old.id, state::FAILED, "the lobby was left");
        }
    }
    let mut acts = Vec::new();
    let mut ended = None;
    let releasing = crate::direct::release(current, memory, layout, &mut acts);
    if releasing {
        // The release drives the menus; no request takes a step meanwhile.
    } else if running.is_none() {
        if current.is_some_and(|s| s.stage == stage::kind::MATCH) && automenu::lobby_progress().is_some() {
            automenu::end_lobby();
        }
    } else if running.as_ref().is_some_and(|running| matches!(running.request.kind, kind::PRESS | kind::SELECT)) {
        let finished = running.take().expect("a running request");
        ended = Some((finished.id, menu_act(&finished.request, memory, layout).map(|planned| acts = planned)));
    } else if let Some(outcome) = drive(running.as_mut().expect("a running request"), current, engine, memory, layout, &mut acts) {
        ended = Some((running.take().map_or(0, |running| running.id), outcome));
    }
    // A reader that sees the outcome sees the lobby it left.
    if let Some(view) = automenu::lobby_view() {
        block.set_slots(&view);
    }
    block.set_lobby_state(match automenu::lobby_progress() {
        None => lobby_state::NONE,
        Some((_, true)) => lobby_state::STARTING,
        Some((Progress::Ready, false)) => lobby_state::READY,
        Some(_) => lobby_state::SETTING_UP,
    });
    match ended {
        Some((id, Ok(()))) => block.finish(id, state::OK, ""),
        Some((id, Err(reason))) => block.finish(id, state::FAILED, &reason),
        None => {}
    }
    automenu::set_driving(running.is_some() || releasing);
    BUSY.store(running.is_some(), Relaxed);
    // An event can open a screen whose own message loop runs inside it; the request is ended and the lock released first.
    drop(running);
    Dialogs::new(memory, layout).perform(&acts);
}

/// `None` while the request goes on, else how it ended.
type Step = Option<Result<(), String>>;

/// What the game reports about where it is.
#[derive(Clone, Copy)]
struct At {
    in_menus: bool,
    images: bool,
    in_match: bool,
    loading: bool,
}

impl At {
    fn of(current: Option<stage::Stage>) -> Self {
        Self {
            in_menus: current.is_some_and(|s| s.stage == stage::kind::MENU),
            images: current.is_some_and(|s| s.flags & stage_flag::IMAGES_READY != 0),
            in_match: current.is_some_and(|s| s.stage == stage::kind::MATCH),
            loading: current.is_some_and(|s| s.stage == stage::kind::LOADING),
        }
    }

    fn began(self) -> bool {
        self.in_match || self.loading
    }
}

fn drive(
    running: &mut Running,
    current: Option<stage::Stage>,
    engine: &Mutex<Engine>,
    memory: &InProcessMemory,
    layout: &Layout,
    acts: &mut Vec<Act>,
) -> Step {
    let at = At::of(current);
    match running.request.kind {
        kind::CREATE => create(running, current, at),
        kind::SET_SLOT => set_slot(running, at, memory, layout),
        kind::MOVE => move_player(running, at, memory, layout),
        kind::START => start(running, at, engine),
        kind::CANCEL => cancel(running, at),
        kind::READ_FILE => read_file(running, memory, layout),
        kind::CONFIG => {
            crate::bwapi::apply(memory, layout);
            Some(Ok(()))
        }
        kind::SAVE => save(running, current, memory, layout),
        kind::MATCH => crate::direct::drive(&mut running.setup, &running.request, current, memory, layout, acts),
        other => Some(Err(format!("unknown request kind {other}"))),
    }
}

fn create(running: &mut Running, current: Option<stage::Stage>, at: At) -> Step {
    if !running.begun {
        // No request is taken before the game is ready.
        let starting = current.is_none_or(|s| s.stage == stage::kind::STARTUP) || (at.in_menus && !at.images);
        if starting {
            return None;
        }
        if at.began() {
            return Some(Err("a match is running".to_owned()));
        }
        let lobby = lobby_of(&running.request);
        let scan = running.scan.get_or_insert_with(|| {
            let map = lobby.map.clone();
            std::thread::spawn(move || Maps::scan(&map))
        });
        if !scan.is_finished() {
            return None;
        }
        let Ok(scanned) = running.scan.take()?.join() else {
            return Some(Err("the map folders could not be searched".to_owned()));
        };
        if let Err(reason) = automenu::begin_lobby(lobby, scanned) {
            return Some(Err(reason));
        }
        running.begun = true;
        return None;
    }
    if at.began() {
        automenu::end_lobby();
        return Some(Err("a match began before the lobby was ready".to_owned()));
    }
    match automenu::lobby_progress() {
        Some((Progress::Ready, _)) => Some(Ok(())),
        Some((Progress::Failed(reason), _)) => {
            automenu::end_lobby();
            Some(Err(reason))
        }
        Some((Progress::Working, _)) => None,
        None => Some(Err("the lobby was closed".to_owned())),
    }
}

fn set_slot(running: &mut Running, at: At, memory: &InProcessMemory, layout: &Layout) -> Step {
    if !running.begun {
        if automenu::lobby_progress().is_none() {
            return Some(Err("no lobby is open".to_owned()));
        }
        let (slot, wish) = wish_of(&running.request);
        if let Err(reason) = automenu::set_slot(memory, layout, slot, wish) {
            return Some(Err(reason));
        }
        running.begun = true;
        return None;
    }
    if at.began() {
        automenu::end_lobby();
        return Some(Err("a match began before the slot changed".to_owned()));
    }
    match automenu::lobby_progress() {
        Some((Progress::Ready, _)) => Some(Ok(())),
        Some((Progress::Failed(reason), _)) => {
            automenu::clear_lobby_failure();
            Some(Err(reason))
        }
        Some((Progress::Working, _)) => None,
        None => Some(Err("the lobby was closed".to_owned())),
    }
}

fn move_player(running: &mut Running, at: At, memory: &InProcessMemory, layout: &Layout) -> Step {
    let (from, to) = (running.request.slot as usize, running.request.index as usize);
    let Some(moved) = running.moved else {
        if automenu::lobby_progress().is_none() {
            return Some(Err("no lobby is open".to_owned()));
        }
        match automenu::move_player(memory, layout, from, to) {
            Ok(moved) => running.moved = Some(moved),
            Err(reason) => return Some(Err(reason)),
        }
        running.since = Some(Instant::now());
        return None;
    };
    if at.began() {
        automenu::end_lobby();
        return Some(Err("a match began before the player moved".to_owned()));
    }
    if automenu::lobby_progress().is_none() {
        return Some(Err("the lobby was closed".to_owned()));
    }
    let seats = bwrapi_engine::lobby::seats(memory, layout).unwrap_or_default();
    if moved.shows(&seats, bwrapi_engine::lobby::local_slot(memory, layout)) {
        return Some(Ok(()));
    }
    running
        .since
        .is_some_and(|since| since.elapsed() > MOVE_WAIT)
        .then(|| Err(format!("the lobby did not move the player of slot {from} to slot {to}")))
}

fn start(running: &mut Running, at: At, engine: &Mutex<Engine>) -> Step {
    if !running.begun {
        if automenu::lobby_progress().is_none() {
            return Some(Err("no lobby is open".to_owned()));
        }
        if let Err(reason) = automenu::start_lobby() {
            return Some(Err(reason));
        }
        running.begun = true;
        return None;
    }
    if at.in_match {
        let since = *running.since.get_or_insert_with(Instant::now);
        return match played_map_is_requested(engine) {
            None if since.elapsed() > MAP_WAIT => {
                automenu::end_lobby();
                Some(Err("the map of the running match could not be read".to_owned()))
            }
            None => None,
            Some(true) => {
                automenu::end_lobby();
                Some(Ok(()))
            }
            Some(false) => {
                automenu::end_lobby();
                Some(Err("the match began on another map than the lobby's".to_owned()))
            }
        };
    }
    match automenu::lobby_progress() {
        Some((Progress::Failed(reason), _)) => {
            automenu::clear_lobby_failure();
            Some(Err(reason))
        }
        Some(_) => None,
        None => Some(Err("the lobby was closed".to_owned())),
    }
}

fn cancel(running: &mut Running, at: At) -> Step {
    if at.began() {
        if running.begun {
            automenu::stop_cancelling();
        }
        return Some(Err(if at.in_match { "a match is running" } else { "a match is starting" }.to_owned()));
    }
    if !running.begun {
        automenu::cancel_lobby();
        running.begun = true;
        return None;
    }
    match automenu::lobby_progress() {
        Some((Progress::Ready, _)) | None => {
            automenu::end_lobby();
            Some(Ok(()))
        }
        Some(_) => None,
    }
}

fn menu_act(request: &Request, memory: &InProcessMemory, layout: &Layout) -> Result<Vec<Act>, String> {
    let screen = mailbox::text_of(&request.game);
    let id = request.slot as i32;
    let dialogs = Dialogs::recording(memory, layout);
    let dialog = dialogs.find(&screen).ok_or_else(|| format!("the screen {screen} is not open"))?;
    let control =
        i16::try_from(id).ok().and_then(|id| dialogs.child(dialog, id)).ok_or_else(|| format!("the screen {screen} has no control {id}"))?;
    if dialogs.handler(control).is_none() {
        return Err(format!("control {id} of {screen} takes no event"));
    }
    if request.kind == kind::PRESS {
        if !dialogs.is_pressable(control) {
            return Err(format!("control {id} of {screen} takes no press"));
        }
        if dialogs.is_disabled(control) {
            return Err(format!("control {id} of {screen} is disabled"));
        }
        dialogs.press(control);
    } else {
        let index = request.index as usize;
        if !dialogs.has_entries(control) || index >= dialogs.count(control) {
            return Err(format!("control {id} of {screen} has no entry {index}"));
        }
        dialogs.select_index(control, index);
    }
    Ok(dialogs.take_plan())
}

const SAVE_WAIT: Duration = Duration::from_secs(6);
const SAVE_CHECK: Duration = Duration::from_millis(250);
/// The save command: its id, a u32 stamp, and the name in the remaining bytes, up to 27 of them so a NUL ends it.
const SAVE_PACKET_BYTES: usize = bwrapi_layout::packet::SAVE_BYTES as usize;

/// A single player save is `Save\<character>\<name>.snx`; the host of a network game saves `Maps\Save\<name>.mlx`.
fn saved_at(name: &str) -> Option<SystemTime> {
    use bwrapi_layout::save::{NETWORK_EXTENSION, SINGLE_PLAYER_EXTENSION};
    let starcraft = ini::documents_directory()?.join("StarCraft");
    let modified = |file: std::path::PathBuf| std::fs::metadata(file).ok()?.modified().ok();
    let characters = std::fs::read_dir(starcraft.join("Save")).into_iter().flatten().flatten();
    characters
        .filter_map(|folder| modified(folder.path().join(format!("{name}.{SINGLE_PLAYER_EXTENSION}"))))
        .chain(modified(starcraft.join("Maps").join("Save").join(format!("{name}.{NETWORK_EXTENSION}"))))
        .max()
}

/// Queued as the save dialog queues it; the game takes it with its next turn's commands and replaces a save of the same name.
fn save(running: &mut Running, current: Option<stage::Stage>, memory: &InProcessMemory, layout: &Layout) -> Option<Result<(), String>> {
    let name = mailbox::text_of(&running.request.map);
    if !running.begun {
        if current.is_none_or(|stage| stage.stage != stage::kind::MATCH) {
            return Some(Err("no match is running".to_owned()));
        }
        let before = probed(running, &name)?;
        running.saved_before = before;
        let mut packet = [0u8; SAVE_PACKET_BYTES];
        packet[0] = bwrapi_layout::packet::SAVE;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
        packet[1..5].copy_from_slice(&(now as u32).to_le_bytes());
        packet[5..5 + name.len()].copy_from_slice(name.as_bytes());
        unsafe { crate::commands::enqueue(memory, layout, &packet) };
        running.begun = true;
        running.since = Some(Instant::now());
        running.checked = Instant::now();
        return None;
    }
    if running.probe.is_some() || running.checked.elapsed() >= SAVE_CHECK {
        if let Some(saved) = probed(running, &name) {
            running.checked = Instant::now();
            if saved != running.saved_before {
                return Some(Ok(()));
            }
        }
    }
    running.since.is_some_and(|since| since.elapsed() > SAVE_WAIT).then(|| Err("the game did not save".to_owned()))
}

fn probed(running: &mut Running, name: &str) -> Option<Option<SystemTime>> {
    let probe = running.probe.get_or_insert_with(|| {
        let name = name.to_owned();
        std::thread::spawn(move || saved_at(&name))
    });
    if !probe.is_finished() {
        return None;
    }
    Some(running.probe.take()?.join().unwrap_or(None))
}

/// The archives are read on the game thread; the game data and the file are read and written by another.
fn read_file(running: &mut Running, memory: &InProcessMemory, layout: &Layout) -> Option<Result<(), String>> {
    let Some(write) = running.write.as_ref() else {
        let name = mailbox::text_of(&running.request.map);
        let path = mailbox::text_of(&running.request.path);
        let archived = crate::scenario::archive_file(memory, layout, name.as_bytes());
        running.write = Some(std::thread::spawn(move || {
            let file = match archived {
                Some(file) => file,
                None => crate::open_game_data()
                    .and_then(|storage| storage.read(&name).map_err(|error| error.to_string()))
                    .map_err(|error| format!("the game's archives hold no file {name}, and its data gave none: {error}"))?,
            };
            std::fs::write(&path, file).map_err(|error| format!("{path}: {error}"))
        }));
        return None;
    };
    if !write.is_finished() {
        return None;
    }
    let written = running.write.take()?.join();
    Some(written.unwrap_or_else(|_| Err("the file could not be written".to_owned())))
}

/// A replay or a joined game names no map, so it counts as the requested one.
fn played_map_is_requested(engine: &Mutex<Engine>) -> Option<bool> {
    let wanted = automenu::lobby_map();
    if wanted.is_empty() || automenu::lobby_plays_replay() {
        return Some(true);
    }
    let mut engine = crate::lock(engine);
    engine.subscribe(source::GAME);
    let frame = engine.acquire().ok()?;
    let name = frame.game.map_file.first()?.0;
    let played = &name[..name.iter().position(|byte| *byte == 0).unwrap_or(name.len())];
    (!played.is_empty()).then(|| same_name(played, &wanted))
}

/// Non-ASCII file names are compared as UTF-8 and as the system code page the game takes them in.
fn same_name(played: &[u8], wanted: &str) -> bool {
    if played.eq_ignore_ascii_case(wanted.as_bytes()) {
        return true;
    }
    if played.is_ascii() && wanted.is_ascii() {
        return false;
    }
    ansi_bytes(wanted).is_some_and(|ansi| played.eq_ignore_ascii_case(&ansi))
}

pub(crate) fn ansi_bytes(text: &str) -> Option<Vec<u8>> {
    use windows_sys::Win32::Globalization::{WideCharToMultiByte, CP_ACP};

    let wide: Vec<u16> = text.encode_utf16().collect();
    let size =
        unsafe { WideCharToMultiByte(CP_ACP, 0, wide.as_ptr(), wide.len() as i32, std::ptr::null_mut(), 0, std::ptr::null(), std::ptr::null_mut()) };
    if size <= 0 {
        return None;
    }
    let mut bytes = vec![0u8; size as usize];
    let written =
        unsafe { WideCharToMultiByte(CP_ACP, 0, wide.as_ptr(), wide.len() as i32, bytes.as_mut_ptr(), size, std::ptr::null(), std::ptr::null_mut()) };
    (written == size).then_some(bytes)
}

fn lobby_of(request: &Request) -> Lobby {
    let network = match request.network {
        network::SINGLE_PLAYER => Network::SinglePlayer,
        network::LAN_HOST | network::BATTLE_NET_HOST => Network::Host,
        _ => Network::Join,
    };
    let game = mailbox::text_of(&request.game);
    let settings = Settings {
        name: game.clone(),
        password: mailbox::text_of(&request.password),
        private: request.visibility == bwrapi_protocol::requests::visibility::PRIVATE,
        turn_rate: request.turn_rate,
    };
    Lobby {
        network,
        battle_net_entry: matches!(request.network, network::BATTLE_NET_HOST | network::BATTLE_NET_JOIN),
        map: mailbox::text_of(&request.map),
        game_type: request.game_type,
        game,
        settings,
        race: request.race,
    }
}

fn wish_of(request: &Request) -> (usize, SlotWish) {
    (request.slot as usize, SlotWish { kind: SlotKind::from_slot_type(request.slot_kind), race: Some(request.race) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_played_name_is_compared_as_bytes() {
        assert!(same_name(b"(2)Boxer.SCM", "(2)boxer.scm"));
        assert!(!same_name(b"(2)Boxer.scm", "(2)Other.scm"));
        assert!(same_name("\u{d55c}\u{ae00}.scx".as_bytes(), "\u{d55c}\u{ae00}.scx"));
        assert!(!same_name(&[0xc7, 0xd1, 0xb1, 0xdb, 0xff], "ascii.scx"));
    }
}
