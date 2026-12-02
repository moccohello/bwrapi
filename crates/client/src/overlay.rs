//! A session's side of the overlay block a game's in-game DLL shares: its place, the objects it makes there, the lists
//! and tables it hands over, and the input and image states it takes back.

use std::mem::size_of;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::time::{Duration, Instant};

use bwrapi_protocol::draw::image_state;
use bwrapi_protocol::input::InputEvent;
use bwrapi_protocol::mapping::{create_new_event, create_new_view, open_view, View};
use bwrapi_protocol::names::{overlay_name, overlay_wake_name};
use bwrapi_protocol::overlay::{
    answer, image_source, replied, Capture, CursorCopy, EventReader, EventRing, FilterEntry, FontEntry, ImageEntry, OverlayBlock, PanelEntry, Place,
    Replies, SessionNames, SwapWriter, Tables, TargetKey, UnitTintEntry, BUFFER_DATA, IMAGE_PLACES, OVERLAY_VERSION, TARGET_WATCHES,
};
use bwrapi_protocol::owner::{claim, gone, this_process};
use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, FILE_MAP_READ};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE};

#[derive(Debug, PartialEq, Eq)]
pub enum OverlayError {
    /// The game runs no in-game DLL that draws for other processes.
    NoDll,
    /// Its in-game DLL is of another build.
    OtherBuild,
    /// Every place is held by a running program.
    Full,
    /// The system could not make an object; the text says which.
    System(&'static str),
    /// The in-game DLL cannot open the objects of this process's session.
    Unreachable,
    /// The in-game DLL did not answer the session.
    NoAnswer,
    /// The in-game DLL no longer serves the session's place.
    Ended,
    /// The call could not be handed over; the text says why.
    Failed(&'static str),
    /// The call names what is no argument of it; the text says which.
    Invalid(&'static str),
}

const NO_BUFFER: OverlayError = OverlayError::Failed("not enough memory for the buffer that hands the call to the game");

/// What keeps an image's source alive until the DLL took it: the mapping of its pixels, or this process's own copy of
/// the handle it shares.
enum Source {
    Section { _pixels: View },
    Handle(HANDLE),
    Taken,
}

struct Held {
    entry: ImageEntry,
    source: Source,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Source::Handle(handle) = self.source {
            unsafe { CloseHandle(handle) };
        }
    }
}

/// Four color factors, or none to leave the color as the game has it.
pub type Factors = Option<[f32; 4]>;

pub struct Overlay {
    _block: View,
    block: *const OverlayBlock,
    place: usize,
    names: SessionNames,
    wake: HANDLE,
    render: HANDLE,
    /// Open while the session lives, so the DLL can tell the process is there when it cannot open the process.
    alive: HANDLE,
    lists: SwapWriter,
    tables: SwapWriter,
    _input: View,
    ring: *const EventRing,
    reader: EventReader,
    text: String,
    _replies: View,
    replies: *const Replies,
    state: Tables,
    held: Vec<Held>,
    renders_seen: u64,
    /// The screen update the session started watching the cursor at; a cursor written at it or before is older.
    cursor_since: Option<u64>,
    /// The screen update each watched target's watch started at, in the order of `Tables::target_watch`.
    targets_since: Vec<u64>,
    /// The watch a new target takes once all are taken: the oldest.
    target_next: usize,
}

// The block and the objects are shared memory reached through their atomics, and handles any thread may use.
unsafe impl Send for Overlay {}

static SESSION: AtomicU32 = AtomicU32::new(0);
/// The DLL's thread answers at once as a rule; a game paused in a debugger answers when it goes on.
const ANSWER_TIME: Duration = Duration::from_secs(2);
static TOKEN: AtomicU32 = AtomicU32::new(0);

fn token() -> u32 {
    loop {
        let token = TOKEN.fetch_add(1, Relaxed).wrapping_add(1);
        if token != 0 {
            return token;
        }
    }
}

impl Overlay {
    pub fn open(pid: u32) -> Result<Self, OverlayError> {
        let block_view = open_view(&overlay_name(pid), FILE_MAP_ALL_ACCESS, size_of::<OverlayBlock>()).ok_or(OverlayError::NoDll)?;
        let block = block_view.view.Value.cast::<OverlayBlock>().cast_const();
        let shared = unsafe { &*block };
        if block_view.len < size_of::<OverlayBlock>() || shared.version.load(Acquire) != OVERLAY_VERSION {
            return Err(OverlayError::OtherBuild);
        }
        let owner = this_process();
        let owners = || shared.places.iter().map(|place| &place.owner);
        let place = claim(owners(), owner)
            .or_else(|| {
                for place in &shared.places {
                    // A holder that went before it named its objects was never taken by the DLL, which frees the others.
                    let holder = place.owner.load(Acquire);
                    if holder != 0 && place.session.load(Acquire) == 0 && gone(holder) {
                        let _ = place.owner.compare_exchange(holder, 0, AcqRel, Relaxed);
                    }
                }
                claim(owners(), owner)
            })
            .ok_or(OverlayError::Full)?;
        shared.places[place].reset();
        let release = |error| {
            shared.places[place].owner.store(0, Release);
            error
        };
        let wake = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, overlay_wake_name(pid).as_ptr()) };
        if wake == 0 {
            return Err(release(OverlayError::NoDll));
        }
        let names = SessionNames { pid, holder: unsafe { GetCurrentProcessId() }, session: SESSION.fetch_add(1, Relaxed) + 1 };
        let made = (|| {
            let input = create_new_view(&names.of(format_args!("input")), size_of::<EventRing>()).ok_or(OverlayError::System("the input ring"))?;
            let replies =
                create_new_view(&names.of(format_args!("replies")), size_of::<Replies>()).ok_or(OverlayError::System("the image states"))?;
            let render = create_new_event(&names.of(format_args!("render")));
            if render == 0 {
                return Err(OverlayError::System("the render event"));
            }
            let alive = create_new_event(&names.of(format_args!("alive")));
            if alive == 0 {
                unsafe { CloseHandle(render) };
                return Err(OverlayError::System("the session's mark"));
            }
            Ok((input, replies, render, alive))
        })();
        let (input, replies, render, alive) = match made {
            Ok(made) => made,
            Err(error) => {
                unsafe { CloseHandle(wake) };
                return Err(release(error));
            }
        };
        let ring = input.view.Value.cast::<EventRing>().cast_const();
        let overlay = Self {
            _block: block_view,
            block,
            place,
            names,
            wake,
            render,
            alive,
            lists: SwapWriter::new("list"),
            tables: SwapWriter::new("tables"),
            reader: EventReader::new(unsafe { &*ring }),
            ring,
            _input: input,
            text: String::new(),
            replies: replies.view.Value.cast::<Replies>().cast_const(),
            _replies: replies,
            state: Tables::default(),
            held: Vec::new(),
            renders_seen: shared.renders.load(Acquire),
            cursor_since: None,
            targets_since: Vec::new(),
            target_next: 0,
        };
        overlay.own_place().session.store(names.session, Release);
        overlay.ring_wake();
        let deadline = Instant::now() + ANSWER_TIME;
        loop {
            match overlay.own_place().answer.load(Acquire) {
                answer::TAKEN => return Ok(overlay),
                answer::UNREACHABLE => return Err(OverlayError::Unreachable),
                _ if Instant::now() >= deadline => return Err(OverlayError::NoAnswer),
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// Whether the DLL still serves the session; every call that reaches the game asks first.
    pub fn standing(&self) -> Result<(), OverlayError> {
        let place = self.own_place();
        let held = place.owner.load(Acquire) == this_process() && place.session.load(Acquire) == self.names.session;
        if held && place.answer.load(Acquire) == answer::TAKEN && place.closed.load(Acquire) == 0 {
            Ok(())
        } else {
            Err(OverlayError::Ended)
        }
    }

    /// The composer state of a game whose in-game DLL of this build draws for other processes, and whether it tells the
    /// game's own screen parts apart, without taking a place.
    pub fn probe(pid: u32) -> Option<(u32, bool)> {
        let view = open_view(&overlay_name(pid), FILE_MAP_READ, size_of::<OverlayBlock>())?;
        let block = unsafe { &*view.view.Value.cast::<OverlayBlock>() };
        (block.version.load(Acquire) == OVERLAY_VERSION).then(|| (block.composer.load(Relaxed), block.screen_parts.load(Relaxed) != 0))
    }

    /// Whether the game's DLL tells the game's own screen parts apart, which the parts past the HUD, the tints and the
    /// cursor need.
    pub fn screen_parts(&self) -> bool {
        self.shared().screen_parts.load(Relaxed) != 0
    }

    fn shared(&self) -> &OverlayBlock {
        unsafe { &*self.block }
    }

    fn own_place(&self) -> &Place {
        &self.shared().places[self.place]
    }

    fn ring_wake(&self) {
        unsafe { SetEvent(self.wake) };
    }

    fn handed(&self, published: bool) -> Result<(), OverlayError> {
        self.ring_wake();
        if published {
            Ok(())
        } else {
            Err(NO_BUFFER)
        }
    }

    /// Hands over a draw list of `len` bytes that `fill` writes.
    pub fn draw(&mut self, len: usize, fill: impl FnOnce(&mut [u8])) -> Result<(), OverlayError> {
        self.standing()?;
        let place = unsafe { &(*self.block).places[self.place] };
        let published = self.lists.publish(&place.lists, &self.names, len, fill);
        self.handed(published)
    }

    fn publish_tables(&mut self) -> Result<(), OverlayError> {
        self.standing()?;
        self.release_taken();
        let bytes = self.state.encode();
        let place = unsafe { &(*self.block).places[self.place] };
        let published = self.tables.publish(&place.tables, &self.names, bytes.len(), |out| out.copy_from_slice(&bytes));
        self.handed(published)
    }

    pub fn hide(&mut self, parts: u32) -> Result<(), OverlayError> {
        self.state.hidden = parts;
        self.publish_tables()
    }

    pub fn filter(&mut self, filter: Option<FilterEntry>) -> Result<(), OverlayError> {
        self.state.filter = filter;
        self.publish_tables()
    }

    /// `None` drops the font `number`.
    pub fn font(&mut self, number: u32, font: Option<FontEntry>) -> Result<(), OverlayError> {
        self.state.fonts.retain(|known| known.number != number);
        self.state.fonts.extend(font);
        self.publish_tables()
    }

    /// An empty capture ends it.
    pub fn capture(&mut self, capture: Capture) -> Result<(), OverlayError> {
        self.state.capture = (!capture.is_empty()).then_some(capture);
        self.publish_tables()
    }

    /// Tints each bit of `parts` by `rgba`; white takes the session's tint off them.
    pub fn tint_ui(&mut self, parts: u32, rgba: [f32; 4]) -> Result<(), OverlayError> {
        self.state.ui_tints.retain(|(bit, _)| parts & bit == 0);
        if rgba != [1.0; 4] {
            self.state.ui_tints.extend((0..32).map(|shift| 1u32 << shift).filter(|bit| parts & bit != 0).map(|bit| (bit, rgba)));
        }
        self.publish_tables()
    }

    /// Sets the tint of `units`, or with `None` takes it off them, and off every unit for no units.
    pub fn tint_units(&mut self, units: &[u64], tint: Option<(Factors, Factors)>) -> Result<(), OverlayError> {
        let clear_all = units.is_empty() && tint.is_none();
        self.state.unit_tints.retain(|known| !(clear_all || units.contains(&known.unit)));
        if let Some((multiply, player_color)) = tint {
            for unit in units {
                if !self.state.unit_tints.iter().any(|known| known.unit == *unit) {
                    self.state.unit_tints.push(UnitTintEntry { unit: *unit, multiply, player_color });
                }
            }
        }
        self.publish_tables()
    }

    pub fn cursor_scale(&mut self, scale: Option<(f32, [f32; 2])>) -> Result<(), OverlayError> {
        self.state.cursor_scale = scale;
        self.publish_tables()
    }

    pub fn world_share(&mut self, share: Option<f32>) -> Result<(), OverlayError> {
        self.state.world_share = share;
        self.publish_tables()
    }

    /// Sets the HTML of the panel's page, or with `None` takes it off; a panel that has HTML already keeps its place.
    pub fn panel_html(&mut self, panel: &str, html: Option<&[u8]>) -> Result<(), OverlayError> {
        let at = self.state.panels.iter().position(|entry| entry.panel == panel);
        match (at, html) {
            (Some(at), Some(html)) => self.state.panels[at].html = html.to_vec(),
            (Some(at), None) => {
                self.state.panels.remove(at);
            }
            (None, Some(html)) => self.state.panels.push(PanelEntry { panel: panel.to_owned(), html: html.to_vec() }),
            (None, None) => return Ok(()),
        }
        self.publish_tables()
    }

    /// The game cursor of the last screen update; the first call starts the watch, and `Ok(None)` comes until the
    /// game drew a screen after it. `Err` when the watch could not be handed over.
    pub fn cursor(&mut self) -> Result<Option<CursorCopy>, OverlayError> {
        let since = match self.cursor_since {
            Some(since) => since,
            None => {
                self.state.cursor_watch = true;
                if let Err(error) = self.publish_tables() {
                    self.state.cursor_watch = false;
                    return Err(error);
                }
                *self.cursor_since.insert(self.shared().renders.load(Acquire))
            }
        };
        Ok(self.shared().cursor.read().filter(|copy| copy.written > since))
    }

    /// The rectangle of `key` at the last screen update, `Some(None)` while it does not show; the first call for a key
    /// starts its watch, which past `TARGET_WATCHES` takes the place of the oldest, and `Ok(None)` comes until the game
    /// drew a screen after it. The other watches go on as they were.
    pub fn target(&mut self, key: &TargetKey) -> Result<Option<Option<bwrapi_protocol::scene::CursorPlace>>, OverlayError> {
        let Some(index) = self.state.target_watch.iter().position(|known| known == key) else {
            let before = (self.state.target_watch.clone(), self.targets_since.clone(), self.target_next);
            let index = if self.state.target_watch.len() < TARGET_WATCHES {
                self.state.target_watch.push(key.clone());
                self.targets_since.push(0);
                self.state.target_watch.len() - 1
            } else {
                let oldest = self.target_next;
                self.target_next = (oldest + 1) % TARGET_WATCHES;
                self.state.target_watch[oldest] = key.clone();
                oldest
            };
            self.targets_since[index] = self.shared().renders.load(Acquire);
            if let Err(error) = self.publish_tables() {
                (self.state.target_watch, self.targets_since, self.target_next) = before;
                return Err(error);
            }
            return Ok(None);
        };
        let copy = self.shared().targets[self.place][index].read();
        let since = self.targets_since[index];
        Ok(copy.filter(|copy| copy.key == key.tag() && copy.written > since).map(|copy| copy.shown.then_some(copy.place)))
    }

    /// Image `number` becomes the game's own picture `id` of the `game_image` kind `kind`, which the DLL reads.
    pub fn image_game(&mut self, number: u32, kind: u32, id: u32, flags: u32) -> Result<(), OverlayError> {
        let place = self.image_place(number)?;
        let handle = u64::from(kind) << 32 | u64::from(id);
        let entry = ImageEntry { place, token: token(), number, source: image_source::GAME, width: 0, height: 0, flags, padding: 0, handle };
        self.hold(entry, Source::Taken)
    }

    fn image_place(&self, number: u32) -> Result<u32, OverlayError> {
        if let Some(held) = self.held.iter().find(|held| held.entry.number == number) {
            return Ok(held.entry.place);
        }
        let mut taken = vec![false; IMAGE_PLACES];
        for held in &self.held {
            taken[held.entry.place as usize] = true;
        }
        let free = taken.iter().position(|taken| !taken);
        free.map(|place| place as u32).ok_or(OverlayError::Failed("the session holds 4096 images: remove one first"))
    }

    fn hold(&mut self, entry: ImageEntry, source: Source) -> Result<(), OverlayError> {
        self.held.retain(|held| held.entry.number != entry.number);
        self.held.push(Held { entry, source });
        self.state.images = self.held.iter().map(|held| held.entry).collect();
        self.publish_tables()
    }

    /// Copies `width` by `height` RGBA `pixels` once into a mapping the DLL draws from, as image `number`.
    pub fn image_pixels(&mut self, number: u32, width: u32, height: u32, pixels: &[u8], flags: u32) -> Result<(), OverlayError> {
        self.standing()?;
        let place = self.image_place(number)?;
        let token = token();
        let section = create_new_view(&self.names.of(format_args!("image{token}")), BUFFER_DATA + pixels.len())
            .ok_or(OverlayError::Failed("not enough memory for a copy of the pixels"))?;
        unsafe {
            let base = section.view.Value.cast::<u8>();
            base.cast::<u64>().write(pixels.len() as u64);
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), base.add(BUFFER_DATA), pixels.len());
        }
        let entry = ImageEntry { place, token, number, source: image_source::PIXELS, width, height, flags, padding: 0, handle: 0 };
        self.hold(entry, Source::Section { _pixels: section })
    }

    /// Shares the texture of `handle`, an NT handle of this process, which is held in a copy of this process's own until
    /// the DLL took its own.
    pub fn image_share(&mut self, number: u32, handle: u64, flags: u32) -> Result<(), OverlayError> {
        let place = self.image_place(number)?;
        let mut copy: HANDLE = 0;
        let this = unsafe { GetCurrentProcess() };
        if unsafe { DuplicateHandle(this, handle as HANDLE, this, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return Err(OverlayError::Invalid("handle is no handle of this process: pass an NT handle of IDXGIResource1::CreateSharedHandle"));
        }
        let entry =
            ImageEntry { place, token: token(), number, source: image_source::SHARED, width: 0, height: 0, flags, padding: 0, handle: copy as u64 };
        self.hold(entry, Source::Handle(copy))
    }

    pub fn image_remove(&mut self, number: u32) -> Result<(), OverlayError> {
        if !self.held.iter().any(|held| held.entry.number == number) {
            return Ok(());
        }
        self.held.retain(|held| held.entry.number != number);
        self.state.images = self.held.iter().map(|held| held.entry).collect();
        self.publish_tables()
    }

    fn answer(&self, entry: &ImageEntry) -> Option<u32> {
        let word = unsafe { (*self.replies).entries[entry.place as usize].load(Acquire) };
        replied(word, entry.token)
    }

    /// The sources the DLL answered for are its own now.
    fn release_taken(&mut self) {
        let answered: Vec<bool> = self.held.iter().map(|held| self.answer(&held.entry).is_some()).collect();
        for (held, answered) in self.held.iter_mut().zip(answered) {
            if answered {
                if let Source::Handle(handle) = std::mem::replace(&mut held.source, Source::Taken) {
                    unsafe { CloseHandle(handle) };
                }
            }
        }
    }

    pub fn image_state(&mut self, number: u32) -> u32 {
        self.release_taken();
        match self.held.iter().find(|held| held.entry.number == number) {
            Some(held) => self.answer(&held.entry).unwrap_or(image_state::PENDING),
            None => image_state::NONE,
        }
    }

    /// The events queued since the last call, and the count lost before them; an event with text ends them.
    pub fn poll(&mut self, out: &mut [InputEvent]) -> (usize, u64) {
        self.reader.read(unsafe { &*self.ring }, out, &mut self.text)
    }

    /// The text of the last event [`Self::poll`] handed out with text.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn composer(&self) -> u32 {
        self.shared().composer.load(Relaxed)
    }

    /// Waits up to `timeout` for a screen update after the last one this call returned for; the game's count of updates,
    /// or `None` when none came.
    pub fn wait_render(&mut self, timeout: Duration) -> Option<u64> {
        if self.own_place().render_wait.swap(1, AcqRel) == 0 {
            self.renders_seen = self.shared().renders.load(Acquire);
            self.ring_wake();
        }
        let deadline = Instant::now() + timeout;
        loop {
            let renders = self.shared().renders.load(Acquire);
            if renders > self.renders_seen {
                self.renders_seen = renders;
                return Some(renders);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            // The DLL sets the event once when it starts setting it at each update, so an update before that is seen here.
            unsafe { WaitForSingleObject(self.render, left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32) };
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        let place = self.own_place();
        if place.owner.load(Acquire) == this_process() && place.session.load(Acquire) == self.names.session {
            place.closed.store(1, Release);
            self.ring_wake();
        }
        unsafe {
            CloseHandle(self.wake);
            CloseHandle(self.render);
            CloseHandle(self.alive);
        }
    }
}
