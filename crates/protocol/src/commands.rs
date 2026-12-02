//! Command lanes: each producer holds a lane of its own (see `owner`), so a producer that stops anywhere leaves the other
//! lanes and the game running. A record shows once its lane's tail passes it, and the lane's bit in `pending` tells the
//! game thread which lanes to look at. Results sit in a ring keyed by command id, each in one word with the round of its id.

use std::cell::UnsafeCell;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64};

use bwrapi_engine::command::{outcome, Refusal, UnitCommand};
use bwrapi_engine::layout_of;
use bwrapi_engine::shape::Shape;
use bwrapi_engine::CommandBasis;

use crate::Lookup;

use bwrapi_engine::command::{COMMAND_MAX_UNITS, COMMAND_TEXT_MAX};

/// Raised by hand when the protocol changes while the shape below does not.
const PROTOCOL: usize = 1;

/// Stored in the block by the game and compared by a producer: any change of a size, a field place or a count of the block makes it differ.
pub const COMMANDS_VERSION: u32 = with_refusals(Shape::START)
    .number(PROTOCOL)
    .numbers(&[COMMAND_LANES, LANE_CAPACITY, RESULT_RING_CAPACITY, COMMAND_MAX_UNITS, COMMAND_TEXT_MAX])
    .numbers(&[FLAG_QUEUED as usize, FLAG_KEEP_SELECTION as usize, FLAG_MATCH_BOUND as usize, FLAG_AS_GROUP as usize])
    .numbers(&[outcome::OK as usize, outcome::FAILED as usize, outcome::UNAVAILABLE as usize, outcome::NOT_EXECUTED as usize])
    .numbers(layout_of!(CommandHead: id, kind, flags, type_id, slot, x, y, target, shades, width, height, units, unit_count, text_len, game_frame, match_id))
    .numbers(layout_of!(CommandRecord: head, text))
    .numbers(layout_of!(ResultSlot: id, outcome))
    .numbers(layout_of!(ProducerSide: owner, tail))
    .numbers(layout_of!(ConsumerSide: head))
    .numbers(layout_of!(Lane: producer, consumer, records))
    .numbers(layout_of!(CommandsBlock: version, match_serial, next_id, pending, results, lanes))
    .version();

/// A build that names its refusals otherwise hands out other sentences for the same numbers.
const fn with_refusals(mut shape: Shape) -> Shape {
    let mut at = 0;
    while at < Refusal::ALL.len() {
        shape = shape.text(Refusal::ALL[at].text()).number(Refusal::ALL[at].state() as usize);
        at += 1;
    }
    shape
}

pub const COMMAND_LANES: usize = 16;
pub const LANE_CAPACITY: usize = 256;
pub const RESULT_RING_CAPACITY: usize = 1024;

const FLAG_QUEUED: u32 = 1;
const FLAG_KEEP_SELECTION: u32 = 2;
const FLAG_MATCH_BOUND: u32 = 4;
const FLAG_AS_GROUP: u32 = 8;

/// Everything of a record but its text, so a command without text moves and fills no text bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandHead {
    pub id: u64,
    pub kind: u32,
    pub flags: u32,
    pub type_id: u32,
    pub slot: u32,
    pub x: i32,
    pub y: i32,
    pub target: u64,
    pub shades: u64,
    pub width: i32,
    pub height: i32,
    pub units: [u64; COMMAND_MAX_UNITS],
    pub unit_count: u32,
    pub text_len: u32,
    pub game_frame: u32,
    pub match_id: u32,
}

/// A lane slot. Only the head and `text_len` bytes of the text with their NUL are written and read.
#[repr(C)]
pub struct CommandRecord {
    pub head: CommandHead,
    pub text: [u8; COMMAND_TEXT_MAX + 1],
}

/// A record the game thread took from a lane.
pub struct DrainedCommand {
    head: CommandHead,
    /// The text without its NUL.
    pub text: Vec<u8>,
}

impl std::ops::Deref for DrainedCommand {
    type Target = CommandHead;

    fn deref(&self) -> &CommandHead {
        &self.head
    }
}

pub fn runs_in(record: &CommandHead, serial: u32) -> bool {
    record.flags & FLAG_MATCH_BOUND == 0 || record.match_id == serial
}

/// Both the game thread and producers write results, so a result and the round of its id share one word: a writer never
/// puts an older result over a newer one, and a reader takes only its own id's.
#[repr(C)]
pub struct ResultSlot {
    /// The newest id that ended or ends here.
    pub id: AtomicU64,
    /// The state, the `Refusal` plus one (0 for a command that ran), the frame and the round; 0 before any result.
    pub outcome: AtomicU64,
}

const _: () = assert!(outcome::NOT_EXECUTED < 1 << 8 && Refusal::ALL.len() < (1 << 8) - 1);

fn round(id: u64) -> u64 {
    (id / RESULT_RING_CAPACITY as u64) & 0xFFFF
}

fn round_of(packed: u64) -> u64 {
    packed >> 48
}

/// Rounds wrap, so a round is ahead of another within half their range.
fn ahead(round: u64, of: u64) -> bool {
    (round.wrapping_sub(of) & 0xFFFF) as u16 as i16 > 0
}

/// What became of a command that ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub state: u32,
    pub frame: u32,
    pub refusal: Option<Refusal>,
}

#[repr(C, align(64))]
pub struct ProducerSide {
    pub owner: AtomicU64,
    pub tail: AtomicU64,
}

#[repr(C, align(64))]
pub struct ConsumerSide {
    pub head: AtomicU64,
}

#[repr(C)]
pub struct Lane {
    pub producer: ProducerSide,
    pub consumer: ConsumerSide,
    pub records: [UnsafeCell<CommandRecord>; LANE_CAPACITY],
}

#[repr(C, align(64))]
pub struct CommandsBlock {
    pub version: AtomicU32,
    /// The BWGame root repeats across matches, so a command names its match by this count.
    pub match_serial: AtomicU32,
    pub next_id: AtomicU64,
    pub pending: AtomicU64,
    pub results: [ResultSlot; RESULT_RING_CAPACITY],
    pub lanes: [Lane; COMMAND_LANES],
}

const _: () = assert!(COMMAND_LANES <= u64::BITS as usize && LANE_CAPACITY.is_power_of_two());

unsafe impl Sync for CommandsBlock {}

pub fn init(block: &CommandsBlock) {
    block.version.store(COMMANDS_VERSION, Release);
}

/// The lane's owner only. `text` is the text `head` came from (see `head_of`).
pub fn try_push(block: &CommandsBlock, lane: usize, head: &CommandHead, text: &[u8]) -> bool {
    assert!(text.len() == head.text_len as usize && text.len() <= COMMAND_TEXT_MAX, "a record's text is as long as its head says");
    let place = &block.lanes[lane];
    let tail = place.producer.tail.load(Acquire);
    if tail - place.consumer.head.load(Acquire) == LANE_CAPACITY as u64 {
        return false;
    }
    let slot = place.records[tail as usize & (LANE_CAPACITY - 1)].get();
    unsafe {
        std::ptr::addr_of_mut!((*slot).head).write(*head);
        let bytes = std::ptr::addr_of_mut!((*slot).text).cast::<u8>();
        std::ptr::copy_nonoverlapping(text.as_ptr(), bytes, text.len());
        bytes.add(text.len()).write(0);
    }
    place.producer.tail.store(tail + 1, Release);
    block.pending.fetch_or(1 << lane, Release);
    true
}

/// Game thread only: takes every record shown so far, lane by lane in each lane's order.
pub fn drain(block: &CommandsBlock, into: &mut Vec<DrainedCommand>) {
    if block.pending.load(Relaxed) == 0 {
        return;
    }
    let mut lanes = block.pending.swap(0, Acquire);
    while lanes != 0 {
        let place = &block.lanes[lanes.trailing_zeros() as usize];
        lanes &= lanes - 1;
        let head = place.consumer.head.load(Relaxed);
        let tail = place.producer.tail.load(Acquire);
        into.extend((head..tail).map(|at| unsafe {
            let slot = place.records[at as usize & (LANE_CAPACITY - 1)].get();
            let head = std::ptr::addr_of!((*slot).head).read();
            let text = std::ptr::addr_of!((*slot).text).cast::<u8>();
            let text = std::slice::from_raw_parts(text, (head.text_len as usize).min(COMMAND_TEXT_MAX)).to_vec();
            DrainedCommand { head, text }
        }));
        place.consumer.head.store(tail, Release);
    }
}

pub fn has_commands(block: &CommandsBlock) -> bool {
    block.pending.load(Relaxed) != 0
}

pub fn claim_lane(block: &CommandsBlock, owner: u64) -> Option<usize> {
    crate::owner::claim(block.lanes.iter().map(|lane| &lane.producer.owner), owner)
}

pub fn release_lane(block: &CommandsBlock, lane: usize) {
    block.lanes[lane].producer.owner.store(0, Release);
}

/// Frees the lanes of gone owners. Records an owner showed before it went still run; one it was writing stays unseen.
pub fn prune(block: &CommandsBlock, gone: impl Fn(u64) -> bool) {
    for (index, lane) in block.lanes.iter().enumerate() {
        // The owner may have gone between moving the tail and setting its bit.
        if crate::owner::reclaim(&lane.producer.owner, &gone) {
            block.pending.fetch_or(1 << index, Release);
        }
    }
}

pub fn publish_result(block: &CommandsBlock, id: u64, ended: Result<(), Refusal>, frame: u32) {
    let slot = &block.results[(id % RESULT_RING_CAPACITY as u64) as usize];
    if slot.id.fetch_max(id, Relaxed) > id {
        return;
    }
    let state = u64::from(ended.map_or_else(Refusal::state, |()| outcome::OK));
    let refusal = ended.err().map_or(0, |refusal| refusal as u64 + 1);
    let packed = state | refusal << 8 | u64::from(frame) << 16 | round(id) << 48;
    let _ = slot.outcome.fetch_update(Release, Relaxed, |held| (held == 0 || ahead(round(id), round_of(held))).then_some(packed));
}

/// A slot holds the newest id that ended there, so a newer id or round in the slot means this one's result was overwritten.
pub fn read_result(block: &CommandsBlock, id: u64) -> Lookup<Outcome> {
    if id == 0 || id > block.next_id.load(Acquire) {
        return Lookup::Unknown;
    }
    let slot = &block.results[(id % RESULT_RING_CAPACITY as u64) as usize];
    let held = slot.id.load(Relaxed);
    if held > id {
        return Lookup::Expired;
    }
    let packed = slot.outcome.load(Acquire);
    if held < id || packed == 0 || ahead(round(id), round_of(packed)) {
        return Lookup::Pending;
    }
    if round_of(packed) != round(id) {
        return Lookup::Expired;
    }
    Lookup::Kept(Outcome {
        state: packed as u8 as u32,
        frame: (packed >> 16) as u32,
        refusal: ((packed >> 8) as u8 as u32).checked_sub(1).and_then(Refusal::from_number),
    })
}

pub fn head_of(id: u64, basis: Option<CommandBasis>, command: &UnitCommand) -> Result<CommandHead, Refusal> {
    if command.units.len() > COMMAND_MAX_UNITS {
        return Err(Refusal::TooManyUnits);
    }
    if command.text.len() > COMMAND_TEXT_MAX {
        return Err(Refusal::TextLength);
    }
    let mut units = [0; COMMAND_MAX_UNITS];
    units[..command.units.len()].copy_from_slice(command.units);
    Ok(CommandHead {
        id,
        kind: command.kind,
        flags: if command.queued { FLAG_QUEUED } else { 0 }
            | if command.keep_selection { FLAG_KEEP_SELECTION } else { 0 }
            | if command.as_group { FLAG_AS_GROUP } else { 0 }
            | if basis.is_some() { FLAG_MATCH_BOUND } else { 0 },
        type_id: command.type_id,
        slot: command.slot,
        x: command.x,
        y: command.y,
        target: command.target,
        width: command.width,
        height: command.height,
        shades: command.shades,
        units,
        unit_count: command.units.len() as u32,
        text_len: command.text.len() as u32,
        game_frame: basis.map_or(0, |basis| basis.game_frame),
        match_id: basis.map_or(0, |basis| basis.match_id),
    })
}

pub fn unit_command<'a>(record: &'a CommandHead, text: &'a [u8]) -> UnitCommand<'a> {
    let count = (record.unit_count as usize).min(COMMAND_MAX_UNITS);
    UnitCommand {
        kind: record.kind,
        queued: record.flags & FLAG_QUEUED != 0,
        keep_selection: record.flags & FLAG_KEEP_SELECTION != 0,
        as_group: record.flags & FLAG_AS_GROUP != 0,
        type_id: record.type_id,
        slot: record.slot,
        x: record.x,
        y: record.y,
        target: record.target,
        width: record.width,
        height: record.height,
        shades: record.shades,
        units: &record.units[..count],
        text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bwrapi_engine::command;

    /// Too large to build on the stack.
    fn block() -> Box<CommandsBlock> {
        let layout = std::alloc::Layout::new::<CommandsBlock>();
        let block = unsafe { Box::from_raw(std::alloc::alloc_zeroed(layout).cast::<CommandsBlock>()) };
        init(&block);
        block
    }

    fn drained(block: &CommandsBlock) -> Vec<u64> {
        let mut records = Vec::new();
        drain(block, &mut records);
        records.iter().map(|record| record.id).collect()
    }

    fn record(id: u64, kind: u32) -> CommandHead {
        let mut record = CommandHead { id, kind, unit_count: 1, ..CommandHead::default() };
        record.units[0] = 1;
        record
    }

    #[test]
    fn block_layout_is_pinned() {
        use std::mem::{offset_of, size_of};
        assert_eq!(size_of::<CommandRecord>(), 1800);
        assert_eq!(offset_of!(CommandHead, id), 0);
        assert_eq!(offset_of!(CommandHead, units), 56);
        assert_eq!(offset_of!(CommandHead, unit_count), 248);
        assert_eq!(offset_of!(CommandHead, game_frame), 256);
        assert_eq!(offset_of!(CommandHead, match_id), 260);
        assert_eq!(size_of::<CommandHead>(), 264);
        assert_eq!(offset_of!(CommandRecord, text), 264);
        assert_eq!(size_of::<ResultSlot>(), 16);
        assert_eq!(offset_of!(ResultSlot, outcome), 8);
        assert_eq!(offset_of!(Lane, consumer), 64);
        assert_eq!(offset_of!(Lane, records), 128);
        assert_eq!(size_of::<Lane>(), 128 + LANE_CAPACITY * 1800);
        assert_eq!(offset_of!(CommandsBlock, match_serial), 4);
        assert_eq!(offset_of!(CommandsBlock, next_id), 8);
        assert_eq!(offset_of!(CommandsBlock, pending), 16);
        assert_eq!(offset_of!(CommandsBlock, results), 24);
        assert_eq!(offset_of!(CommandsBlock, lanes), 16448);
        assert_eq!(size_of::<CommandsBlock>(), 16448 + COMMAND_LANES * size_of::<Lane>());
    }

    #[test]
    fn records_round_trip_through_a_lane() {
        let block = block();
        assert!(!has_commands(&block));
        assert!(try_push(&block, 3, &record(1, command::command_kind::MOVE), &[]));
        assert!(has_commands(&block));
        let mut records = Vec::new();
        drain(&block, &mut records);
        assert_eq!(records.iter().map(|record| (record.id, record.kind)).collect::<Vec<_>>(), [(1, command::command_kind::MOVE)]);
        assert!(!has_commands(&block));
        assert_eq!(drained(&block), Vec::<u64>::new());
    }

    #[test]
    fn a_full_lane_refuses_until_the_game_drains_it_and_other_lanes_still_take_records() {
        let block = block();
        for index in 0..LANE_CAPACITY as u64 {
            assert!(try_push(&block, 0, &record(index, 0), &[]), "push {index} of a full-capacity run");
        }
        assert!(!try_push(&block, 0, &record(999, 0), &[]));
        assert!(try_push(&block, 1, &record(1000, 0), &[]));
        let ids = drained(&block);
        assert_eq!(ids.len(), LANE_CAPACITY + 1);
        assert_eq!(ids[..LANE_CAPACITY], (0..LANE_CAPACITY as u64).collect::<Vec<_>>()[..]);
        assert!(try_push(&block, 0, &record(999, 0), &[]));
        assert_eq!(drained(&block), [999]);
    }

    #[test]
    fn a_record_written_but_not_shown_stays_unseen_and_a_freed_lane_goes_on_after_its_shown_records() {
        let block = block();
        let lane = claim_lane(&block, 41).unwrap();
        assert!(try_push(&block, lane, &record(1, 0), &[]));
        unsafe { block.lanes[lane].records[1].get().write(CommandRecord { head: record(2, 0), text: [0; COMMAND_TEXT_MAX + 1] }) };
        let other = claim_lane(&block, 42).unwrap();
        assert!(try_push(&block, other, &record(3, 0), &[]));
        prune(&block, |owner| owner == 41);
        assert_eq!(drained(&block), [1, 3]);
        assert_eq!(claim_lane(&block, 43), Some(lane));
        assert!(try_push(&block, lane, &record(4, 0), &[]));
        assert_eq!(drained(&block), [4]);
    }

    #[test]
    fn records_an_owner_showed_without_setting_its_bit_run_once_its_lane_is_freed() {
        let block = block();
        let lane = claim_lane(&block, 41).unwrap();
        unsafe { block.lanes[lane].records[0].get().write(CommandRecord { head: record(1, 0), text: [0; COMMAND_TEXT_MAX + 1] }) };
        block.lanes[lane].producer.tail.store(1, Release);
        assert_eq!(drained(&block), Vec::<u64>::new());
        prune(&block, |_| true);
        assert_eq!(drained(&block), [1]);
    }

    #[cfg(windows)]
    fn shared_block() -> &'static CommandsBlock {
        let view = crate::mapping::create_view(&crate::names::commands_name(std::process::id()), std::mem::size_of::<CommandsBlock>()).unwrap();
        let block = unsafe { &*view.view.Value.cast::<CommandsBlock>() };
        std::mem::forget(view);
        init(block);
        block
    }

    /// Child-process entry of the test below, so `#[ignore]` keeps it out of the normal run.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn lane_holder() {
        use crate::holder;
        let Some(parent) = holder::parent() else { return };
        let block: &CommandsBlock = holder::map(&crate::names::commands_name(parent));
        let lane = claim_lane(block, crate::owner::this_process()).unwrap();
        assert!(try_push(block, lane, &record(1, 0), &[]));
        let half = &block.lanes[lane].records[block.lanes[lane].producer.tail.load(Relaxed) as usize];
        unsafe { (*half.get()).head.id = 2 };
        holder::hold(lane);
    }

    #[cfg(windows)]
    #[test]
    fn a_killed_producer_stops_neither_the_other_lanes_nor_the_game_and_its_lane_is_freed() {
        let block = shared_block();
        let (mut child, held) = crate::holder::spawn("commands::tests::lane_holder");
        child.kill().unwrap();
        child.wait().unwrap();
        let mine = claim_lane(block, crate::owner::this_process()).unwrap();
        assert!(try_push(block, mine, &record(3, 0), &[]));
        assert_eq!(drained(block), [1, 3]);
        prune(block, crate::owner::gone);
        assert_eq!(claim_lane(block, 99), Some(held));
        assert_eq!(drained(block), Vec::<u64>::new());
    }

    #[test]
    fn concurrent_producers_deliver_every_record_once_in_each_producers_order() {
        const PRODUCERS: u64 = 8;
        const EACH: u64 = 20_000;
        let block = block();
        let raw = (&*block as *const CommandsBlock) as usize;
        std::thread::scope(|scope| {
            for producer in 0..PRODUCERS {
                scope.spawn(move || {
                    let block = unsafe { &*(raw as *const CommandsBlock) };
                    let lane = claim_lane(block, producer + 1).unwrap();
                    for index in 0..EACH {
                        while !try_push(block, lane, &record(producer << 32 | index, 0), &[]) {
                            std::thread::yield_now();
                        }
                    }
                });
            }
            let consumer = unsafe { &*(raw as *const CommandsBlock) };
            let mut next = [0u64; PRODUCERS as usize];
            let mut records = Vec::new();
            let mut seen = 0;
            while seen < PRODUCERS * EACH {
                records.clear();
                drain(consumer, &mut records);
                for record in &records {
                    let (producer, index) = ((record.id >> 32) as usize, record.id & u64::from(u32::MAX));
                    assert_eq!(index, next[producer], "producer {producer} out of order, lost or doubled");
                    next[producer] += 1;
                }
                seen += records.len() as u64;
                if records.is_empty() {
                    std::thread::yield_now();
                }
            }
        });
        assert_eq!(drained(&block), Vec::<u64>::new());
    }

    #[test]
    fn results_carry_their_id_and_an_overwritten_id_reads_expired() {
        let block = block();
        assert_eq!(read_result(&block, 7), Lookup::Unknown);
        block.next_id.store(7, Relaxed);
        assert_eq!(read_result(&block, 7), Lookup::Pending);
        assert_eq!(read_result(&block, 0), Lookup::Unknown);
        assert_eq!(read_result(&block, 8), Lookup::Unknown);
        publish_result(&block, 7, Ok(()), 42);
        assert_eq!(read_result(&block, 7), Lookup::Kept(Outcome { state: outcome::OK, frame: 42, refusal: None }));
        let overwritten = 7 + RESULT_RING_CAPACITY as u64;
        block.next_id.store(overwritten, Relaxed);
        assert_eq!(read_result(&block, overwritten), Lookup::Pending);
        publish_result(&block, overwritten, Err(Refusal::UnitGone), 50);
        assert_eq!(read_result(&block, 7), Lookup::Expired);
        assert_eq!(
            read_result(&block, overwritten),
            Lookup::Kept(Outcome { state: outcome::NOT_EXECUTED, frame: 50, refusal: Some(Refusal::UnitGone) })
        );
    }

    #[test]
    fn an_older_result_published_late_keeps_the_newer_one() {
        let block = block();
        let newer = 7 + RESULT_RING_CAPACITY as u64;
        block.next_id.store(newer, Relaxed);
        publish_result(&block, newer, Err(Refusal::LaneFull), 0);
        publish_result(&block, 7, Ok(()), 42);
        assert_eq!(read_result(&block, 7), Lookup::Expired);
        assert_eq!(
            read_result(&block, newer),
            Lookup::Kept(Outcome { state: Refusal::LaneFull.state(), frame: 0, refusal: Some(Refusal::LaneFull) })
        );
    }

    #[test]
    fn a_result_read_while_its_slot_is_rewritten_is_never_another_ids() {
        let block = block();
        const ROUNDS: u64 = 60_000;
        block.next_id.store(ROUNDS * RESULT_RING_CAPACITY as u64, Relaxed);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for round in 1..ROUNDS {
                    publish_result(&block, round * RESULT_RING_CAPACITY as u64, Ok(()), round as u32);
                }
            });
            for _ in 0..ROUNDS {
                let id = block.results[0].id.load(Relaxed);
                if let Lookup::Kept(ended) = read_result(&block, id) {
                    assert_eq!(u64::from(ended.frame), id / RESULT_RING_CAPACITY as u64);
                }
            }
        });
    }

    #[test]
    fn a_record_without_a_frame_runs_in_any_match_and_one_with_a_frame_only_in_its_own() {
        let move_command = UnitCommand { kind: command::command_kind::MOVE, units: &[1], ..UnitCommand::default() };
        let unbound = head_of(1, None, &move_command).unwrap();
        assert!(runs_in(&unbound, 4) && runs_in(&unbound, 5));
        assert_eq!(unbound.game_frame, 0);
        let bound = head_of(2, Some(CommandBasis { match_id: 4, game_frame: 90 }), &move_command).unwrap();
        assert!(runs_in(&bound, 4) && !runs_in(&bound, 5));
        assert_eq!(unit_command(&bound, move_command.text), move_command);
    }

    #[test]
    fn records_and_commands_convert_without_loss() {
        let command = UnitCommand {
            kind: command::command_kind::GATHER,
            queued: true,
            keep_selection: true,
            as_group: true,
            type_id: 9,
            slot: 2,
            x: 30,
            y: 40,
            target: 5,
            width: 6,
            height: 7,
            shades: 0x0102_0304_0506_0708,
            units: &[1, 2, 3],
            text: &[],
        };
        let basis = Some(CommandBasis { game_frame: 900, match_id: 3 });
        let record = head_of(11, basis, &command).unwrap();
        assert_eq!((record.id, record.flags, record.unit_count), (11, 15, 3));
        assert_eq!(unit_command(&record, command.text), command);
        assert_eq!((record.game_frame, record.match_id), (900, 3));
        let mut oversized = command;
        let too_many: Vec<u64> = (1..=COMMAND_MAX_UNITS as u64 + 1).collect();
        oversized.units = &too_many;
        assert_eq!(head_of(12, basis, &oversized).err(), Some(Refusal::TooManyUnits));
    }

    #[test]
    fn text_travels_nul_terminated_up_to_its_limit() {
        let longest = vec![b'a'; COMMAND_TEXT_MAX];
        let command = UnitCommand { kind: command::game_command_kind::PRINT_TEXT, text: &longest, ..UnitCommand::default() };
        let block = block();
        let head = head_of(1, None, &command).unwrap();
        assert!(try_push(&block, 0, &head, command.text));
        let raw = unsafe { std::slice::from_raw_parts((*block.lanes[0].records[0].get()).text.as_ptr(), COMMAND_TEXT_MAX + 1) };
        assert_eq!(raw[COMMAND_TEXT_MAX], 0);
        let mut records = Vec::new();
        drain(&block, &mut records);
        assert_eq!(unit_command(&records[0], &records[0].text).text, longest);
        let short = UnitCommand { text: b"gg", ..command.clone() };
        let head = head_of(2, None, &short).unwrap();
        for _ in 0..LANE_CAPACITY {
            records.clear();
            assert!(try_push(&block, 0, &head, short.text));
            drain(&block, &mut records);
            assert_eq!(records[0].text, b"gg");
        }
        let over = vec![b'a'; COMMAND_TEXT_MAX + 1];
        let too_long = UnitCommand { text: &over, ..command };
        assert_eq!(head_of(3, None, &too_long).err(), Some(Refusal::TextLength));
    }
}
