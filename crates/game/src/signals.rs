//! The in-game DLL's side of the signal block: a thread follows each place a session of another process holds and
//! passes what it names, under an owner of its own, to where the game's own sessions put theirs: the event kinds it
//! follows, the sounds it handed over, its rules on the game's sounds and the plays it queued. The session's end, or its
//! process's, takes them out again.

use std::mem::size_of;
use std::ptr::null;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bwrapi_protocol::mapping::{create_view, open_view};
use bwrapi_protocol::names::{signals_name, signals_sound_name, signals_wake_name};
use bwrapi_protocol::signals::{
    play_action, play_flag, rule_action, RuleEntry, SignalBlock, SignalPlace, SoundEntry, PLACES, SIGNALS_VERSION, SOUND_DATA,
};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::FILE_MAP_READ;
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, WaitForSingleObject};

use crate::sound::{self, Rule};

static STARTED: OnceLock<bool> = OnceLock::new();
/// A pass even without a wake, for the holders that went without closing.
const LOOK_EVERY_MS: u32 = 100;
const GONE_EVERY: Duration = Duration::from_secs(1);

/// Makes the block and starts the thread that serves it, once per process: a second server would follow each place
/// twice.
pub(crate) fn start() -> bool {
    *STARTED.get_or_init(make)
}

fn make() -> bool {
    let pid = unsafe { GetCurrentProcessId() };
    let Some(view) = create_view(&signals_name(pid), size_of::<SignalBlock>()) else { return false };
    let block: &'static SignalBlock = unsafe { &*view.view.Value.cast::<SignalBlock>() };
    std::mem::forget(view);
    let wake = unsafe { CreateEventW(null(), 0, 0, signals_wake_name(pid).as_ptr()) };
    if wake == 0 {
        return false;
    }
    for place in &block.places {
        place.reset();
        place.owner.store(0, Relaxed);
    }
    block.version.store(SIGNALS_VERSION, Release);
    let wake = wake as usize;
    std::thread::Builder::new().name("bwrapi-signals".to_owned()).spawn(move || serve(block, wake as HANDLE)).is_ok()
}

pub(crate) fn started() -> bool {
    STARTED.get().copied().unwrap_or(false)
}

fn serve(block: &'static SignalBlock, wake: HANDLE) {
    let mut held: Vec<Option<Held>> = (0..PLACES).map(|_| None).collect();
    loop {
        unsafe { WaitForSingleObject(wake, LOOK_EVERY_MS) };
        for (place, held) in block.places.iter().zip(held.iter_mut()) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| follow(place, held)));
        }
    }
}

/// A place a session of another process holds.
struct Held {
    holder: u64,
    /// The owner its events, sounds and rules go by in this process: the address of a box it holds.
    key: Box<u64>,
    tables: Option<u32>,
    events: u64,
    plays: u64,
    sounds: Vec<SoundEntry>,
    looked_at: Instant,
}

impl Held {
    fn owner(&self) -> usize {
        std::ptr::addr_of!(*self.key) as usize
    }

    fn gone(&mut self) -> bool {
        if self.looked_at.elapsed() < GONE_EVERY {
            return false;
        }
        self.looked_at = Instant::now();
        bwrapi_protocol::owner::gone(self.holder)
    }

    fn end(self) {
        crate::events::remove(self.owner());
        sound::remove(self.owner());
    }

    fn sounds(&mut self, sounds: Vec<SoundEntry>) {
        let owner = self.owner();
        for old in self.sounds.iter().filter(|old| !sounds.iter().any(|entry| entry.number == old.number)) {
            let _ = sound::set_sound(owner, old.number, None);
        }
        for entry in sounds.iter().filter(|entry| !self.sounds.contains(entry)) {
            let _ = sound::set_sound(owner, entry.number, read_sound(self.holder as u32, entry).as_deref());
        }
        self.sounds = sounds;
    }
}

/// The bytes of a sound a holder handed over; `None` for a length past the largest sound, and when its mapping is gone
/// or holds another length.
fn read_sound(holder: u32, entry: &SoundEntry) -> Option<Vec<u8>> {
    let pid = unsafe { GetCurrentProcessId() };
    let length = entry.bytes as usize;
    if length > bwrapi_protocol::wave::MOST_BYTES {
        return None;
    }
    let view = open_view(&signals_sound_name(pid, holder, entry.token), FILE_MAP_READ, SOUND_DATA.checked_add(length)?)?;
    let base = view.view.Value.cast::<u8>().cast_const();
    unsafe { (base.cast::<u64>().read() == length as u64).then(|| std::slice::from_raw_parts(base.add(SOUND_DATA), length).to_vec()) }
}

fn rule_of(entry: &RuleEntry) -> Option<Rule> {
    match entry.action {
        rule_action::MUTE => Some(Rule::Mute),
        rule_action::VOLUME => Some(Rule::Volume(entry.value)),
        rule_action::REPLACE => Some(Rule::Replace { sound: entry.sound, volume: entry.value }),
        _ => None,
    }
}

fn free(place: &SignalPlace, holder: u64) {
    place.reset();
    let _ = place.owner.compare_exchange(holder, 0, Release, Relaxed);
}

fn follow(place: &'static SignalPlace, held: &mut Option<Held>) {
    let owner = place.owner.load(Acquire);
    let left = held.as_mut().is_some_and(|known| known.holder != owner || place.closed.load(Acquire) != 0 || known.gone());
    match held {
        Some(_) if left => {
            if let Some(known) = held.take() {
                let holder = known.holder;
                known.end();
                free(place, holder);
            }
            return;
        }
        Some(_) => {}
        None if owner == 0 => return,
        None if place.closed.load(Acquire) != 0 => return free(place, owner),
        None => {
            *held = Some(Held { holder: owner, key: Box::new(0), tables: None, events: 0, plays: 0, sounds: Vec::new(), looked_at: Instant::now() })
        }
    }
    let Some(known) = held.as_mut() else { return };
    let owner = known.owner();
    let events = place.events.load(Acquire);
    if events != known.events {
        known.events = events;
        crate::events::set_shared(owner, events, &place.line);
    }
    // The plays name the sounds of the tables written before them: they wait while the holder writes the tables.
    if Some(place.tables.load(Acquire)) != known.tables {
        let Some((seq, sounds, rules)) = place.read_tables() else { return };
        known.tables = Some(seq);
        known.sounds(sounds);
        let rules: Vec<(u32, Rule)> = rules.iter().filter_map(|entry| Some((entry.game_sound, rule_of(entry)?))).collect();
        let _ = sound::replace_rules(owner, &rules);
    }
    place.take_plays(&mut known.plays, |play| match play.action {
        play_action::PLAY => {
            let _ = sound::play(owner, play.sound, play.volume, play.pan, play.flags & play_flag::LOOP != 0, Some(play.voice));
        }
        play_action::STOP => sound::stop(owner, play.voice),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bwrapi_engine::events::{bit, kind, GameEvent};

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// One test: the block is per process.
    #[test]
    fn a_session_of_another_process_follows_its_kinds_and_hands_over_its_sounds_until_it_closes() {
        const NUMBER: u32 = 0x7777;
        assert!(start());
        let mut session = bwrapi_client::Signals::open(std::process::id()).expect("a place");
        session.subscribe(bit(kind::PLAYER_LEFT) | bit(kind::UNIT_CREATE));
        assert_eq!(session.sound(NUMBER, Some(b"RIFF")), Err("the sound is no RIFF WAVE file"));
        session.sound(NUMBER, Some(&crate::sound::tests::mono_wav())).unwrap();
        assert_eq!(session.play(NUMBER + 1, 1.0, 0.0, 0), Err("the session has no sound of that number"));
        wait_until("the DLL took the kinds and the sound", || crate::events::wants(kind::PLAYER_LEFT) && crate::sound::owners_of(NUMBER) == 1);

        crate::events::deliver(&[
            GameEvent::new(kind::PLAYER_LEFT, 1, 1),
            GameEvent::new(kind::MATCH_START, 1, 2),
            GameEvent::new(kind::UNIT_CREATE, 1, 3),
        ]);
        let mut out = [GameEvent::default(); 8];
        let (count, lost) = session.poll(&mut out);
        assert_eq!((count, lost), (2, 0));
        assert_eq!([out[0].kind, out[1].kind], [kind::PLAYER_LEFT, kind::UNIT_CREATE]);
        assert_eq!(session.poll(&mut out), (0, 0));

        session.sound(NUMBER, None).unwrap();
        wait_until("the DLL dropped the sound", || crate::sound::owners_of(NUMBER) == 0);
        session.sound(NUMBER, Some(&crate::sound::tests::mono_wav())).unwrap();
        wait_until("the DLL took the sound again", || crate::sound::owners_of(NUMBER) == 1);
        drop(session);
        wait_until("the session's end took out its kinds and sounds", || {
            !crate::events::wants(kind::PLAYER_LEFT) && crate::sound::owners_of(NUMBER) == 0
        });
        let view = open_view(&signals_name(std::process::id()), windows_sys::Win32::System::Memory::FILE_MAP_READ, size_of::<SignalBlock>()).unwrap();
        let block = unsafe { &*view.view.Value.cast::<SignalBlock>() };
        let me = bwrapi_protocol::owner::this_process();
        wait_until("the closed session's place is free again", || block.places.iter().all(|place| place.owner.load(Acquire) != me));
    }

    #[test]
    fn a_holder_whose_process_ended_without_closing_loses_its_place() {
        assert!(start());
        let view = open_view(
            &signals_name(unsafe { GetCurrentProcessId() }),
            windows_sys::Win32::System::Memory::FILE_MAP_ALL_ACCESS,
            size_of::<SignalBlock>(),
        )
        .unwrap();
        let block = unsafe { &*view.view.Value.cast::<SignalBlock>() };
        let gone = bwrapi_protocol::owner::this_process() ^ 1 << 32;
        let place = bwrapi_protocol::owner::claim(block.places.iter().map(|place| &place.owner), gone).expect("a free place");
        block.places[place].events.store(bit(kind::UNIT_OWNER), Release);
        wait_until("the DLL followed the holder's kinds", || crate::events::wants(kind::UNIT_OWNER));
        wait_until("the DLL saw the holder gone", || !crate::events::wants(kind::UNIT_OWNER) && block.places[place].owner.load(Acquire) != gone);
    }

    #[test]
    fn a_sound_mapping_of_another_length_or_too_large_a_one_is_not_read() {
        let holder = 0x7fff_0001;
        let pid = unsafe { GetCurrentProcessId() };
        let view = create_view(&signals_sound_name(pid, holder, 5), SOUND_DATA + 8).unwrap();
        unsafe { view.view.Value.cast::<u64>().write(8) };
        assert_eq!(read_sound(holder, &SoundEntry { number: 1, token: 5, bytes: 8, reserved: 0 }).map(|bytes| bytes.len()), Some(8));
        assert_eq!(read_sound(holder, &SoundEntry { number: 1, token: 5, bytes: 4, reserved: 0 }), None);
        assert_eq!(read_sound(holder, &SoundEntry { number: 1, token: 5, bytes: u32::MAX, reserved: 0 }), None);
    }
}
