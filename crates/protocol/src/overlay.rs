//! What a session of another process hands the in-game DLL to draw, and what it takes back. The DLL makes one block
//! (`OverlayBlock`) with a place per session; a session takes a place as a command lane is taken (see `owner`), makes
//! its own objects under the names of that place, and hands its draw list and its tables (`Tables`) in buffers that are
//! swapped in whole (`Swap`). The DLL queues the input the session takes in a ring (`EventRing`) and tells how each
//! image stands (`Replies`).

use std::cell::UnsafeCell;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{fence, AtomicU32, AtomicU64};

use bwrapi_engine::layout_of;
use bwrapi_engine::shape::Shape;

use crate::input::{input_kind, InputEvent};

pub const SESSIONS: usize = 16;
pub const EVENTS: usize = 512;
pub const EVENT_TEXT: usize = 208;
pub const IMAGE_PLACES: usize = 4096;
/// The targets a session of another process reads the rectangles of (`bwr_target_read`).
pub const TARGET_WATCHES: usize = 32;
/// Where a buffer's bytes start after its length; a list's shapes start at a multiple of 8 from here.
pub const BUFFER_DATA: usize = 64;

/// Raised by hand when the protocol changes while the shape below does not.
const PROTOCOL: usize = 5;

pub const OVERLAY_VERSION: u32 = Shape::START
    .number(PROTOCOL)
    .numbers(&[SESSIONS, EVENTS, EVENT_TEXT, IMAGE_PLACES, BUFFER_DATA, TARGET_WATCHES])
    .numbers(layout_of!(OverlayBlock: version, composer, renders, screen_parts, cursor, places, targets))
    .numbers(layout_of!(SharedTarget: seq, shown, key, written, render, game))
    .numbers(layout_of!(SharedCursor: seq, drawn, hidden, written, render, game))
    .numbers(layout_of!(Place: owner, session, closed, render_wait, answer, lists, tables))
    .numbers(layout_of!(Swap: middle, generations))
    .numbers(layout_of!(EventEntry: seq, event, text_len, text))
    .numbers(layout_of!(EventRing: written, entries))
    .numbers(layout_of!(ListHead: bytes, count, shape_size, text_bytes, pixel_bytes, colors, resolution, reserved, text_colors, tail_bytes))
    .numbers(layout_of!(ImageEntry: place, token, number, source, width, height, flags, handle))
    .version();

/// `OverlayBlock::composer` values: whether the game's Direct3D 11 device draws the lists.
pub mod composer {
    pub const PENDING: u32 = 0;
    pub const READY: u32 = 1;
    pub const UNUSABLE: u32 = 2;
}

/// Made by the in-game DLL as `Local\bwrapi_game_overlay_<pid>`.
#[repr(C, align(64))]
pub struct OverlayBlock {
    pub version: AtomicU32,
    pub composer: AtomicU32,
    /// The screen updates the game drew.
    pub renders: AtomicU64,
    /// 1 when the game's build is one whose own screen parts the DLL tells apart (`bwrapi_protocol::scene`).
    pub screen_parts: AtomicU32,
    /// The game cursor, written at each screen update while a session of another process watches it.
    pub cursor: SharedCursor,
    pub places: [Place; SESSIONS],
    /// The rectangles of the targets each place's session watches, in the order of its `table::TARGET_WATCH`.
    pub targets: [[SharedTarget; TARGET_WATCHES]; SESSIONS],
}

/// A watched target's rectangle of one screen update, behind a sequence number that is odd while the render writes it;
/// `key` is the `TargetKey::tag` of the target the render wrote it for, `written` the `OverlayBlock::renders` of that
/// update.
#[repr(C)]
pub struct SharedTarget {
    pub seq: AtomicU32,
    pub shown: AtomicU32,
    pub key: AtomicU32,
    pub reserved: u32,
    pub written: AtomicU64,
    pub render: [AtomicU32; 4],
    pub game: [AtomicU32; 4],
}

/// A target's rectangle as the render wrote it: whether it showed, and where.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TargetCopy {
    pub shown: bool,
    pub key: u32,
    pub place: crate::scene::CursorPlace,
    pub written: u64,
}

impl SharedTarget {
    /// One writer, the render.
    pub fn write(&self, copy: &TargetCopy) {
        self.seq.fetch_add(1, AcqRel);
        fence(Release);
        self.shown.store(u32::from(copy.shown), Relaxed);
        self.key.store(copy.key, Relaxed);
        for (to, from) in self.render.iter().zip(copy.place.render).chain(self.game.iter().zip(copy.place.game)) {
            to.store(from.to_bits(), Relaxed);
        }
        self.written.store(copy.written, Relaxed);
        self.seq.fetch_add(1, Release);
    }

    /// The last rectangle written whole; None while the render keeps writing over the read.
    pub fn read(&self) -> Option<TargetCopy> {
        for _ in 0..64 {
            let before = self.seq.load(Acquire);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let edges = |words: &[AtomicU32; 4]| words.each_ref().map(|word| f32::from_bits(word.load(Relaxed)));
            let copy = TargetCopy {
                shown: self.shown.load(Relaxed) != 0,
                key: self.key.load(Relaxed),
                place: crate::scene::CursorPlace { render: edges(&self.render), game: edges(&self.game) },
                written: self.written.load(Relaxed),
            };
            fence(Acquire);
            if self.seq.load(Relaxed) == before {
                return Some(copy);
            }
        }
        None
    }
}

/// The game cursor of one screen update (`crate::scene::CursorPlace`), behind a sequence number that is odd while the
/// render writes it; `written` is the `OverlayBlock::renders` of that update, 0 before the first.
#[repr(C)]
pub struct SharedCursor {
    pub seq: AtomicU32,
    pub drawn: AtomicU32,
    pub hidden: AtomicU32,
    pub reserved: u32,
    pub written: AtomicU64,
    pub render: [AtomicU32; 4],
    pub game: [AtomicU32; 4],
}

/// A cursor as the render wrote it: whether the game drew one, whether a session's hiding kept it off, and its place.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CursorCopy {
    pub drawn: bool,
    pub hidden: bool,
    pub place: crate::scene::CursorPlace,
    pub written: u64,
}

impl SharedCursor {
    /// One writer, the render.
    pub fn write(&self, copy: &CursorCopy) {
        self.seq.fetch_add(1, AcqRel);
        fence(Release);
        self.drawn.store(u32::from(copy.drawn), Relaxed);
        self.hidden.store(u32::from(copy.hidden), Relaxed);
        for (to, from) in self.render.iter().zip(copy.place.render).chain(self.game.iter().zip(copy.place.game)) {
            to.store(from.to_bits(), Relaxed);
        }
        self.written.store(copy.written, Relaxed);
        self.seq.fetch_add(1, Release);
    }

    /// The last cursor written whole; None while the render keeps writing over the read.
    pub fn read(&self) -> Option<CursorCopy> {
        for _ in 0..64 {
            let before = self.seq.load(Acquire);
            if before % 2 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let edges = |words: &[AtomicU32; 4]| words.each_ref().map(|word| f32::from_bits(word.load(Relaxed)));
            let copy = CursorCopy {
                drawn: self.drawn.load(Relaxed) != 0,
                hidden: self.hidden.load(Relaxed) != 0,
                place: crate::scene::CursorPlace { render: edges(&self.render), game: edges(&self.game) },
                written: self.written.load(Relaxed),
            };
            fence(Acquire);
            if self.seq.load(Relaxed) == before {
                return Some(copy);
            }
        }
        None
    }
}

#[repr(C, align(64))]
pub struct Place {
    /// The holder (see `owner`); 0 when free.
    pub owner: AtomicU64,
    /// Nonzero once the holder made its objects: the number their names carry.
    pub session: AtomicU32,
    /// 1 once the holder closed the session.
    pub closed: AtomicU32,
    /// 1 while the holder wants its render event set at every screen update.
    pub render_wait: AtomicU32,
    /// How the DLL took the session (`answer`).
    pub answer: AtomicU32,
    pub lists: Swap,
    pub tables: Swap,
}

impl Place {
    /// Before the place is freed, so the next holder finds it as new.
    pub fn reset(&self) {
        self.session.store(0, Relaxed);
        self.closed.store(0, Relaxed);
        self.render_wait.store(0, Relaxed);
        self.answer.store(answer::PENDING, Relaxed);
        self.lists.reset();
        self.tables.reset();
    }
}

/// `Place::answer` values. A session the DLL cannot reach keeps its place until it closes or its process ends.
pub mod answer {
    pub const PENDING: u32 = 0;
    pub const TAKEN: u32 = 1;
    /// The DLL cannot open the session's objects.
    pub const UNREACHABLE: u32 = 2;
}

/// Three buffers: the writer fills its own, then swaps it into the middle; the reader swaps the middle for its own when
/// the middle is fresh. Neither waits, and the reader never sees a buffer half written. A buffer is a mapping of its own,
/// named by its index and its generation, which the writer raises when it makes the buffer anew at a larger size.
#[repr(C)]
pub struct Swap {
    pub middle: AtomicU32,
    pub generations: [AtomicU32; 3],
}

const FRESH: u32 = 4;
const INDEX: u32 = 3;

impl Swap {
    pub const WRITER_FIRST: u32 = 0;
    pub const READER_FIRST: u32 = 2;

    pub fn reset(&self) {
        self.middle.store(1, Relaxed);
        for generation in &self.generations {
            generation.store(0, Relaxed);
        }
    }

    /// Hands the writer's buffer over; the result is the writer's next buffer, `None` for a middle no writer left.
    pub fn publish(&self, back: u32) -> Option<u32> {
        Self::index(self.middle.swap(back | FRESH, AcqRel))
    }

    /// The buffer the writer published last, in place of the reader's `front`; `None` when nothing came since, or the
    /// middle holds no buffer.
    pub fn take(&self, front: u32) -> Option<u32> {
        if self.middle.load(Acquire) & FRESH == 0 {
            return None;
        }
        Self::index(self.middle.swap(front, AcqRel))
    }

    fn index(middle: u32) -> Option<u32> {
        Some(middle & INDEX).filter(|index| (*index as usize) < 3)
    }
}

/// One event of the ring. `seq` is its number plus one once written, 0 while it is being written.
#[repr(C)]
pub struct EventEntry {
    pub seq: AtomicU64,
    pub event: InputEvent,
    pub text_len: u32,
    pub text: [u8; EVENT_TEXT],
}

/// The events one writer (the game thread) queues for one reader. The writer never waits: an event the reader did not
/// take before `EVENTS` more came is lost, and the reader counts it.
#[repr(C, align(64))]
pub struct EventRing {
    pub written: AtomicU64,
    pub entries: [UnsafeCell<EventEntry>; EVENTS],
}

unsafe impl Sync for EventRing {}

impl EventRing {
    pub fn push(&self, event: &InputEvent, text: &str) {
        let at = self.written.load(Relaxed);
        let entry = unsafe { &*self.entries[at as usize % EVENTS].get() };
        entry.seq.store(0, Relaxed);
        fence(Release);
        let text = cut(text, EVENT_TEXT);
        unsafe {
            let slot = self.entries[at as usize % EVENTS].get();
            std::ptr::addr_of_mut!((*slot).event).write_volatile(*event);
            std::ptr::addr_of_mut!((*slot).text_len).write_volatile(text.len() as u32);
            std::ptr::copy_nonoverlapping(text.as_ptr(), std::ptr::addr_of_mut!((*slot).text).cast::<u8>(), text.len());
        }
        entry.seq.store(at + 1, Release);
        self.written.store(at + 1, Release);
    }
}

/// `text` cut to at most `limit` bytes at a character boundary.
fn cut(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The reader's place in a ring.
pub struct EventReader {
    next: u64,
}

impl EventReader {
    /// Reads the events that come from now on.
    pub fn new(ring: &EventRing) -> Self {
        Self { next: ring.written.load(Acquire) }
    }

    /// Takes up to `out.len()` events in order, the count and the events lost before them. An event with text (an IME
    /// update or result) ends the batch, its text in `text`.
    pub fn read(&mut self, ring: &EventRing, out: &mut [InputEvent], text: &mut String) -> (usize, u64) {
        let (mut count, mut lost) = (0, 0);
        while count < out.len() {
            let written = ring.written.load(Acquire);
            if self.next >= written {
                break;
            }
            if written - self.next > EVENTS as u64 {
                lost += written - EVENTS as u64 - self.next;
                self.next = written - EVENTS as u64;
            }
            let slot = ring.entries[self.next as usize % EVENTS].get();
            let seq = unsafe { &(*slot).seq };
            let before = seq.load(Acquire);
            let (event, length, bytes) = unsafe {
                let length = std::ptr::addr_of!((*slot).text_len).read_volatile().min(EVENT_TEXT as u32) as usize;
                let mut bytes = [0u8; EVENT_TEXT];
                std::ptr::copy_nonoverlapping(std::ptr::addr_of!((*slot).text).cast::<u8>(), bytes.as_mut_ptr(), length);
                (std::ptr::addr_of!((*slot).event).read_volatile(), length, bytes)
            };
            fence(Acquire);
            let number = self.next;
            self.next += 1;
            if before != number + 1 || seq.load(Relaxed) != before {
                lost += 1;
                continue;
            }
            out[count] = event;
            count += 1;
            if matches!(event.kind, input_kind::IME_UPDATE | input_kind::IME_RESULT) {
                *text = String::from_utf8_lossy(&bytes[..length]).into_owned();
                break;
            }
        }
        (count, lost)
    }
}

/// `image_state` of each image place, with the token of the image it tells of above it.
#[repr(C, align(64))]
pub struct Replies {
    pub entries: [AtomicU64; IMAGE_PLACES],
}

pub fn reply(token: u32, state: u32) -> u64 {
    u64::from(token) << 32 | u64::from(state)
}

/// The state of the image `token` at its place; `None` while the DLL has not answered for that token.
pub fn replied(word: u64, token: u32) -> Option<u32> {
    ((word >> 32) as u32 == token && token != 0).then_some(word as u32)
}

/// The head of a list buffer, then the tail of the caller's list struct past `reserved`, its shapes, its text and its
/// pixels, each from a multiple of 8 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListHead {
    pub bytes: u32,
    pub count: u32,
    pub shape_size: u32,
    pub text_bytes: u32,
    pub pixel_bytes: u32,
    pub colors: u32,
    pub resolution: u32,
    pub reserved: u32,
    pub text_colors: [u32; crate::draw::TEXT_COLORS],
    pub tail_bytes: u32,
    pub padding: u32,
}

pub const fn padded(bytes: usize) -> usize {
    bytes.next_multiple_of(8)
}

/// The kinds of the records of a tables buffer. Each record is its kind, its byte count and its bytes padded to 4; a
/// reader skips a kind it does not know.
pub mod table {
    pub const HIDDEN: u32 = 1;
    pub const FILTER: u32 = 2;
    pub const FONTS: u32 = 3;
    pub const IMAGES: u32 = 4;
    pub const CAPTURE: u32 = 5;
    /// The tint of each part bit: the bit and four factors.
    pub const UI_TINTS: u32 = 6;
    /// The tint of each unit: its id, then multiply and player color, each with a word that tells whether it is set.
    pub const UNIT_TINTS: u32 = 7;
    /// The cursor's scale and its anchor.
    pub const CURSOR_SCALE: u32 = 8;
    /// No body: the session reads the game cursor.
    pub const CURSOR_WATCH: u32 = 9;
    /// The targets the session reads the rectangles of (`TargetKey`).
    pub const TARGET_WATCH: u32 = 10;
    /// The share of the game screen's height the world takes.
    pub const WORLD_SHARE: u32 = 11;
    /// The HTML the session adds to the pages of the game's web panels (`PanelEntry`).
    pub const PANELS: u32 = 12;
}

/// A target shapes can be placed on, as `bwr_target_read` names it: its `target::*` kind, the unit box, the id and the
/// screen name of a control.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct TargetKey {
    pub kind: u8,
    pub target_box: u8,
    pub id: u64,
    pub name: String,
}

impl TargetKey {
    /// The key's FNV-1a hash, which the render writes beside the rectangle it read for the key.
    pub fn tag(&self) -> u32 {
        let bytes = [self.kind, self.target_box].into_iter().chain(self.id.to_le_bytes()).chain(self.name.bytes());
        bytes.fold(0x811c_9dc5u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
    }
}

/// A unit's tint: its pictures multiplied by `multiply` and drawn in `player_color`; `None` leaves that as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UnitTintEntry {
    pub unit: u64,
    pub multiply: Option<[f32; 4]>,
    pub player_color: Option<[f32; 4]>,
}

/// `ImageEntry::source` values.
pub mod image_source {
    /// Pixels in the mapping named by the token.
    pub const PIXELS: u32 = 1;
    /// An NT handle of the holder's process, which the DLL duplicates.
    pub const SHARED: u32 = 3;
    /// A picture of the game's own data: `handle` is its `game_image` kind in the high half and its id in the low.
    pub const GAME: u32 = 4;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageEntry {
    pub place: u32,
    pub token: u32,
    pub number: u32,
    pub source: u32,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
    pub padding: u32,
    pub handle: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontEntry {
    pub number: u32,
    pub size: f32,
    pub weight: u32,
    pub italic: bool,
    pub name: String,
}

/// A web panel's name and the HTML that goes into its page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelEntry {
    pub panel: String,
    pub html: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FilterEntry {
    pub kind: u32,
    pub strength: f32,
    pub params: [f32; crate::draw::FILTER_PARAMS],
}

/// The input a session takes: `capture` bits, the `resolution` its rectangles count in, and the rectangles
/// `[left, top, right, bottom)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capture {
    pub flags: u32,
    pub resolution: u32,
    pub rects: Vec<[i32; 4]>,
}

/// `Capture::flags` bits.
pub mod capture {
    pub const KEYBOARD: u32 = 1;
    pub const MOUSE: u32 = 2;
    pub const WATCH: u32 = 4;
}

/// What a session wants of the game besides its draw list, each a table the DLL applies when it changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tables {
    pub hidden: u32,
    pub filter: Option<FilterEntry>,
    pub fonts: Vec<FontEntry>,
    pub images: Vec<ImageEntry>,
    pub capture: Option<Capture>,
    /// Each part bit with its tint; a bit that is not here is not tinted.
    pub ui_tints: Vec<(u32, [f32; 4])>,
    pub unit_tints: Vec<UnitTintEntry>,
    /// The cursor's scale and the point of its quad that stays.
    pub cursor_scale: Option<(f32, [f32; 2])>,
    pub cursor_watch: bool,
    /// The watched targets, each in the place of the block's targets the render writes its rectangle to.
    pub target_watch: Vec<TargetKey>,
    pub world_share: Option<f32>,
    pub panels: Vec<PanelEntry>,
}

fn floats(out: &mut Vec<u8>, values: &[f32]) {
    for value in values {
        out.extend_from_slice(&value.to_bits().to_le_bytes());
    }
}

fn float(bytes: &[u8], at: usize) -> Option<f32> {
    word(bytes, at).map(f32::from_bits)
}

fn four(bytes: &[u8], at: usize) -> Option<[f32; 4]> {
    Some([float(bytes, at)?, float(bytes, at + 4)?, float(bytes, at + 8)?, float(bytes, at + 12)?])
}

fn words(out: &mut Vec<u8>, values: &[u32]) {
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn record(out: &mut Vec<u8>, kind: u32, body: &[u8]) {
    words(out, &[kind, body.len() as u32]);
    out.extend_from_slice(body);
    out.resize(out.len().next_multiple_of(4), 0);
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

impl ImageEntry {
    const BYTES: usize = 40;

    fn write(&self, out: &mut Vec<u8>) {
        words(out, &[self.place, self.token, self.number, self.source, self.width, self.height, self.flags, 0]);
        out.extend_from_slice(&self.handle.to_le_bytes());
    }

    fn read(bytes: &[u8]) -> Option<Self> {
        let at = |index: usize| word(bytes, index * 4);
        let handle = u64::from_le_bytes(bytes.get(32..40)?.try_into().ok()?);
        Some(Self { place: at(0)?, token: at(1)?, number: at(2)?, source: at(3)?, width: at(4)?, height: at(5)?, flags: at(6)?, padding: 0, handle })
    }
}

impl Tables {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut body = Vec::new();
        if self.hidden != 0 {
            words(&mut body, &[self.hidden]);
            record(&mut out, table::HIDDEN, &body);
        }
        if let Some(filter) = &self.filter {
            body.clear();
            words(&mut body, &[filter.kind, filter.strength.to_bits()]);
            words(&mut body, &filter.params.map(f32::to_bits));
            record(&mut out, table::FILTER, &body);
        }
        if !self.fonts.is_empty() {
            body.clear();
            for font in &self.fonts {
                words(&mut body, &[font.number, font.size.to_bits(), font.weight, u32::from(font.italic), font.name.len() as u32]);
                body.extend_from_slice(font.name.as_bytes());
                body.resize(body.len().next_multiple_of(4), 0);
            }
            record(&mut out, table::FONTS, &body);
        }
        if !self.images.is_empty() {
            body.clear();
            for image in &self.images {
                image.write(&mut body);
            }
            record(&mut out, table::IMAGES, &body);
        }
        if let Some(capture) = &self.capture {
            body.clear();
            words(&mut body, &[capture.flags, capture.resolution, capture.rects.len() as u32]);
            for rect in &capture.rects {
                words(&mut body, &rect.map(|value| value as u32));
            }
            record(&mut out, table::CAPTURE, &body);
        }
        if !self.ui_tints.is_empty() {
            body.clear();
            for (bit, rgba) in &self.ui_tints {
                words(&mut body, &[*bit]);
                floats(&mut body, rgba);
            }
            record(&mut out, table::UI_TINTS, &body);
        }
        if !self.unit_tints.is_empty() {
            body.clear();
            for tint in &self.unit_tints {
                body.extend_from_slice(&tint.unit.to_le_bytes());
                for factors in [tint.multiply, tint.player_color] {
                    words(&mut body, &[u32::from(factors.is_some())]);
                    floats(&mut body, &factors.unwrap_or_default());
                }
            }
            record(&mut out, table::UNIT_TINTS, &body);
        }
        if let Some((scale, anchor)) = self.cursor_scale {
            body.clear();
            floats(&mut body, &[scale, anchor[0], anchor[1]]);
            record(&mut out, table::CURSOR_SCALE, &body);
        }
        if self.cursor_watch {
            record(&mut out, table::CURSOR_WATCH, &[]);
        }
        if !self.target_watch.is_empty() {
            body.clear();
            for target in &self.target_watch {
                words(&mut body, &[u32::from(target.kind), u32::from(target.target_box)]);
                body.extend_from_slice(&target.id.to_le_bytes());
                words(&mut body, &[target.name.len() as u32]);
                body.extend_from_slice(target.name.as_bytes());
                body.resize(body.len().next_multiple_of(4), 0);
            }
            record(&mut out, table::TARGET_WATCH, &body);
        }
        if let Some(share) = self.world_share {
            body.clear();
            floats(&mut body, &[share]);
            record(&mut out, table::WORLD_SHARE, &body);
        }
        if !self.panels.is_empty() {
            body.clear();
            for entry in &self.panels {
                words(&mut body, &[entry.panel.len() as u32, entry.html.len() as u32]);
                body.extend_from_slice(entry.panel.as_bytes());
                body.extend_from_slice(&entry.html);
                body.resize(body.len().next_multiple_of(4), 0);
            }
            record(&mut out, table::PANELS, &body);
        }
        out
    }

    pub fn panels(body: &[u8]) -> Vec<PanelEntry> {
        let mut panels = Vec::new();
        let mut at = 0;
        while let (Some(name_len), Some(html_len)) = (word(body, at), word(body, at + 4)) {
            let (name_len, html_len) = (name_len as usize, html_len as usize);
            let Some(end) = (at + 8).checked_add(name_len).and_then(|end| end.checked_add(html_len)) else { break };
            let Some(bytes) = body.get(at + 8..end) else { break };
            let panel = String::from_utf8_lossy(&bytes[..name_len]).into_owned();
            panels.push(PanelEntry { panel, html: bytes[name_len..].to_vec() });
            at = end.next_multiple_of(4);
        }
        panels
    }

    pub fn world_share(body: &[u8]) -> Option<f32> {
        float(body, 0)
    }

    pub fn ui_tints(body: &[u8]) -> Vec<(u32, [f32; 4])> {
        body.chunks_exact(20).filter_map(|entry| Some((word(entry, 0)?, four(entry, 4)?))).collect()
    }

    pub fn unit_tints(body: &[u8]) -> Vec<UnitTintEntry> {
        let factors = |entry: &[u8], at: usize| -> Option<Option<[f32; 4]>> { Some((word(entry, at)? != 0).then_some(four(entry, at + 4)?)) };
        body.chunks_exact(48)
            .filter_map(|entry| {
                let unit = u64::from_le_bytes(entry.get(..8)?.try_into().ok()?);
                Some(UnitTintEntry { unit, multiply: factors(entry, 8)?, player_color: factors(entry, 28)? })
            })
            .collect()
    }

    pub fn target_watch(body: &[u8]) -> Vec<TargetKey> {
        let mut targets = Vec::new();
        let mut at = 0;
        while let (Some(kind), Some(target_box), Some(id), Some(length)) =
            (word(body, at), word(body, at + 4), body.get(at + 8..at + 16), word(body, at + 16))
        {
            let Some(name) = body.get(at + 20..at + 20 + length as usize) else { break };
            let Ok(id) = id.try_into().map(u64::from_le_bytes) else { break };
            targets.push(TargetKey { kind: kind as u8, target_box: target_box as u8, id, name: String::from_utf8_lossy(name).into_owned() });
            at = (at + 20 + length as usize).next_multiple_of(4);
        }
        targets
    }

    pub fn cursor_scale(body: &[u8]) -> Option<(f32, [f32; 2])> {
        Some((float(body, 0)?, [float(body, 4)?, float(body, 8)?]))
    }

    /// The records of `bytes`, kind and body, in order; a cut record ends them.
    pub fn records(bytes: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
        let mut at = 0;
        std::iter::from_fn(move || {
            let (kind, length) = (word(bytes, at)?, word(bytes, at + 4)? as usize);
            let body = bytes.get(at + 8..at + 8 + length)?;
            at = (at + 8 + length).next_multiple_of(4);
            Some((kind, body))
        })
    }

    pub fn hidden(body: &[u8]) -> u32 {
        word(body, 0).unwrap_or(0)
    }

    pub fn filter(body: &[u8]) -> Option<FilterEntry> {
        let at = |index: usize| word(body, index * 4);
        let params = [at(2)?, at(3)?, at(4)?, at(5)?].map(f32::from_bits);
        Some(FilterEntry { kind: at(0)?, strength: f32::from_bits(at(1)?), params })
    }

    pub fn fonts(body: &[u8]) -> Vec<FontEntry> {
        let mut fonts = Vec::new();
        let mut at = 0;
        while let (Some(number), Some(size), Some(weight), Some(italic), Some(length)) =
            (word(body, at), word(body, at + 4), word(body, at + 8), word(body, at + 12), word(body, at + 16))
        {
            let Some(name) = body.get(at + 20..at + 20 + length as usize) else { break };
            let name = String::from_utf8_lossy(name).into_owned();
            fonts.push(FontEntry { number, size: f32::from_bits(size), weight, italic: italic != 0, name });
            at = (at + 20 + length as usize).next_multiple_of(4);
        }
        fonts
    }

    pub fn images(body: &[u8]) -> Vec<ImageEntry> {
        body.chunks_exact(ImageEntry::BYTES).filter_map(ImageEntry::read).collect()
    }

    pub fn capture(body: &[u8]) -> Option<Capture> {
        let (flags, resolution, count) = (word(body, 0)?, word(body, 4)?, word(body, 8)? as usize);
        let rects = (0..count)
            .map(|index| {
                let at = 12 + index * 16;
                Some([word(body, at)?, word(body, at + 4)?, word(body, at + 8)?, word(body, at + 12)?].map(|value| value as i32))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Capture { flags, resolution, rects })
    }
}

/// What a capture does with an event. The bits of the mouse buttons pressed inside it are kept in `held`, so the
/// buttons it took go on to it until they come up, wherever the pointer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Queued and kept from the game.
    Keep,
    /// Queued, and the game gets it too.
    Watch,
    /// Neither.
    Pass,
}

impl Capture {
    pub fn is_empty(&self) -> bool {
        self.flags == 0 && self.rects.is_empty()
    }

    fn inside(&self, event: &InputEvent) -> bool {
        let (x, y) = match self.resolution {
            crate::draw::resolution::RENDER => (event.render_x, event.render_y),
            _ => (event.x as f32, event.y as f32),
        };
        self.rects.iter().any(|&[left, top, right, bottom]| x >= left as f32 && x < right as f32 && y >= top as f32 && y < bottom as f32)
    }

    pub fn take(&self, event: &InputEvent, held: &mut u32) -> Taken {
        use input_kind::*;
        let watch = if self.flags & capture::WATCH != 0 { Taken::Watch } else { Taken::Pass };
        let button = |event: &InputEvent| 1u32 << event.button;
        let mine = match event.kind {
            KEY_DOWN | KEY_UP | CHAR | IME_START | IME_UPDATE | IME_RESULT | IME_END => self.flags & capture::KEYBOARD != 0,
            MOUSE_DOWN | MOUSE_DOUBLE => {
                let mine = self.flags & capture::MOUSE != 0 || *held != 0 || self.inside(event);
                if mine {
                    *held |= button(event);
                }
                mine
            }
            MOUSE_UP => {
                let mine = *held & button(event) != 0;
                *held &= !button(event);
                mine
            }
            MOUSE_MOVE | MOUSE_WHEEL | MOUSE_HWHEEL => self.flags & capture::MOUSE != 0 || *held != 0 || self.inside(event),
            FOCUS_LOST => {
                *held = 0;
                return if self.is_empty() { Taken::Pass } else { Taken::Watch };
            }
            _ => return if self.is_empty() { Taken::Pass } else { Taken::Watch },
        };
        if mine {
            Taken::Keep
        } else {
            watch
        }
    }
}

/// The session `session` of process `holder` on game `pid`, whose objects carry these numbers in their names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionNames {
    pub pid: u32,
    pub holder: u32,
    pub session: u32,
}

#[cfg(windows)]
impl SessionNames {
    pub fn of(&self, what: std::fmt::Arguments) -> Vec<u16> {
        crate::names::overlay_object_name(self.pid, self.holder, self.session, what)
    }
}

#[cfg(windows)]
pub use buffers::{SwapReader, SwapWriter};

#[cfg(windows)]
mod buffers {
    use super::{SessionNames, Swap, BUFFER_DATA};
    use crate::mapping::{create_new_view, open_view, View};
    use std::sync::atomic::Ordering::{Acquire, Release};
    use windows_sys::Win32::System::Memory::FILE_MAP_READ;

    const FIRST_CAPACITY: usize = 64 << 10;

    fn name(names: &SessionNames, kind: &str, index: u32, generation: u32) -> Vec<u16> {
        names.of(format_args!("{kind}{index}_{generation}"))
    }

    /// The writer's side of a [`Swap`]: its buffers, each with the generation and the capacity it was made at.
    pub struct SwapWriter {
        kind: &'static str,
        back: u32,
        buffers: [Option<(u32, View, usize)>; 3],
    }

    impl SwapWriter {
        pub fn new(kind: &'static str) -> Self {
            Self { kind, back: Swap::WRITER_FIRST, buffers: [None, None, None] }
        }

        /// Writes `len` bytes with `fill` into the writer's buffer and hands it over. False when no buffer of that size
        /// can be made.
        pub fn publish(&mut self, swap: &Swap, names: &SessionNames, len: usize, fill: impl FnOnce(&mut [u8])) -> bool {
            let index = self.back as usize;
            let needed = BUFFER_DATA + len;
            if self.buffers[index].as_ref().is_none_or(|(_, _, capacity)| *capacity < needed) {
                let generation = self.buffers[index].as_ref().map_or(1, |(generation, _, _)| generation + 1);
                let capacity = needed.next_power_of_two().max(FIRST_CAPACITY);
                let Some(view) = create_new_view(&name(names, self.kind, self.back, generation), capacity) else { return false };
                self.buffers[index] = Some((generation, view, capacity));
            }
            let Some((generation, view, capacity)) = &self.buffers[index] else { return false };
            let base = view.view.Value.cast::<u8>();
            unsafe {
                base.cast::<u64>().write(len as u64);
                base.add(8).cast::<u64>().write(*capacity as u64);
                fill(std::slice::from_raw_parts_mut(base.add(BUFFER_DATA), len));
            }
            swap.generations[index].store(*generation, Release);
            match swap.publish(self.back) {
                Some(back) => {
                    self.back = back;
                    true
                }
                None => false,
            }
        }
    }

    /// The reader's side of a [`Swap`]: the buffer it holds and the mappings it opened, by generation.
    pub struct SwapReader {
        kind: &'static str,
        front: u32,
        views: [Option<(u32, View)>; 3],
    }

    impl SwapReader {
        pub fn new(kind: &'static str) -> Self {
            Self { kind, front: Swap::READER_FIRST, views: [None, None, None] }
        }

        /// The bytes the writer handed over last; `None` when nothing came since, or its buffer cannot be opened.
        pub fn take(&mut self, swap: &Swap, names: &SessionNames) -> Option<&[u8]> {
            self.front = swap.take(self.front)?;
            let index = self.front as usize;
            let generation = swap.generations[index].load(Acquire);
            if self.views[index].as_ref().is_none_or(|(known, _)| *known != generation) {
                self.views[index] = open_view(&name(names, self.kind, self.front, generation), FILE_MAP_READ, 0).map(|view| (generation, view));
            }
            let (_, view) = self.views[index].as_ref()?;
            let base = view.view.Value.cast::<u8>().cast_const();
            let len = usize::try_from(unsafe { base.cast::<u64>().read() }).ok()?;
            BUFFER_DATA.checked_add(len).filter(|end| *end <= view.len)?;
            Some(unsafe { std::slice::from_raw_parts(base.add(BUFFER_DATA), len) })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::AtomicU32;

        #[test]
        fn a_buffer_whose_head_names_more_than_it_maps_is_not_read() {
            let names = SessionNames { pid: std::process::id(), holder: std::process::id(), session: 0xbad0 };
            let swap = Swap { middle: AtomicU32::new(0), generations: Default::default() };
            swap.reset();
            let mut writer = SwapWriter::new("garbage");
            let mut reader = SwapReader::new("garbage");
            assert!(writer.publish(&swap, &names, 3, |out| out.copy_from_slice(b"abc")));
            assert_eq!(reader.take(&swap, &names), Some(&b"abc"[..]));
            for len in [u64::MAX, (FIRST_CAPACITY - BUFFER_DATA + 1) as u64, u64::MAX - BUFFER_DATA as u64 + 1] {
                let back = writer.back as usize;
                assert!(writer.publish(&swap, &names, 0, |_| {}));
                let (_, view, _) = writer.buffers[back].as_ref().unwrap();
                unsafe { view.view.Value.cast::<u64>().write(len) };
                assert_eq!(reader.take(&swap, &names), None, "{len}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::input_button;

    fn ring() -> Box<EventRing> {
        unsafe { Box::new_zeroed().assume_init() }
    }

    fn key(code: u32) -> InputEvent {
        InputEvent { kind: input_kind::KEY_DOWN, key: code, ..InputEvent::default() }
    }

    #[test]
    fn the_blocks_have_one_layout_in_both_bit_widths() {
        assert_eq!(std::mem::size_of::<EventEntry>(), 256);
        assert_eq!(std::mem::size_of::<EventRing>(), 64 + EVENTS * 256);
        assert_eq!(std::mem::size_of::<Place>(), 64);
        assert_eq!(std::mem::size_of::<SharedCursor>(), 56);
        assert_eq!(std::mem::size_of::<SharedTarget>(), 56);
        assert_eq!(std::mem::size_of::<OverlayBlock>(), 128 + SESSIONS * 64 + SESSIONS * TARGET_WATCHES * 56);
        assert_eq!(std::mem::size_of::<ListHead>(), 168);
        assert_eq!(std::mem::size_of::<ImageEntry>(), ImageEntry::BYTES);
    }

    #[test]
    fn a_swap_hands_the_reader_the_newest_buffer_whole() {
        let swap = Swap { middle: AtomicU32::new(0), generations: Default::default() };
        swap.reset();
        let (mut back, mut front) = (Swap::WRITER_FIRST, Swap::READER_FIRST);
        assert_eq!(swap.take(front), None);
        let first = back;
        back = swap.publish(back).unwrap();
        let second = back;
        back = swap.publish(back).unwrap();
        front = swap.take(front).unwrap();
        assert_eq!(front, second);
        assert_eq!(swap.take(front), None);
        assert_ne!(back, front);
        let third = back;
        back = swap.publish(back).unwrap();
        assert_ne!(back, front);
        assert_eq!(swap.take(front), Some(third));
        assert!(first != second && second != third);
    }

    #[test]
    fn a_middle_that_holds_no_buffer_hands_over_none() {
        let swap = Swap { middle: AtomicU32::new(FRESH | 3), generations: Default::default() };
        assert_eq!(swap.take(Swap::READER_FIRST), None);
        swap.middle.store(3, Relaxed);
        assert_eq!(swap.publish(Swap::WRITER_FIRST), None);
    }

    #[test]
    fn a_reader_takes_events_in_order_and_counts_the_ones_it_lost() {
        let ring = ring();
        let mut reader = EventReader::new(&ring);
        let mut out = [InputEvent::default(); 8];
        let mut text = String::new();
        assert_eq!(reader.read(&ring, &mut out, &mut text), (0, 0));
        for code in 0..3 {
            ring.push(&key(code), "");
        }
        assert_eq!(reader.read(&ring, &mut out, &mut text), (3, 0));
        assert_eq!(out[..3].iter().map(|event| event.key).collect::<Vec<_>>(), [0, 1, 2]);
        for code in 0..EVENTS as u32 + 10 {
            ring.push(&key(code), "");
        }
        let (count, lost) = reader.read(&ring, &mut out, &mut text);
        assert_eq!((count, lost), (8, 10));
        assert_eq!(out[0].key, 10);
        let mut all = vec![InputEvent::default(); EVENTS];
        assert_eq!(reader.read(&ring, &mut all, &mut text), (EVENTS - 8, 0));
        assert_eq!(all[EVENTS - 9].key, EVENTS as u32 + 9);
    }

    #[test]
    fn an_event_with_text_ends_the_batch_and_long_text_is_cut_at_a_character() {
        let ring = ring();
        let mut reader = EventReader::new(&ring);
        let update = InputEvent { kind: input_kind::IME_UPDATE, ..InputEvent::default() };
        ring.push(&key(1), "");
        ring.push(&update, "한글");
        ring.push(&InputEvent { kind: input_kind::IME_RESULT, ..InputEvent::default() }, &"가".repeat(100));
        ring.push(&key(2), "");
        let (mut out, mut text) = ([InputEvent::default(); 8], String::new());
        assert_eq!(reader.read(&ring, &mut out, &mut text), (2, 0));
        assert_eq!(text, "한글");
        assert_eq!(reader.read(&ring, &mut out, &mut text), (1, 0));
        assert_eq!(text, "가".repeat(EVENT_TEXT / 3));
        assert_eq!(reader.read(&ring, &mut out, &mut text), (1, 0));
        assert_eq!(out[0].key, 2);
    }

    #[test]
    fn tables_come_back_as_they_were_written() {
        let tables = Tables {
            hidden: 3,
            filter: Some(FilterEntry { kind: 1, strength: 0.5, params: [0.1, 0.2, 0.3, 0.4] }),
            fonts: vec![
                FontEntry { number: 1, size: 18.5, weight: 700, italic: true, name: "Segoe UI".to_owned() },
                FontEntry { number: 9, size: 12.0, weight: 400, italic: false, name: "맑은 고딕".to_owned() },
            ],
            images: vec![ImageEntry {
                place: 2,
                token: 7,
                number: 5,
                source: image_source::SHARED,
                width: 4,
                height: 3,
                flags: 1,
                padding: 0,
                handle: 0x1234_5678_9abc,
            }],
            capture: Some(Capture { flags: capture::WATCH, resolution: 1, rects: vec![[0, 1, 2, 3], [-4, -5, 60, 70]] }),
            ui_tints: vec![(4, [0.5, 1.0, 1.0, 0.25]), (1 << 15, [2.0, 2.0, 2.0, 1.0])],
            unit_tints: vec![
                UnitTintEntry { unit: 0x0002_0001, multiply: Some([1.0, 0.2, 0.2, 1.0]), player_color: None },
                UnitTintEntry { unit: 7, multiply: None, player_color: Some([0.0, 0.0, 1.0, 1.0]) },
            ],
            cursor_scale: Some((2.5, [0.5, 0.5])),
            cursor_watch: true,
            target_watch: vec![
                TargetKey { kind: 1, target_box: 1, id: 0x0001_0005, name: String::new() },
                TargetKey { kind: 3, target_box: 0, id: 1, name: "Minimap".to_owned() },
            ],
            world_share: Some(1.0),
            panels: vec![
                PanelEntry { panel: "OptionsPanel".to_owned(), html: b"<script src=\"x.js\"></script>".to_vec() },
                PanelEntry { panel: "A".to_owned(), html: "<p>한</p>".as_bytes().to_vec() },
            ],
        };
        let bytes = tables.encode();
        let mut read = Tables::default();
        for (kind, body) in Tables::records(&bytes) {
            match kind {
                table::HIDDEN => read.hidden = Tables::hidden(body),
                table::FILTER => read.filter = Tables::filter(body),
                table::FONTS => read.fonts = Tables::fonts(body),
                table::IMAGES => read.images = Tables::images(body),
                table::CAPTURE => read.capture = Tables::capture(body),
                table::UI_TINTS => read.ui_tints = Tables::ui_tints(body),
                table::UNIT_TINTS => read.unit_tints = Tables::unit_tints(body),
                table::CURSOR_SCALE => read.cursor_scale = Tables::cursor_scale(body),
                table::CURSOR_WATCH => read.cursor_watch = true,
                table::TARGET_WATCH => read.target_watch = Tables::target_watch(body),
                table::WORLD_SHARE => read.world_share = Tables::world_share(body),
                table::PANELS => read.panels = Tables::panels(body),
                _ => panic!("{kind}"),
            }
        }
        assert_eq!(read, tables);
        assert_eq!(Tables::records(&Tables::default().encode()).count(), 0);
        assert_eq!(Tables::records(&bytes[..bytes.len() - 1]).count(), 11, "a cut record ends them");
    }

    #[test]
    fn a_cursor_reads_back_as_the_render_wrote_it() {
        let shared: SharedCursor = unsafe { std::mem::zeroed() };
        assert_eq!(shared.read().map(|copy| copy.written), Some(0), "nothing written yet");
        let copy = CursorCopy {
            drawn: true,
            hidden: true,
            place: crate::scene::CursorPlace { render: [1.0, 2.0, 33.0, 34.0], game: [0.5, 1.0, 16.5, 17.0] },
            written: 9,
        };
        shared.write(&copy);
        assert_eq!(shared.read(), Some(copy));
        assert_eq!(shared.seq.load(Relaxed) % 2, 0);
    }
    #[test]
    fn a_target_reads_back_as_the_render_wrote_it() {
        let shared: SharedTarget = unsafe { std::mem::zeroed() };
        let copy = TargetCopy {
            shown: true,
            key: 4,
            place: crate::scene::CursorPlace { render: [10.0, 20.0, 30.0, 40.0], game: [5.0, 10.0, 15.0, 20.0] },
            written: 12,
        };
        shared.write(&copy);
        assert_eq!(shared.read(), Some(copy));
        assert_eq!(shared.seq.load(Relaxed) % 2, 0);
    }

    fn mouse(kind: u8, x: i32, y: i32) -> InputEvent {
        InputEvent { kind, button: input_button::LEFT, x, y, render_x: x as f32 * 2.0, render_y: y as f32 * 2.0, ..InputEvent::default() }
    }

    #[test]
    fn a_capture_takes_the_mouse_inside_its_rectangles_and_follows_a_drag_out_of_them() {
        use input_kind::*;
        let capture = Capture { flags: 0, resolution: crate::draw::resolution::GAME, rects: vec![[10, 10, 20, 20]] };
        let mut held = 0;
        assert_eq!(capture.take(&mouse(MOUSE_MOVE, 5, 5), &mut held), Taken::Pass);
        assert_eq!(capture.take(&mouse(MOUSE_MOVE, 10, 19), &mut held), Taken::Keep);
        assert_eq!(capture.take(&mouse(MOUSE_MOVE, 20, 10), &mut held), Taken::Pass);
        assert_eq!(capture.take(&mouse(MOUSE_DOWN, 15, 15), &mut held), Taken::Keep);
        assert_eq!(capture.take(&mouse(MOUSE_MOVE, 300, 300), &mut held), Taken::Keep);
        assert_eq!(capture.take(&mouse(MOUSE_UP, 300, 300), &mut held), Taken::Keep);
        assert_eq!(capture.take(&mouse(MOUSE_MOVE, 300, 300), &mut held), Taken::Pass);
        assert_eq!(capture.take(&mouse(MOUSE_DOWN, 300, 300), &mut held), Taken::Pass);
        assert_eq!(capture.take(&mouse(MOUSE_UP, 15, 15), &mut held), Taken::Pass);
        assert_eq!(capture.take(&key(65), &mut held), Taken::Pass);
        assert_eq!(capture.take(&mouse(FOCUS_LOST, 0, 0), &mut held), Taken::Watch);

        let render = Capture { flags: capture::WATCH, resolution: crate::draw::resolution::RENDER, rects: vec![[20, 20, 40, 40]] };
        assert_eq!(render.take(&mouse(MOUSE_MOVE, 10, 10), &mut held), Taken::Keep);
        assert_eq!(render.take(&mouse(MOUSE_MOVE, 30, 30), &mut held), Taken::Watch);
        let unknown = InputEvent { render_x: f32::NAN, render_y: f32::NAN, ..mouse(MOUSE_MOVE, 10, 10) };
        assert_eq!(render.take(&unknown, &mut held), Taken::Watch);
    }

    #[test]
    fn a_capture_of_the_keyboard_or_the_mouse_takes_all_of_it() {
        use input_kind::*;
        let mut held = 0;
        let keyboard = Capture { flags: capture::KEYBOARD, ..Capture::default() };
        for kind in [KEY_DOWN, KEY_UP, CHAR, IME_START, IME_UPDATE, IME_RESULT, IME_END] {
            assert_eq!(keyboard.take(&InputEvent { kind, ..InputEvent::default() }, &mut held), Taken::Keep, "{kind}");
        }
        assert_eq!(keyboard.take(&mouse(MOUSE_DOWN, 1, 1), &mut held), Taken::Pass);
        let pointer = Capture { flags: capture::MOUSE, ..Capture::default() };
        assert_eq!(pointer.take(&mouse(MOUSE_WHEEL, 600, 400), &mut held), Taken::Keep);
        assert_eq!(pointer.take(&key(1), &mut held), Taken::Pass);
        assert_eq!(pointer.take(&mouse(MOUSE_LEAVE, 0, 0), &mut held), Taken::Watch);
    }

    #[test]
    fn a_drag_ends_at_the_capture_that_took_its_press_when_another_takes_the_whole_mouse_meanwhile() {
        use input_kind::*;
        let dragging = Capture { flags: 0, resolution: crate::draw::resolution::GAME, rects: vec![[0, 0, 10, 10]] };
        let grabbing = Capture { flags: capture::MOUSE, ..Capture::default() };
        let (mut drag_held, mut grab_held) = (0, 0);
        assert_eq!(dragging.take(&mouse(MOUSE_DOWN, 5, 5), &mut drag_held), Taken::Keep);
        assert_eq!(grabbing.take(&mouse(MOUSE_MOVE, 50, 50), &mut grab_held), Taken::Keep);
        assert_eq!(grabbing.take(&mouse(MOUSE_UP, 50, 50), &mut grab_held), Taken::Pass, "the press came before its capture");
        assert_eq!(dragging.take(&mouse(MOUSE_UP, 50, 50), &mut drag_held), Taken::Keep);
        assert_eq!(drag_held, 0);
        assert_eq!(grabbing.take(&mouse(MOUSE_DOWN, 50, 50), &mut grab_held), Taken::Keep);
        assert_eq!(grabbing.take(&mouse(MOUSE_UP, 50, 50), &mut grab_held), Taken::Keep);
    }
}
