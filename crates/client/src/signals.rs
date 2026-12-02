//! A session's side of the signal block a game's in-game DLL shares: its place, the event kinds it follows and the line
//! it reads them from, the sounds it hands over in mappings of its own, its rules on the game's sounds, and its plays.

use std::mem::size_of;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};

use bwrapi_engine::events::GameEvent;
use bwrapi_protocol::mapping::{create_view, open_view, View};
use bwrapi_protocol::names::{signals_name, signals_sound_name, signals_wake_name};
use bwrapi_protocol::owner::{claim, this_process};
use bwrapi_protocol::signals::{
    play_action, LineReader, Play, RuleEntry, SignalBlock, SignalPlace, SoundEntry, RULES, SIGNALS_VERSION, SOUNDS, SOUND_DATA,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Memory::FILE_MAP_ALL_ACCESS;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, OpenEventW, SetEvent, EVENT_MODIFY_STATE};

#[derive(Debug, PartialEq, Eq)]
pub enum SignalsError {
    /// The game runs no in-game DLL that serves the block.
    NoDll,
    /// Its in-game DLL is of another build.
    OtherBuild,
    /// Every place is held by a running program.
    Full,
}

struct Handed {
    entry: SoundEntry,
    _bytes: View,
}

pub struct Signals {
    _block: View,
    block: *const SignalBlock,
    place: usize,
    pid: u32,
    wake: HANDLE,
    reader: LineReader,
    sounds: Vec<Handed>,
    rules: Vec<RuleEntry>,
    next_voice: u32,
}

// The block is shared memory reached through its atomics, and the event handle any thread may use.
unsafe impl Send for Signals {}

static TOKEN: AtomicU32 = AtomicU32::new(0);

fn token() -> u32 {
    loop {
        let token = TOKEN.fetch_add(1, Relaxed).wrapping_add(1);
        if token != 0 {
            return token;
        }
    }
}

impl Signals {
    pub fn open(pid: u32) -> Result<Self, SignalsError> {
        let view = open_view(&signals_name(pid), FILE_MAP_ALL_ACCESS, size_of::<SignalBlock>()).ok_or(SignalsError::NoDll)?;
        let block = view.view.Value.cast::<SignalBlock>().cast_const();
        let shared = unsafe { &*block };
        if shared.version.load(Acquire) != SIGNALS_VERSION {
            return Err(SignalsError::OtherBuild);
        }
        let place = claim(shared.places.iter().map(|place| &place.owner), this_process()).ok_or(SignalsError::Full)?;
        let wake = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, signals_wake_name(pid).as_ptr()) };
        if wake == 0 {
            shared.places[place].owner.store(0, Release);
            return Err(SignalsError::NoDll);
        }
        let reader = LineReader::new(&shared.places[place].line);
        Ok(Self { _block: view, block, place, pid, wake, reader, sounds: Vec::new(), rules: Vec::new(), next_voice: 0 })
    }

    fn own_place(&self) -> &SignalPlace {
        unsafe { &(*self.block).places[self.place] }
    }

    fn ring_wake(&self) {
        unsafe { SetEvent(self.wake) };
    }

    /// Follows the kinds of `mask` from now on; the line keeps what it held.
    pub fn subscribe(&mut self, mask: u64) {
        if self.own_place().events.swap(mask, AcqRel) == 0 && mask != 0 {
            self.reader = LineReader::new(&self.own_place().line);
        }
        self.ring_wake();
    }

    pub fn poll(&mut self, out: &mut [GameEvent]) -> (usize, u64) {
        let line = unsafe { &(*self.block).places[self.place].line };
        self.reader.read(line, out)
    }

    fn write_tables(&self) {
        let sounds: Vec<SoundEntry> = self.sounds.iter().map(|handed| handed.entry).collect();
        self.own_place().write_tables(&sounds, &self.rules);
        self.ring_wake();
    }

    /// Hands over the WAV file `bytes` as the sound `number`, or (`None`) drops it.
    pub fn sound(&mut self, number: u32, bytes: Option<&[u8]>) -> Result<(), &'static str> {
        let Some(bytes) = bytes else {
            self.sounds.retain(|handed| handed.entry.number != number);
            self.write_tables();
            return Ok(());
        };
        bwrapi_protocol::wave::parse(bytes)?;
        let length = u32::try_from(bytes.len()).map_err(|_| "the sound is larger than 4 GiB")?;
        let replaced = self.sounds.iter().position(|handed| handed.entry.number == number);
        if replaced.is_none() && self.sounds.len() >= SOUNDS {
            return Err("the session holds 256 sounds: remove one first");
        }
        let token = token();
        let holder = unsafe { GetCurrentProcessId() };
        let view =
            create_view(&signals_sound_name(self.pid, holder, token), SOUND_DATA + bytes.len()).ok_or("not enough memory for a copy of the sound")?;
        unsafe {
            let base = view.view.Value.cast::<u8>();
            base.cast::<u64>().write(bytes.len() as u64);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(SOUND_DATA), bytes.len());
        }
        let handed = Handed { entry: SoundEntry { number, token, bytes: length, reserved: 0 }, _bytes: view };
        match replaced {
            Some(at) => self.sounds[at] = handed,
            None => self.sounds.push(handed),
        }
        self.write_tables();
        Ok(())
    }

    pub fn has_sound(&self, number: u32) -> bool {
        self.sounds.iter().any(|handed| handed.entry.number == number)
    }

    /// Queues a play of the sound `number`; the voice number the session gave it.
    pub fn play(&mut self, number: u32, volume: f32, pan: f32, flags: u32) -> Result<u32, &'static str> {
        if !self.has_sound(number) {
            return Err("the session has no sound of that number");
        }
        self.next_voice = bwrapi_protocol::signals::next_voice(self.next_voice);
        let play = Play { voice: self.next_voice, sound: number, volume, pan, flags, action: play_action::PLAY };
        self.own_place().queue_play(&play);
        self.ring_wake();
        Ok(self.next_voice)
    }

    /// Stops the voice `voice`, or every voice of the session for `ALL_VOICES`.
    pub fn stop(&mut self, voice: u32) {
        self.own_place().queue_play(&Play { voice, action: play_action::STOP, ..Play::default() });
        self.ring_wake();
    }

    /// Sets the rule on the game sound `entry.game_sound`; an action of `NONE` clears it.
    pub fn rule(&mut self, entry: RuleEntry) -> Result<(), &'static str> {
        let known = self.rules.iter().position(|rule| rule.game_sound == entry.game_sound);
        match (known, entry.action) {
            (Some(at), bwrapi_protocol::signals::rule_action::NONE) => {
                self.rules.remove(at);
            }
            (None, bwrapi_protocol::signals::rule_action::NONE) => return Ok(()),
            (Some(at), _) => self.rules[at] = entry,
            (None, _) if self.rules.len() >= RULES => return Err("the session holds 256 rules: clear one first"),
            (None, _) => self.rules.push(entry),
        }
        self.write_tables();
        Ok(())
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        // The DLL frees the place; it may be another's already.
        if self.own_place().owner.load(Acquire) == this_process() {
            self.own_place().closed.store(1, Release);
            self.ring_wake();
        }
        unsafe { CloseHandle(self.wake) };
    }
}
