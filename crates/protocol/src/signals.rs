//! What a session of another process and the in-game DLL share for game events and sounds. The DLL makes one block
//! (`SignalBlock`) with a place per session; a session takes a place as it takes a command lane (see `owner`), names the
//! event kinds it follows, lists the sounds it hands over and the rules it sets on the game's own sounds under a sequence
//! number (`SignalPlace::tables`), and queues its plays and stops in a ring; the DLL writes the events of the session's
//! kinds to the place's line (`EventLine`). Neither side waits for the other: a line or ring the reader did not empty in
//! time loses its oldest entries, and the reader counts them.

use std::cell::UnsafeCell;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{fence, AtomicU32, AtomicU64};

use bwrapi_engine::events::GameEvent;
use bwrapi_engine::layout_of;
use bwrapi_engine::shape::Shape;

pub const PLACES: usize = 16;
pub const LINE_EVENTS: usize = 1024;
pub const PLAYS: usize = 256;
pub const SOUNDS: usize = 256;
pub const RULES: usize = 256;
/// Where a sound mapping's bytes start after their length.
pub const SOUND_DATA: usize = 64;

/// Raised by hand when the protocol changes while the shape below does not.
const PROTOCOL: usize = 2;

pub const SIGNALS_VERSION: u32 = Shape::START
    .number(PROTOCOL)
    .numbers(&[PLACES, LINE_EVENTS, PLAYS, SOUNDS, RULES, SOUND_DATA])
    .numbers(layout_of!(SignalBlock: version, places))
    .numbers(layout_of!(SignalPlace: owner, closed, tables, events, plays_written, plays, sound_count, rule_count, sounds, rules, line))
    .numbers(layout_of!(GameEvent: size, kind, match_id, game_frame, unit, other_unit, player, other_player, type_id, value, x, y))
    .numbers(layout_of!(LineEntry: seq, event))
    .numbers(layout_of!(EventLine: written, entries))
    .numbers(layout_of!(Play: voice, sound, volume, pan, flags, action))
    .numbers(layout_of!(PlayEntry: seq, play))
    .numbers(layout_of!(SoundEntry: number, token, bytes))
    .numbers(layout_of!(RuleEntry: game_sound, action, value, sound))
    .version();

/// Made by the in-game DLL as `Local\bwrapi_game_signals_<pid>`.
#[repr(C, align(64))]
pub struct SignalBlock {
    pub version: AtomicU32,
    pub places: [SignalPlace; PLACES],
}

#[repr(C, align(64))]
pub struct SignalPlace {
    /// The holder (see `owner`); 0 when free.
    pub owner: AtomicU64,
    /// 1 once the holder closed the session.
    pub closed: AtomicU32,
    /// Odd while the holder writes `sounds` and `rules`, raised by two for each change.
    pub tables: AtomicU32,
    /// Bit `1 << kind` for each event kind the holder follows.
    pub events: AtomicU64,
    pub plays_written: AtomicU64,
    pub plays: [PlayEntry; PLAYS],
    pub sound_count: AtomicU32,
    pub rule_count: AtomicU32,
    pub sounds: [UnsafeCell<SoundEntry>; SOUNDS],
    pub rules: [UnsafeCell<RuleEntry>; RULES],
    pub line: EventLine,
}

unsafe impl Sync for SignalPlace {}

impl SignalPlace {
    /// Before the place is freed, so the next holder finds it as new.
    pub fn reset(&self) {
        self.closed.store(0, Relaxed);
        self.events.store(0, Relaxed);
        self.plays_written.store(0, Relaxed);
        self.sound_count.store(0, Relaxed);
        self.rule_count.store(0, Relaxed);
        // A holder that died inside `write_tables` left the number odd: the next holder starts from an even one.
        self.tables.store((self.tables.load(Relaxed) + 2) & !1, Release);
    }

    /// The holder's side: writes the tables under the sequence number.
    pub fn write_tables(&self, sounds: &[SoundEntry], rules: &[RuleEntry]) {
        let (sounds, rules) = (&sounds[..sounds.len().min(SOUNDS)], &rules[..rules.len().min(RULES)]);
        self.tables.fetch_add(1, Relaxed);
        fence(Release);
        for (slot, entry) in self.sounds.iter().zip(sounds) {
            unsafe { slot.get().write_volatile(*entry) };
        }
        for (slot, entry) in self.rules.iter().zip(rules) {
            unsafe { slot.get().write_volatile(*entry) };
        }
        self.sound_count.store(sounds.len() as u32, Relaxed);
        self.rule_count.store(rules.len() as u32, Relaxed);
        self.tables.fetch_add(1, Release);
    }

    /// The DLL's side: the tables as the holder wrote them last, with their sequence number; `None` while it writes.
    pub fn read_tables(&self) -> Option<(u32, Vec<SoundEntry>, Vec<RuleEntry>)> {
        let before = self.tables.load(Acquire);
        if before % 2 == 1 {
            return None;
        }
        let sounds = (0..(self.sound_count.load(Relaxed) as usize).min(SOUNDS)).map(|at| unsafe { self.sounds[at].get().read_volatile() }).collect();
        let rules = (0..(self.rule_count.load(Relaxed) as usize).min(RULES)).map(|at| unsafe { self.rules[at].get().read_volatile() }).collect();
        fence(Acquire);
        (self.tables.load(Relaxed) == before).then_some((before, sounds, rules))
    }
}

/// `Play::action` values.
pub mod play_action {
    pub const PLAY: u32 = 1;
    /// Stops the voice `voice`, or every voice of the session for [`super::ALL_VOICES`].
    pub const STOP: u32 = 2;
}

/// The voice number that names every voice of a session; voices are numbered from 1 and never take it.
pub const ALL_VOICES: u32 = u32::MAX;

/// The voice number after `last`, 0 before the first.
pub const fn next_voice(last: u32) -> u32 {
    last % (ALL_VOICES - 1) + 1
}

/// `Play::flags` bits.
pub mod play_flag {
    pub const LOOP: u32 = 1;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Play {
    pub voice: u32,
    pub sound: u32,
    pub volume: f32,
    pub pan: f32,
    pub flags: u32,
    pub action: u32,
}

#[repr(C)]
pub struct PlayEntry {
    pub seq: AtomicU64,
    pub play: UnsafeCell<Play>,
}

impl SignalPlace {
    /// The holder queues a play or a stop; one holder writes a place's ring.
    pub fn queue_play(&self, play: &Play) {
        let at = self.plays_written.load(Relaxed);
        let entry = &self.plays[at as usize % PLAYS];
        entry.seq.store(0, Relaxed);
        fence(Release);
        unsafe { entry.play.get().write_volatile(*play) };
        entry.seq.store(at + 1, Release);
        self.plays_written.store(at + 1, Release);
    }

    /// The plays queued since `next`, oldest first; `next` moves past them. A play the holder wrote over before it was
    /// taken is skipped.
    pub fn take_plays(&self, next: &mut u64, mut take: impl FnMut(Play)) {
        let written = self.plays_written.load(Acquire);
        if written.saturating_sub(*next) > PLAYS as u64 {
            *next = written - PLAYS as u64;
        }
        while *next < written {
            let entry = &self.plays[*next as usize % PLAYS];
            let before = entry.seq.load(Acquire);
            let play = unsafe { entry.play.get().read_volatile() };
            fence(Acquire);
            let number = *next;
            *next += 1;
            if before == number + 1 && entry.seq.load(Relaxed) == before {
                take(play);
            }
        }
    }
}

/// A sound the holder hands over: its number and the token naming the mapping that holds its bytes (`SOUND_DATA` on,
/// after a `u64` length).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SoundEntry {
    pub number: u32,
    pub token: u32,
    pub bytes: u32,
    pub reserved: u32,
}

/// `RuleEntry::action` values.
pub mod rule_action {
    pub const NONE: u32 = 0;
    pub const MUTE: u32 = 1;
    pub const VOLUME: u32 = 2;
    pub const REPLACE: u32 = 3;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RuleEntry {
    pub game_sound: u32,
    pub action: u32,
    pub value: f32,
    pub sound: u32,
}

#[repr(C)]
pub struct LineEntry {
    pub seq: AtomicU64,
    pub event: UnsafeCell<GameEvent>,
}

/// The events one writer at a time queues for one reader.
#[repr(C, align(64))]
pub struct EventLine {
    pub written: AtomicU64,
    pub entries: [LineEntry; LINE_EVENTS],
}

unsafe impl Sync for EventLine {}

impl EventLine {
    pub fn push(&self, event: &GameEvent) {
        let at = self.written.load(Relaxed);
        let entry = &self.entries[at as usize % LINE_EVENTS];
        entry.seq.store(0, Relaxed);
        fence(Release);
        unsafe { entry.event.get().write_volatile(*event) };
        entry.seq.store(at + 1, Release);
        self.written.store(at + 1, Release);
    }
}

/// The reader's place in a line.
pub struct LineReader {
    next: u64,
}

impl LineReader {
    /// Reads the events that come from now on.
    pub fn new(line: &EventLine) -> Self {
        Self { next: line.written.load(Acquire) }
    }

    /// Takes up to `out.len()` events in order: the count, and the events lost before them.
    pub fn read(&mut self, line: &EventLine, out: &mut [GameEvent]) -> (usize, u64) {
        let (mut count, mut lost) = (0, 0);
        while count < out.len() {
            let written = line.written.load(Acquire);
            if self.next >= written {
                break;
            }
            if written - self.next > LINE_EVENTS as u64 {
                lost += written - LINE_EVENTS as u64 - self.next;
                self.next = written - LINE_EVENTS as u64;
            }
            let entry = &line.entries[self.next as usize % LINE_EVENTS];
            let before = entry.seq.load(Acquire);
            let event = unsafe { entry.event.get().read_volatile() };
            fence(Acquire);
            let number = self.next;
            self.next += 1;
            if before != number + 1 || entry.seq.load(Relaxed) != before {
                lost += 1;
                continue;
            }
            out[count] = event;
            count += 1;
        }
        (count, lost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zeroed<T>() -> Box<T> {
        unsafe { Box::<T>::new_zeroed().assume_init() }
    }

    fn event(kind: u32) -> GameEvent {
        GameEvent::new(kind, 1, 2)
    }

    #[test]
    fn the_blocks_have_one_layout_in_both_bit_widths() {
        assert_eq!(std::mem::size_of::<GameEvent>(), 56);
        assert_eq!(std::mem::size_of::<LineEntry>(), 64);
        assert_eq!(std::mem::size_of::<PlayEntry>(), 32);
        assert_eq!(std::mem::offset_of!(SignalPlace, plays), 32);
        assert_eq!(std::mem::size_of::<SignalPlace>() % 64, 0);
    }

    #[test]
    fn a_line_reader_takes_events_in_order_and_counts_the_ones_it_lost() {
        let line = zeroed::<EventLine>();
        let mut reader = LineReader::new(&line);
        let mut out = [GameEvent::default(); 8];
        assert_eq!(reader.read(&line, &mut out), (0, 0));
        for kind in 0..3 {
            line.push(&event(kind));
        }
        assert_eq!(reader.read(&line, &mut out), (3, 0));
        assert_eq!(out[..3].iter().map(|event| event.kind).collect::<Vec<_>>(), [0, 1, 2]);
        for kind in 0..LINE_EVENTS as u32 + 10 {
            line.push(&event(kind));
        }
        assert_eq!(reader.read(&line, &mut out), (8, 10));
        assert_eq!(out[0].kind, 10);
    }

    #[test]
    fn plays_come_out_once_in_order_and_an_overrun_ring_skips_to_its_oldest() {
        let place = zeroed::<SignalPlace>();
        let mut next = 0;
        for voice in 1..=3 {
            place.queue_play(&Play { voice, action: play_action::PLAY, ..Play::default() });
        }
        let mut taken = Vec::new();
        place.take_plays(&mut next, |play| taken.push(play.voice));
        place.take_plays(&mut next, |play| taken.push(play.voice));
        assert_eq!(taken, [1, 2, 3]);
        for voice in 0..PLAYS as u32 + 5 {
            place.queue_play(&Play { voice, ..Play::default() });
        }
        taken.clear();
        place.take_plays(&mut next, |play| taken.push(play.voice));
        assert_eq!((taken.len(), taken[0]), (PLAYS, 5));
    }

    #[test]
    fn tables_read_back_as_written_and_not_while_written() {
        let place = zeroed::<SignalPlace>();
        let sounds = [SoundEntry { number: 3, token: 9, bytes: 44, reserved: 0 }];
        let rules = [RuleEntry { game_sound: 17, action: rule_action::REPLACE, value: 0.5, sound: 3 }];
        place.write_tables(&sounds, &rules);
        let (seq, read_sounds, read_rules) = place.read_tables().unwrap();
        assert_eq!((seq, read_sounds.as_slice(), read_rules.as_slice()), (2, &sounds[..], &rules[..]));
        place.tables.fetch_add(1, Relaxed);
        assert!(place.read_tables().is_none(), "a holder inside its write");
        place.reset();
        let (seq, sounds, rules) = place.read_tables().expect("a reset place reads again");
        assert_eq!((seq % 2, sounds.len(), rules.len()), (0, 0, 0));
    }
}
