//! Lobby-request mailbox shared between processes; the game thread runs one request at a time. Each poster holds a lane of its
//! own (see `owner`) with two request buffers and shows a request with one compare-exchange of `posted` that fails if another post
//! came first, so a poster that stops anywhere shows nothing half written and holds nothing. The block has no pointers, so readers
//! of either pointer width see the same layout.

use std::cell::UnsafeCell;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{fence, AtomicU32, AtomicU64};

use crate::Lookup;

use bwrapi_engine::layout_of;
use bwrapi_engine::lobby::SLOTS as LOBBY_SLOTS;
use bwrapi_engine::shape::Shape;

/// Raised by hand when the protocol changes while the shape below does not.
const PROTOCOL: usize = 2;

/// Stored in the block by the game and compared by a poster: any change of a size, a field place or a count of the block makes it differ.
pub const REQUESTS_VERSION: u32 = Shape::START
    .number(PROTOCOL)
    .numbers(&[REQUEST_LANES, RESULT_SLOTS, MAP_BYTES, PATH_BYTES, GAME_BYTES, MESSAGE_BYTES, PLACE_BITS as usize, LOBBY_SLOTS])
    .numbers(&[ROSTER_SEATS, SEAT_NAME_BYTES])
    .numbers(layout_of!(Request: kind, network, game_type, slot, slot_kind, race, index, map, game, path, password, visibility, turn_rate, roster))
    .numbers(layout_of!(Roster: seed, subtype, latency, local, count, seats))
    .numbers(layout_of!(Seat: kind, slot, storm, race, name))
    .numbers(layout_of!(ResultSlot: id, state, message))
    .numbers(layout_of!(RequestLane: owner, requests))
    .numbers(layout_of!(RequestsBlock: version, lobby_state, posted, taken, lobby_lane, lobby_owner, results, slots, lanes))
    .version();

const WRITING: u64 = 1 << 63;

const REQUEST_LANES: usize = 16;
const RESULT_SLOTS: usize = 64;
pub const MAP_BYTES: usize = 512;
pub const PATH_BYTES: usize = 512;
/// The create screen takes a name of 31 and a password of 32 UTF-16 units, three bytes each at most.
pub const GAME_BYTES: usize = 128;
const MESSAGE_BYTES: usize = 256;

pub mod kind {
    pub const CREATE: u32 = 1;
    pub const SET_SLOT: u32 = 2;
    pub const START: u32 = 3;
    pub const CANCEL: u32 = 4;
    pub const READ_FILE: u32 = 5;
    pub const SAVE: u32 = 6;
    pub const PRESS: u32 = 7;
    pub const SELECT: u32 = 8;
    pub const MOVE: u32 = 9;
    pub const CONFIG: u32 = 10;
    pub const MATCH: u32 = 11;
}

pub mod state {
    pub const PENDING: u32 = 0;
    pub const OK: u32 = 1;
    pub const FAILED: u32 = 2;
}

pub mod lobby_state {
    pub const NONE: u32 = 0;
    pub const SETTING_UP: u32 = 1;
    pub const READY: u32 = 2;
    pub const STARTING: u32 = 3;
}

/// `Request::visibility` of a Battle.net host's game.
pub mod visibility {
    pub const PUBLIC: u32 = 0;
    pub const PRIVATE: u32 = 1;
}

pub mod network {
    pub const SINGLE_PLAYER: u32 = 1;
    pub const LAN_HOST: u32 = 2;
    pub const LAN_JOIN: u32 = 3;
    pub const BATTLE_NET_HOST: u32 = 4;
    pub const BATTLE_NET_JOIN: u32 = 5;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub kind: u32,
    pub network: u32,
    pub game_type: u32,
    pub slot: u32,
    pub slot_kind: u32,
    pub race: u32,
    pub index: u32,
    pub map: [u8; MAP_BYTES],
    pub game: [u8; GAME_BYTES],
    pub path: [u8; PATH_BYTES],
    pub password: [u8; GAME_BYTES],
    pub visibility: u32,
    pub turn_rate: u32,
    pub roster: Roster,
}

/// Seats a match request names: its people and computers in their player slots, and its observers in their observer slots.
pub const ROSTER_SEATS: usize = bwrapi_engine::lobby::SLOTS;
/// The game's player name: 24 bytes and a NUL.
pub const SEAT_NAME_BYTES: usize = 25;

/// A seat of a match request. `kind` is the game's slot type (`HUMAN`, `COMPUTER` or `OBSERVER`), `slot` the player slot
/// or the observer slot, `storm` the network id of a person, `race` the game's race number.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seat {
    pub kind: u8,
    pub slot: u8,
    pub storm: u8,
    pub race: u8,
    pub name: [u8; SEAT_NAME_BYTES],
}

/// The rest of a match request: the game type's subtype, the seed, the latency setting, the local person's storm id and
/// the first `count` seats.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Roster {
    pub seed: u32,
    pub subtype: u32,
    pub latency: u32,
    pub local: u32,
    pub count: u32,
    pub seats: [Seat; ROSTER_SEATS],
}

impl Roster {
    pub const EMPTY: Self = Self {
        seed: 0,
        subtype: 0,
        latency: 0,
        local: 0,
        count: 0,
        seats: [Seat { kind: 0, slot: 0, storm: 0, race: 0, name: [0; SEAT_NAME_BYTES] }; ROSTER_SEATS],
    };

    pub fn seats(&self) -> &[Seat] {
        &self.seats[..(self.count as usize).min(ROSTER_SEATS)]
    }
}

impl Request {
    pub fn new(kind: u32) -> Self {
        Self {
            kind,
            network: 0,
            game_type: 0,
            slot: 0,
            slot_kind: 0,
            race: 0,
            index: 0,
            map: [0; MAP_BYTES],
            game: [0; GAME_BYTES],
            path: [0; PATH_BYTES],
            password: [0; GAME_BYTES],
            visibility: 0,
            turn_rate: 0,
            roster: Roster::EMPTY,
        }
    }
}

/// Network ids a session gives its players and observers: the players' below `PLAYER_STORM_IDS`, an observer's that plus its
/// observer slot, as the game's tables of the network players hold them.
pub const STORM_IDS: u8 = 12;
pub const PLAYER_STORM_IDS: u8 = 8;
pub const LATENCY_MAX: u32 = bwrapi_layout::packet::LATENCY_MAX as u32;
pub const TURN_RATE_MAX: u32 = bwrapi_layout::packet::TURN_RATE_MAX as u32;
/// The game's name of a game, NUL included.
pub const MATCH_NAME_BYTES: usize = 24;

/// Why a match request names no match the game can set up, `None` when it does; what the map holds is checked once it
/// is loaded.
pub fn match_problem(request: &Request) -> Option<String> {
    use bwrapi_layout::{race, slot_type};
    let roster = &request.roster;
    let seats = roster.seats();
    if seats.is_empty() || roster.count as usize > ROSTER_SEATS {
        return Some(format!("a match has 1 to {ROSTER_SEATS} seats"));
    }
    if bwrapi_layout::game_type::TEAM_TYPES.contains(&request.game_type) {
        return Some("a team game type is not set up without the lobby".to_owned());
    }
    if roster.latency > LATENCY_MAX || request.turn_rate > TURN_RATE_MAX {
        return Some(format!("the latency is 0 to {LATENCY_MAX} and the turn rate 0 to {TURN_RATE_MAX}"));
    }
    if text_of(&request.game).len() >= MATCH_NAME_BYTES {
        return Some(format!("the game's name is less than {MATCH_NAME_BYTES} bytes"));
    }
    let mut player_slots = 0u16;
    let mut observer_slots = 0u16;
    let mut storm_ids = 0u16;
    let mut playing = false;
    for (index, seat) in seats.iter().enumerate() {
        let person = matches!(seat.kind, slot_type::HUMAN | slot_type::OBSERVER);
        let named = seat.name.contains(&0) && seat.name[0] != 0;
        let problem = match seat.kind {
            slot_type::HUMAN | slot_type::COMPUTER if seat.slot >= bwrapi_engine::lobby::PLAYER_SLOTS as u8 => Some("a player slot is 0 to 7"),
            slot_type::HUMAN | slot_type::COMPUTER if player_slots & 1 << seat.slot != 0 => Some("its player slot is taken"),
            slot_type::HUMAN | slot_type::COMPUTER if ![race::ZERG, race::TERRAN, race::PROTOSS, race::RANDOM].contains(&seat.race) => {
                Some("its race is not Zerg, Terran, Protoss or Random")
            }
            slot_type::OBSERVER if seat.slot >= bwrapi_layout::bwgame::LOBBY_OBSERVER_SLOTS as u8 => Some("an observer slot is 0 to 3"),
            slot_type::OBSERVER if observer_slots & 1 << seat.slot != 0 => Some("its observer slot is taken"),
            slot_type::OBSERVER if seat.storm != PLAYER_STORM_IDS + seat.slot => Some("an observer's network id is 8 plus its observer slot"),
            slot_type::OBSERVER => None,
            slot_type::HUMAN | slot_type::COMPUTER => None,
            _ => Some("its kind is not a person or a computer"),
        }
        .or_else(|| (seat.kind == slot_type::HUMAN && seat.storm >= PLAYER_STORM_IDS).then_some("a player's storm id is 0 to 7"))
        .or_else(|| (person && storm_ids & 1 << seat.storm.min(15) != 0).then_some("its storm id is taken"))
        .or_else(|| (person && !named).then_some("a person needs a name of less than 25 bytes"));
        if let Some(problem) = problem {
            return Some(format!("seat {index}: {problem}"));
        }
        if seat.kind == slot_type::OBSERVER {
            observer_slots |= 1 << seat.slot;
        } else {
            player_slots |= 1 << seat.slot;
        }
        if person {
            storm_ids |= 1 << seat.storm;
            playing |= seat.kind == slot_type::HUMAN;
        }
    }
    if !playing {
        return Some("a match needs a person in a player slot".to_owned());
    }
    if roster.local >= u32::from(STORM_IDS) || storm_ids & 1 << roster.local == 0 {
        return Some("the local storm id is no person's of the match".to_owned());
    }
    None
}

pub fn copy_text(out: &mut [u8], text: &[u8]) {
    let length = text.len().min(out.len() - 1);
    out[..length].copy_from_slice(&text[..length]);
    out[length..].fill(0);
}

pub fn text_of(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// The game thread marks `id` with `WRITING` before it writes the state and message and clears it after, so a reader that
/// sees the same unmarked id before and after reading them read that request's.
#[repr(C)]
pub struct ResultSlot {
    pub id: AtomicU64,
    pub state: AtomicU32,
    message: UnsafeCell<[u8; MESSAGE_BYTES]>,
}

#[repr(C)]
struct RequestLane {
    owner: AtomicU64,
    requests: [UnsafeCell<Request>; 2],
}

/// `posted` holds the newest request's id above these bits and its lane and buffer in them.
const PLACE_BITS: u32 = 6;
const _: () = assert!(REQUEST_LANES <= 1 << (PLACE_BITS - 1));

fn id_of(posted: u64) -> u64 {
    posted >> PLACE_BITS
}

fn lane_of(posted: u64) -> usize {
    (posted >> 1) as usize & (REQUEST_LANES - 1)
}

fn buffer_of(posted: u64) -> usize {
    posted as usize & 1
}

#[repr(C)]
pub struct RequestsBlock {
    pub version: AtomicU32,
    pub lobby_state: AtomicU32,
    posted: AtomicU64,
    /// Game thread only.
    taken: AtomicU64,
    /// The lane whose request opened the lobby (create, cancel or match), plus one, and the owner it had then; 0 for a lobby no request opened.
    lobby_lane: AtomicU32,
    lobby_owner: AtomicU64,
    results: [ResultSlot; RESULT_SLOTS],
    /// Per lobby slot: kind in the low byte, race in the next.
    slots: [AtomicU32; LOBBY_SLOTS],
    lanes: [RequestLane; REQUEST_LANES],
}

// A lane's buffer is written by the lane's owner only while `posted` does not name it, and the game keeps a copy only when `posted`
// still names it after the copy; a result's message is reached only between its id store and its state store.
unsafe impl Sync for RequestsBlock {}

impl RequestsBlock {
    pub fn init(&self) {
        self.version.store(REQUESTS_VERSION, Release);
    }

    fn slot(&self, id: u64) -> &ResultSlot {
        &self.results[(id % RESULT_SLOTS as u64) as usize]
    }

    /// Whether the request `id` names still runs; a posted request the game has not taken yet does.
    fn running(&self, id: u64) -> bool {
        let slot = self.slot(id);
        id != 0 && (slot.id.load(Acquire) != id || slot.state.load(Acquire) == state::PENDING)
    }

    pub fn claim(&self, owner: u64) -> Option<usize> {
        crate::owner::claim(self.lanes.iter().map(|lane| &lane.owner), owner)
    }

    pub fn release(&self, lane: usize) {
        self.lanes[lane].owner.store(0, Release);
    }

    pub fn prune(&self, gone: impl Fn(u64) -> bool) {
        for lane in &self.lanes {
            crate::owner::reclaim(&lane.owner, &gone);
        }
    }

    /// The owner of `lane` only. `None` when busy: a second request is refused while one runs, except a cancel, which ends
    /// the running one.
    pub fn post(&self, lane: usize, request: &Request) -> Option<u64> {
        let mut posted = self.posted.load(Acquire);
        loop {
            let id = id_of(posted);
            if request.kind != kind::CANCEL && self.running(id) {
                return None;
            }
            let buffer = usize::from(lane_of(posted) == lane && buffer_of(posted) == 0);
            unsafe { self.lanes[lane].requests[buffer].get().write(*request) };
            let next = (id + 1) << PLACE_BITS | (lane as u64) << 1 | buffer as u64;
            match self.posted.compare_exchange(posted, next, AcqRel, Acquire) {
                Ok(_) => return Some(id + 1),
                Err(newer) => posted = newer,
            }
        }
    }

    /// Ids are posted in order and a slot holds the newest of its ids the game took, so an id its slot does not hold yet
    /// is `Pending` and one its slot no longer holds was overwritten. A request the game took reads its state, `PENDING` until it ends.
    pub fn result(&self, id: u64) -> Lookup<(u32, String)> {
        if id == 0 || id > id_of(self.posted.load(Acquire)) {
            return Lookup::Unknown;
        }
        let slot = self.slot(id);
        let held = slot.id.load(Acquire);
        if held & !WRITING > id {
            return Lookup::Expired;
        }
        if held != id {
            return Lookup::Pending;
        }
        let state = slot.state.load(Relaxed);
        let message = unsafe { slot.message.get().read_volatile() };
        fence(Acquire);
        match slot.id.load(Relaxed) {
            again if again == id => Lookup::Kept((state, text_of(&message))),
            again if again & !WRITING == id => Lookup::Pending,
            _ => Lookup::Expired,
        }
    }

    /// The session that opened the lobby is gone once its lane no longer has the owner it had (the session closed, or a gone
    /// process's lane went to another) or its process ended.
    pub fn lobby_owner_gone(&self, gone: impl Fn(u64) -> bool) -> bool {
        let Some(lane) = (self.lobby_lane.load(Relaxed) as usize).checked_sub(1) else {
            return false;
        };
        let owner = self.lobby_owner.load(Relaxed);
        self.lanes[lane].owner.load(Acquire) != owner || gone(owner)
    }

    pub fn has_posted(&self) -> bool {
        id_of(self.posted.load(Relaxed)) != self.taken.load(Relaxed)
    }

    /// Game thread only.
    pub fn take(&self) -> Option<(u64, Request)> {
        let mut posted = self.posted.load(Acquire);
        let taken = self.taken.load(Relaxed);
        let (lane, request) = loop {
            if id_of(posted) == taken {
                return None;
            }
            let lane = lane_of(posted);
            let request = unsafe { self.lanes[lane].requests[buffer_of(posted)].get().read_volatile() };
            fence(Acquire);
            let now = self.posted.load(Relaxed);
            if now == posted {
                break (lane, request);
            }
            posted = now;
        };
        let id = id_of(posted);
        // A cancel posted before the game thread took the request it cancels.
        for skipped in taken + 1..id {
            self.begin(skipped);
            self.finish(skipped, state::FAILED, "cancelled");
        }
        self.begin(id);
        if matches!(request.kind, kind::CREATE | kind::CANCEL | kind::MATCH) {
            self.lobby_owner.store(self.lanes[lane].owner.load(Acquire), Relaxed);
            self.lobby_lane.store(lane as u32 + 1, Relaxed);
        }
        self.taken.store(id, Release);
        Some((id, request))
    }

    fn begin(&self, id: u64) {
        self.write(id, state::PENDING, "");
    }

    /// Game thread only.
    pub fn finish(&self, id: u64, outcome: u32, message: &str) {
        if self.slot(id).id.load(Relaxed) == id {
            self.write(id, outcome, message);
        }
    }

    fn write(&self, id: u64, outcome: u32, message: &str) {
        let slot = self.slot(id);
        slot.id.store(id | WRITING, Relaxed);
        fence(Release);
        unsafe { copy_text(&mut *slot.message.get(), message.as_bytes()) };
        slot.state.store(outcome, Relaxed);
        slot.id.store(id, Release);
    }

    pub fn set_lobby_state(&self, value: u32) {
        self.lobby_state.store(value, Release);
    }

    pub fn set_slots(&self, view: &[(u8, u8); LOBBY_SLOTS]) {
        for (cell, (kind, race)) in self.slots.iter().zip(view) {
            cell.store(u32::from(*kind) | u32::from(*race) << 8, Relaxed);
        }
    }

    pub fn slots(&self) -> [(u8, u8); LOBBY_SLOTS] {
        std::array::from_fn(|slot| {
            let value = self.slots[slot].load(Relaxed);
            (value as u8, (value >> 8) as u8)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> Box<RequestsBlock> {
        let layout = std::alloc::Layout::new::<RequestsBlock>();
        let block = unsafe { Box::from_raw(std::alloc::alloc_zeroed(layout).cast::<RequestsBlock>()) };
        block.init();
        block
    }

    fn marked(kind: u32, poster: u32, sequence: u32) -> Request {
        let mut request = Request::new(kind);
        request.slot = poster;
        request.index = sequence;
        request.map.fill((poster * 31 + sequence) as u8);
        request.path.fill((poster * 31 + sequence) as u8);
        request
    }

    #[test]
    fn requests_of_two_lanes_take_turns_and_the_lobby_belongs_to_the_lane_that_opened_it() {
        let block = block();
        let (first_lane, second_lane) = (block.claim(41).unwrap(), block.claim(42).unwrap());
        assert_ne!(first_lane, second_lane);
        let create = block.post(first_lane, &marked(kind::CREATE, 1, 0)).unwrap();
        assert_eq!(block.post(second_lane, &Request::new(kind::START)), None);
        assert_eq!(block.take().map(|(id, request)| (id, request.slot)), Some((create, 1)));
        block.finish(create, state::OK, "");
        let start = block.post(second_lane, &marked(kind::START, 2, 0)).unwrap();
        assert_eq!(block.take().map(|(id, request)| (id, request.slot)), Some((start, 2)));
        assert!(!block.lobby_owner_gone(|_| false));
        block.release(second_lane);
        assert!(!block.lobby_owner_gone(|_| false));
        assert!(block.lobby_owner_gone(|owner| owner == 41));
        block.release(first_lane);
        assert!(block.lobby_owner_gone(|_| false));
    }

    #[test]
    fn a_lobby_no_request_opened_has_no_owner_to_lose() {
        let block = block();
        assert!(!block.lobby_owner_gone(|_| true));
    }

    #[test]
    fn a_lobby_ends_with_its_session_even_when_another_owner_takes_the_lane() {
        let block = block();
        let lane = block.claim(41).unwrap();
        let create = block.post(lane, &Request::new(kind::CREATE)).unwrap();
        block.take().unwrap();
        block.finish(create, state::OK, "");
        block.release(lane);
        assert_eq!(block.claim(42), Some(lane));
        assert!(block.lobby_owner_gone(|_| false));
    }

    #[test]
    fn a_request_written_but_not_posted_shows_nothing_and_holds_nothing() {
        let block = block();
        let lane = block.claim(41).unwrap();
        unsafe { block.lanes[lane].requests[0].get().write(marked(kind::CREATE, 1, 0)) };
        assert!(!block.has_posted());
        assert!(block.take().is_none());
        let other = block.claim(42).unwrap();
        let id = block.post(other, &marked(kind::CREATE, 2, 0)).unwrap();
        assert_eq!(block.take().map(|(id, request)| (id, request.slot)), Some((id, 2)));
        block.prune(|owner| owner == 41);
        assert_eq!(block.claim(43), Some(lane));
    }

    #[cfg(windows)]
    fn shared_block() -> &'static RequestsBlock {
        let view = crate::mapping::create_view(&crate::names::requests_name(std::process::id()), std::mem::size_of::<RequestsBlock>()).unwrap();
        let block = unsafe { &*view.view.Value.cast::<RequestsBlock>() };
        std::mem::forget(view);
        block.init();
        block
    }

    /// Child-process helper of the test below.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn lane_holder() {
        use crate::holder;
        let Some(parent) = holder::parent() else { return };
        let block: &RequestsBlock = holder::map(&crate::names::requests_name(parent));
        let lane = block.claim(crate::owner::this_process()).unwrap();
        block.post(lane, &marked(kind::CREATE, 1, 0)).unwrap();
        let next = 1 - buffer_of(block.posted.load(Acquire));
        unsafe { (*block.lanes[lane].requests[next].get()).kind = kind::CANCEL };
        holder::hold(lane);
    }

    #[cfg(windows)]
    #[test]
    fn a_killed_poster_leaves_no_claim_its_request_runs_and_its_lane_is_freed() {
        let block = shared_block();
        let (mut child, held) = crate::holder::spawn("requests::tests::lane_holder");
        child.kill().unwrap();
        child.wait().unwrap();
        let (id, request) = block.take().unwrap();
        assert_eq!(request, marked(kind::CREATE, 1, 0));
        assert!(block.lobby_owner_gone(crate::owner::gone));
        assert!(block.take().is_none());
        let mine = block.claim(crate::owner::this_process()).unwrap();
        assert_eq!(block.post(mine, &Request::new(kind::START)), None);
        block.finish(id, state::OK, "");
        let start = block.post(mine, &Request::new(kind::START)).unwrap();
        assert_eq!(block.take().map(|(id, request)| (id, request.kind)), Some((start, kind::START)));
        block.prune(crate::owner::gone);
        assert_eq!(block.claim(99), Some(held));
    }
    #[test]
    fn concurrent_posters_each_get_their_own_requests_whole_and_in_order() {
        const POSTERS: u32 = 6;
        const EACH: u32 = 3000;
        let block = block();
        let raw = (&*block as *const RequestsBlock) as usize;
        let done = AtomicU32::new(0);
        std::thread::scope(|scope| {
            for poster in 0..POSTERS {
                let done = &done;
                scope.spawn(move || {
                    let block = unsafe { &*(raw as *const RequestsBlock) };
                    let lane = block.claim(u64::from(poster) + 1).unwrap();
                    for sequence in 0..EACH {
                        block.post(lane, &marked(kind::CANCEL, poster, sequence)).unwrap();
                    }
                    done.fetch_add(1, Release);
                });
            }
            let game = unsafe { &*(raw as *const RequestsBlock) };
            let mut last = [None::<u32>; POSTERS as usize];
            let mut ids = Vec::new();
            loop {
                let finished = done.load(Acquire) == POSTERS;
                let Some((id, request)) = game.take() else {
                    if finished {
                        break;
                    }
                    std::thread::yield_now();
                    continue;
                };
                assert_eq!(request, marked(kind::CANCEL, request.slot, request.index), "a torn request");
                let previous = &mut last[request.slot as usize];
                assert!(previous.is_none_or(|previous| previous < request.index), "poster {} out of order", request.slot);
                *previous = Some(request.index);
                game.finish(id, state::OK, "");
                ids.push(id);
            }
            assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
            assert_eq!(id_of(game.posted.load(Acquire)), u64::from(POSTERS * EACH));
        });
    }

    #[test]
    fn a_request_runs_alone_and_a_cancel_ends_it() {
        let block = block();
        let first = block.post(0, &Request::new(kind::CREATE)).unwrap();
        assert_eq!(block.post(0, &Request::new(kind::START)), None);
        assert_eq!(block.result(first), Lookup::Pending);
        let (id, request) = block.take().unwrap();
        assert_eq!((id, request.kind), (first, kind::CREATE));
        assert!(block.take().is_none());
        assert_eq!(block.post(0, &Request::new(kind::START)), None);
        let cancel = block.post(0, &Request::new(kind::CANCEL)).unwrap();
        assert_eq!(cancel, first + 1);
        block.finish(first, state::FAILED, "cancelled");
        assert_eq!(block.result(first), Lookup::Kept((state::FAILED, "cancelled".to_owned())));
        let (id, request) = block.take().unwrap();
        assert_eq!((id, request.kind), (cancel, kind::CANCEL));
        block.finish(cancel, state::OK, "");
        let next = block.post(0, &Request::new(kind::START)).unwrap();
        assert_eq!(next, cancel + 1);
    }

    #[test]
    fn a_cancel_posted_before_the_request_ran_ends_that_request() {
        let block = block();
        let first = block.post(0, &Request::new(kind::CREATE)).unwrap();
        let cancel = block.post(0, &Request::new(kind::CANCEL)).unwrap();
        let (id, request) = block.take().unwrap();
        assert_eq!((id, request.kind), (cancel, kind::CANCEL));
        assert_eq!(block.result(first), Lookup::Kept((state::FAILED, "cancelled".to_owned())));
    }

    #[test]
    fn an_outcome_is_kept_for_the_newest_ids_only() {
        let block = block();
        let mut ids = Vec::new();
        for _ in 0..RESULT_SLOTS + 1 {
            let id = block.post(0, &Request::new(kind::CANCEL)).unwrap();
            block.take().unwrap();
            block.finish(id, state::OK, "done");
            ids.push(id);
        }
        assert_eq!(block.result(ids[0]), Lookup::Expired);
        assert_eq!(block.result(ids[1]), Lookup::Kept((state::OK, "done".to_owned())));
        assert_eq!(block.result(*ids.last().unwrap()), Lookup::Kept((state::OK, "done".to_owned())));
        assert_eq!(block.result(ids.last().unwrap() + 1), Lookup::Unknown);
    }

    #[test]
    fn an_ended_request_never_reads_as_the_one_that_begins_in_its_slot() {
        let block = block();
        let ended = AtomicU64::new(0);
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..100_000 {
                    let id = block.post(0, &Request::new(kind::CANCEL)).unwrap();
                    block.take().unwrap();
                    block.finish(id, state::OK, "done");
                    ended.store(id, Release);
                }
                done.store(true, Release);
            });
            while !done.load(Acquire) {
                let next_to_begin = ended.load(Acquire) + 1;
                if next_to_begin > RESULT_SLOTS as u64 {
                    if let Lookup::Kept(kept) = block.result(next_to_begin - RESULT_SLOTS as u64) {
                        assert_eq!(kept, (state::OK, "done".to_owned()));
                    }
                }
            }
        });
    }

    #[test]
    fn id_zero_names_no_request() {
        let block = block();
        assert_eq!(block.result(0), Lookup::Unknown);
        block.post(0, &Request::new(kind::CANCEL)).unwrap();
        assert_eq!(block.result(0), Lookup::Unknown);
    }

    #[test]
    fn text_is_cut_to_fit_and_ends_with_a_nul() {
        let mut out = [1u8; 8];
        copy_text(&mut out, b"0123456789");
        assert_eq!(&out, b"0123456\0");
        assert_eq!(text_of(&out), "0123456");
    }

    fn seat(kind: u8, slot: u8, storm: u8, name: &str) -> Seat {
        let mut seat = Seat { kind, slot, storm, race: 1, name: [0; SEAT_NAME_BYTES] };
        seat.name[..name.len()].copy_from_slice(name.as_bytes());
        seat
    }

    fn roster(seats: &[Seat], local: u32) -> Request {
        let mut request = Request::new(kind::MATCH);
        request.roster.count = seats.len() as u32;
        request.roster.seats[..seats.len()].copy_from_slice(seats);
        request.roster.local = local;
        request
    }

    #[test]
    fn a_match_seats_people_and_computers_once_each() {
        use bwrapi_layout::slot_type::{COMPUTER, HUMAN, OBSERVER, OPEN};
        let fine = [seat(HUMAN, 0, 3, "a"), seat(COMPUTER, 1, 0, ""), seat(HUMAN, 2, 4, "b")];
        assert_eq!(match_problem(&roster(&fine, 4)), None);
        let watched = [seat(HUMAN, 0, 0, "a"), seat(HUMAN, 5, 5, "b"), seat(OBSERVER, 0, 8, "c"), seat(OBSERVER, 3, 11, "d")];
        for local in [0, 5, 8, 11] {
            assert_eq!(match_problem(&roster(&watched, local)), None);
        }
        let cases: [(&[Seat], u32, &str); 12] = [
            (&[], 0, "a match has 1 to 12 seats"),
            (&[seat(HUMAN, 0, 0, "a"), seat(COMPUTER, 0, 0, "")], 0, "seat 1: its player slot is taken"),
            (&[seat(HUMAN, 8, 0, "a")], 0, "seat 0: a player slot is 0 to 7"),
            (&[seat(HUMAN, 0, 0, "a"), seat(OBSERVER, 4, 12, "b")], 0, "seat 1: an observer slot is 0 to 3"),
            (&[seat(HUMAN, 0, 0, "a"), seat(OBSERVER, 1, 8, "b")], 0, "seat 1: an observer's network id is 8 plus its observer slot"),
            (&[seat(HUMAN, 0, 0, "a"), seat(OBSERVER, 0, 8, "b"), seat(OBSERVER, 0, 8, "c")], 0, "seat 2: its observer slot is taken"),
            (&[seat(HUMAN, 0, 0, "a"), seat(OBSERVER, 0, 8, "")], 0, "seat 1: a person needs a name of less than 25 bytes"),
            (&[seat(HUMAN, 0, 2, "a"), seat(HUMAN, 1, 2, "b")], 2, "seat 1: its storm id is taken"),
            (&[seat(HUMAN, 0, 8, "a")], 8, "seat 0: a player's storm id is 0 to 7"),
            (&[seat(HUMAN, 0, 0, "")], 0, "seat 0: a person needs a name of less than 25 bytes"),
            (&[seat(COMPUTER, 0, 0, ""), seat(COMPUTER, 1, 0, "")], 0, "a match needs a person in a player slot"),
            (&[seat(HUMAN, 0, 0, "a"), seat(COMPUTER, 1, 1, "")], 1, "the local storm id is no person's of the match"),
        ];
        for (seats, local, problem) in cases {
            assert_eq!(match_problem(&roster(seats, local)).as_deref(), Some(problem));
        }
        let mut open = roster(&[seat(HUMAN, 0, 0, "a"), seat(OPEN, 1, 0, "")], 0);
        assert_eq!(match_problem(&open).as_deref(), Some("seat 1: its kind is not a person or a computer"));
        open.roster.count = 1;
        open.roster.latency = 3;
        assert_eq!(match_problem(&open).as_deref(), Some("the latency is 0 to 2 and the turn rate 0 to 24"));
        open.game_type = 11;
        assert_eq!(match_problem(&open).as_deref(), Some("a team game type is not set up without the lobby"));
        open.game_type = 0;
        open.roster.seats[0].race = 3;
        open.roster.latency = 0;
        assert_eq!(match_problem(&open).as_deref(), Some("seat 0: its race is not Zerg, Terran, Protoss or Random"));
    }
}
