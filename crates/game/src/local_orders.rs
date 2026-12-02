//! Keeps orders the local player gives through the game's interface out of the game while BWAPI's UserInput flag is off,
//! and otherwise gives them to the screen selection after an order of this DLL selected other units, as BWAPI does.
//! A game timer on a control of this module looks at the queued packets after input events and before the turn is sent.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize};

use bwrapi_layout::bwgame::SELECTION_SLOTS;
use bwrapi_layout::packet::{self, EXTENDED_ORDER_FIRST, EXTENDED_ORDER_LAST};
use bwrapi_layout::{command_length, read_pointer, FunctionObject, Layout};
use bwrapi_memory::{InProcessMemory, ProcessMemory};

use crate::hook;

fn packet_length(packets: &[u8]) -> Option<usize> {
    let length = command_length(*packets.first()?, packets.get(1).copied().unwrap_or(0))?;
    (length <= packets.len()).then_some(length)
}

/// BWAPI's CommandFilter list; packets of the extended unit limits follow the ones they extend: selections pass, orders do not.
fn lets_through(packet: &[u8]) -> bool {
    match packet[0] {
        packet::HOTKEY => packet.get(1) == Some(&packet::HOTKEY_RECALL),
        packet::PLACE..=packet::ALLIANCE
        | packet::RIGHT_CLICK..=packet::STIM_PACK
        | packet::MERGE_DARK_ARCHON
        | EXTENDED_ORDER_FIRST..=EXTENDED_ORDER_LAST => false,
        _ => true,
    }
}

fn filter(packets: &mut [u8]) -> usize {
    let (mut from, mut to) = (0, 0);
    while let Some(length) = packet_length(&packets[from..]) {
        if lets_through(&packets[from..from + length]) {
            packets.copy_within(from..from + length, to);
            to += length;
        }
        from += length;
    }
    packets.copy_within(from.., to);
    to + packets.len() - from
}

/// The orders BWAPI sends the screen selection before, with the packets of the extended unit limits that follow them.
fn acts_on_selection(packet: &[u8]) -> bool {
    match packet[0] {
        packet::PLACE
        | packet::RIGHT_CLICK
        | packet::TARGET_ORDER
        | packet::CANCEL_CONSTRUCTION..=packet::STIM_PACK
        | packet::MERGE_DARK_ARCHON
        | EXTENDED_ORDER_FIRST..=EXTENDED_ORDER_LAST => true,
        packet::HOTKEY => packet.get(1).is_some_and(|kind| kind & packet::HOTKEY_RECALL == 0),
        _ => false,
    }
}

fn first_order(packets: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(length) = packet_length(&packets[from..]) {
        if acts_on_selection(&packets[from..from + length]) {
            return Some(from);
        }
        from += length;
    }
    None
}

static BLOCKED: AtomicBool = AtomicBool::new(false);
static TIMER_RAN: AtomicBool = AtomicBool::new(false);
/// Queue bytes this DLL put or looked at already, and the turn count they belong to; a sent turn starts the queue again.
static TRUSTED: AtomicUsize = AtomicUsize::new(0);
static TRUSTED_TURNS: AtomicU32 = AtomicU32::new(0);
/// An order of this DLL selected its units, which the screen does not show; until the two selections agree again.
static SELECTED_APART: AtomicBool = AtomicBool::new(false);

pub(crate) fn selected_apart() {
    SELECTED_APART.store(true, Relaxed);
}

pub(crate) fn set_blocked(blocked: bool) {
    BLOCKED.store(blocked, Release);
    TRUSTED.store(0, Relaxed);
}

fn queue(memory: &InProcessMemory, layout: &Layout) -> Option<(usize, *mut u32, usize, u32)> {
    let orders = layout.local_orders;
    let module = memory.main_module();
    let length_at = module.range_address(orders.outgoing_length, 4)?;
    let buffer = module.range_address(orders.outgoing_buffer, 1)?;
    let turns_at = module.range_address(layout.scalars.turn_send_count_offset, 4)?;
    let mut raw = [0; 4];
    memory.read_into(turns_at, &mut raw).ok()?;
    let turns = u32::from_le_bytes(raw);
    memory.read_into(length_at, &mut raw).ok()?;
    Some((buffer, length_at as *mut u32, u32::from_le_bytes(raw) as usize, turns))
}

/// The packets the interface queued since this DLL last put or looked at the queue.
fn fresh(memory: &InProcessMemory, layout: &Layout) -> Option<(&'static mut [u8], *mut u32, usize)> {
    let (buffer, length_at, length, turns) = queue(memory, layout)?;
    let trusted = if turns == TRUSTED_TURNS.load(Relaxed) { TRUSTED.load(Relaxed) } else { 0 };
    let trusted = if length < trusted { 0 } else { trusted };
    let packets = unsafe { std::slice::from_raw_parts_mut((buffer + trusted) as *mut u8, length - trusted) };
    Some((packets, length_at, trusted))
}

/// The screen selection while an order of this DLL has left the game with another one.
fn unsent_selection(memory: &InProcessMemory, layout: &Layout) -> Option<Vec<usize>> {
    if !SELECTED_APART.load(Relaxed) {
        return None;
    }
    let selection = layout.selection;
    let places = |rva| {
        let mut raw = [0u8; SELECTION_SLOTS * 8];
        let address = memory.main_module().range_address(rva, SELECTION_SLOTS * layout.pointer_bytes)?;
        memory.read_into(address, &mut raw[..SELECTION_SLOTS * layout.pointer_bytes]).ok()?;
        Some(raw)
    };
    let shown = places(selection.ui_table)?;
    if shown == places(selection.sent)? {
        SELECTED_APART.store(false, Relaxed);
        return None;
    }
    let shown: Vec<usize> = (0..SELECTION_SLOTS)
        .filter_map(|place| read_pointer(&shown, place * layout.pointer_bytes, layout.pointer_bytes))
        .filter(|unit| *unit != 0)
        .collect();
    (!shown.is_empty()).then_some(shown)
}

pub(crate) fn review(memory: &InProcessMemory, layout: &Layout) {
    if BLOCKED.load(Acquire) {
        let Some((packets, length_at, trusted)) = fresh(memory, layout) else { return };
        let kept = filter(packets);
        if kept != packets.len() {
            unsafe { std::ptr::write_volatile(length_at, (trusted + kept) as u32) };
        }
    } else if let Some(shown) = unsent_selection(memory, layout) {
        let Some((packets, length_at, trusted)) = fresh(memory, layout) else { return };
        if let Some(order) = first_order(packets) {
            let orders = packets[order..].to_vec();
            unsafe {
                std::ptr::write_volatile(length_at, (trusted + order) as u32);
                put_after_selection(memory, layout, &shown, &orders);
            }
        }
    } else {
        return;
    }
    trust(memory, layout);
}

/// The game's own calls queue the selection and then the orders again, as its interface does.
unsafe fn put_after_selection(memory: &InProcessMemory, layout: &Layout, shown: &[usize], orders: &[u8]) {
    layout.commands.select_units.at(memory.main_module().base_address)(shown.len() as u32, shown.as_ptr());
    let mut rest = orders;
    while let Some(length) = packet_length(rest) {
        crate::commands::enqueue(memory, layout, &rest[..length]);
        rest = &rest[length..];
    }
    if !rest.is_empty() {
        crate::commands::enqueue(memory, layout, rest);
    }
}

pub(crate) fn trust(memory: &InProcessMemory, layout: &Layout) {
    if let Some((_, _, length, turns)) = queue(memory, layout) {
        TRUSTED.store(length, Relaxed);
        TRUSTED_TURNS.store(turns, Relaxed);
    }
}

/// A due time always in the past makes the timer run in every round of events.
pub(crate) fn check_timer(memory: &InProcessMemory, layout: &Layout) {
    if TIMER_RAN.swap(false, Relaxed) || !BLOCKED.load(Acquire) && unsent_selection(memory, layout).is_none() {
        return;
    }
    set_timer(memory, layout);
}

const TIMER_ID: usize = 0x4257;
const ALWAYS_DUE: u32 = u32::MAX;
static CONTROL: [AtomicUsize; 0x20] = [const { AtomicUsize::new(0) }; 0x20];

unsafe extern "C" fn timer_event(_control: usize, _event: usize) -> u32 {
    TIMER_RAN.store(true, Relaxed);
    if let Some((memory, layout)) = hook::game_state() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| review(memory, layout)));
    }
    1
}

pub(super) fn set_timer(memory: &InProcessMemory, layout: &Layout) {
    let control = CONTROL.as_ptr() as usize;
    CONTROL[layout.dialogs.control_event.offset / size_of::<usize>()].store(timer_event as *const () as usize, Relaxed);
    let set_timer = unsafe { layout.local_orders.set_timer.at(memory.main_module().base_address) };
    unsafe { set_timer(control, TIMER_ID, ALWAYS_DUE, FunctionObject::NONE) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_bwapi_lets_through_and_drops_the_orders() {
        let right_click = [packet::RIGHT_CLICK, 1, 2, 3, 4, 5, 6, 7, 8, 0];
        let select = [packet::SELECT, 2, 1, 0, 2, 0];
        let select_extended = [packet::SELECT_EXTENDED, 1, 1, 0, 0, 0];
        let hotkey_recall = [packet::HOTKEY, packet::HOTKEY_RECALL, 3];
        let hotkey_assign = [packet::HOTKEY, packet::HOTKEY_ASSIGN, 3];
        let stop = [packet::STOP, 0];
        let extended_click = [EXTENDED_ORDER_FIRST; 12];
        let pause = [packet::PAUSE];
        let keep_alive = [0x05];
        let mut packets: Vec<u8> =
            [&right_click[..], &select, &stop, &hotkey_recall, &hotkey_assign, &select_extended, &extended_click, &pause, &keep_alive].concat();
        let left = filter(&mut packets);
        assert_eq!(&packets[..left], [&select[..], &hotkey_recall, &select_extended, &pause, &keep_alive].concat().as_slice());
    }

    #[test]
    fn the_first_order_is_the_first_packet_bwapi_sends_the_selection_before() {
        let select_extended = [packet::SELECT_EXTENDED, 1, 1, 0, 0, 0];
        let hotkey_recall = [packet::HOTKEY, packet::HOTKEY_RECALL, 3];
        let hotkey_assign = [packet::HOTKEY, packet::HOTKEY_ASSIGN, 3];
        let hotkey_add = [packet::HOTKEY, packet::HOTKEY_APPEND, 3];
        let stop = [packet::STOP, 0];
        let extended_click = [EXTENDED_ORDER_FIRST; 12];
        let pause_and_resume = [packet::PAUSE, packet::RESUME];
        let before = [&select_extended[..], &hotkey_recall, &pause_and_resume].concat();
        assert_eq!(first_order(&before), None);
        for order in [&hotkey_assign[..], &hotkey_add, &stop, &extended_click] {
            assert_eq!(first_order(&[&before[..], order, &select_extended].concat()), Some(before.len()));
        }
    }

    #[test]
    fn a_packet_it_cannot_measure_stays_with_all_after_it() {
        let mut packets = vec![packet::STOP, 0, 0x00, packet::STOP, 0];
        let left = filter(&mut packets);
        assert_eq!(&packets[..left], [0x00, packet::STOP, 0]);
        let mut packets = vec![packet::STOP, 0, packet::RIGHT_CLICK, 1, 2];
        let left = filter(&mut packets);
        assert_eq!(&packets[..left], [packet::RIGHT_CLICK, 1, 2]);
    }

    #[test]
    fn lengths_follow_the_selection_counts() {
        assert_eq!(packet_length(&[packet::SELECT, 12]), None);
        let mut packet = vec![packet::SELECT_ADD, 3];
        packet.extend_from_slice(&[0; 6]);
        assert_eq!(packet_length(&packet), Some(8));
        let mut packet = vec![packet::DESELECT_EXTENDED, 2];
        packet.extend_from_slice(&[0; 8]);
        assert_eq!(packet_length(&packet), Some(10));
    }
}
