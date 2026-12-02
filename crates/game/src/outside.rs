//! The in-game DLL's side of the overlay block: what the sessions of other processes draw. A thread takes each session's
//! list and tables as they come and puts them where the sessions of this process put theirs, under an owner of its own,
//! so the render draws them the same way and takes nothing from the block; the session's end, or its process's, takes
//! them out again.

use std::borrow::Cow;
use std::collections::HashMap;
use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::null;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicIsize, AtomicU32};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bwrapi_protocol::draw::{image_state, DrawShape, TEXT_COLORS};
use bwrapi_protocol::mapping::{create_view, open_view, View};
use bwrapi_protocol::names::{overlay_name, overlay_wake_name};
use bwrapi_protocol::overlay::{
    answer, composer, image_source, reply, table, Capture, CursorCopy, FontEntry, ImageEntry, OverlayBlock, PanelEntry, Place, Replies, SessionNames,
    SwapReader, Tables, TargetCopy, TargetKey, UnitTintEntry, BUFFER_DATA, IMAGE_PLACES, OVERLAY_VERSION, SESSIONS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, GetLastError, DUPLICATE_SAME_ACCESS, ERROR_FILE_NOT_FOUND, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, FILE_MAP_READ};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenEventW, OpenProcess, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    WaitOnAddress, WakeByAddressAll, EVENT_MODIFY_STATE, PROCESS_DUP_HANDLE, PROCESS_SYNCHRONIZE,
};

use crate::draw::{self, Bytes, DrawError};
use crate::gpu;
use crate::queue::{self, InputQueue};
use crate::scene::{self, CursorScale, UnitTint};

/// The parts of a draw list the render draws, read from the bytes a session of another process handed over.
pub struct ListParts<'a> {
    pub shapes: Cow<'a, [DrawShape]>,
    pub text: &'a [u8],
    pub pixels: &'a [u8],
    pub palette: bool,
    pub sharp: bool,
    pub text_colors: [u32; TEXT_COLORS],
}

/// Reads a list buffer as the ABI's draw call reads its list, `None` for one it refuses.
pub type ListReader = for<'a> fn(&'a [u8]) -> Option<ListParts<'a>>;

static READER: OnceLock<ListReader> = OnceLock::new();

pub fn read_lists_with(reader: ListReader) {
    let _ = READER.set(reader);
}

struct Shared {
    block: &'static OverlayBlock,
    wake: HANDLE,
    render_events: [AtomicIsize; SESSIONS],
    /// Renders inside their pass over `render_events`; a session's event is closed only while none is.
    signaling: AtomicU32,
    /// Threads of this process that wait for a render.
    waiting: AtomicU32,
    /// Sessions of other processes that read the game cursor; while none does the render copies none.
    cursor_watchers: AtomicU32,
    /// The targets each place's session reads the rectangles of.
    target_watches: std::sync::Mutex<Vec<(usize, Vec<(TargetKey, u64)>)>>,
    watching_targets: AtomicU32,
}

// The block and the events are shared objects every thread may use.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// Makes the block and starts the thread that serves it; once per process. False when the system makes no block.
pub(crate) fn start() -> bool {
    if SHARED.get().is_some() {
        return true;
    }
    let pid = unsafe { GetCurrentProcessId() };
    let Some(view) = create_view(&overlay_name(pid), size_of::<OverlayBlock>()) else { return false };
    let block = unsafe { &*view.view.Value.cast::<OverlayBlock>() };
    std::mem::forget(view);
    let wake = unsafe { CreateEventW(null(), 0, 0, overlay_wake_name(pid).as_ptr()) };
    if wake == 0 {
        return false;
    }
    for place in &block.places {
        place.reset();
        place.owner.store(0, Relaxed);
    }
    block.screen_parts.store(u32::from(crate::scene_supported()), Relaxed);
    block.version.store(OVERLAY_VERSION, Release);
    let shared = Shared {
        block,
        wake,
        render_events: std::array::from_fn(|_| AtomicIsize::new(0)),
        signaling: AtomicU32::new(0),
        waiting: AtomicU32::new(0),
        cursor_watchers: AtomicU32::new(0),
        target_watches: std::sync::Mutex::new(Vec::new()),
        watching_targets: AtomicU32::new(0),
    };
    if SHARED.set(shared).is_err() {
        return true;
    }
    std::thread::Builder::new().name("bwrapi-outside".to_owned()).spawn(|| serve(SHARED.get().expect("set above"))).is_ok()
}

fn composer_state() -> u32 {
    match gpu::state() {
        gpu::State::Ready(_) => composer::READY,
        gpu::State::Pending => composer::PENDING,
        gpu::State::Unusable => composer::UNUSABLE,
    }
}

pub(crate) fn composer_ready() -> bool {
    composer_state() == composer::READY
}

/// Counts a screen update and tells the sessions that wait for one; the render's only cost of the other processes.
pub(crate) fn rendered() {
    let Some(shared) = SHARED.get() else { return };
    shared.block.composer.store(composer_state(), Relaxed);
    let renders = shared.block.renders.fetch_add(1, Release) + 1;
    if shared.cursor_watchers.load(Relaxed) != 0 {
        if let Some(cursor) = scene::last_cursor() {
            let copy = CursorCopy {
                drawn: cursor.is_some(),
                hidden: cursor.is_some_and(|cursor| cursor.hidden),
                place: cursor.map(|cursor| cursor.place).unwrap_or_default(),
                written: renders,
            };
            shared.block.cursor.write(&copy);
        }
    }
    if shared.watching_targets.load(Relaxed) != 0 {
        if let Some(frame) = crate::anchor::frame() {
            for (index, keys) in crate::lock(&shared.target_watches).iter() {
                for (slot, (key, start)) in shared.block.targets[*index].iter().zip(keys) {
                    if frame.number <= *start {
                        continue;
                    }
                    let place = crate::anchor::read(&frame, key);
                    slot.write(&TargetCopy { shown: place.is_some(), key: key.tag(), place: place.unwrap_or_default(), written: renders });
                }
            }
        }
    }
    shared.signaling.fetch_add(1, SeqCst);
    for event in &shared.render_events {
        let event = event.load(SeqCst);
        if event != 0 {
            unsafe { SetEvent(event) };
        }
    }
    shared.signaling.fetch_sub(1, SeqCst);
    if shared.waiting.load(Acquire) != 0 {
        unsafe { WakeByAddressAll(std::ptr::addr_of!(shared.block.renders).cast()) };
    }
}

/// Waits up to `timeout` for the count of screen updates to pass `seen`; the count, or `None` when it did not. `None`
/// at once in a process that serves no block.
pub(crate) fn wait_render(seen: u64, timeout: Duration) -> Option<u64> {
    let shared = SHARED.get()?;
    let renders = &shared.block.renders;
    let deadline = std::time::Instant::now() + timeout;
    shared.waiting.fetch_add(1, SeqCst);
    let result = loop {
        let now = renders.load(Acquire);
        if now > seen {
            break Some(now);
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break None;
        }
        let millis = left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32;
        unsafe { WaitOnAddress(std::ptr::addr_of!(*renders).cast(), std::ptr::addr_of!(now).cast(), size_of::<u64>(), millis) };
    };
    shared.waiting.fetch_sub(1, SeqCst);
    result
}

pub(crate) fn renders() -> u64 {
    SHARED.get().map_or(0, |shared| shared.block.renders.load(Acquire))
}

fn serve(shared: &'static Shared) {
    let mut slots: Vec<Slot> = (0..SESSIONS).map(|_| Slot::Free).collect();
    loop {
        let mut handles = vec![shared.wake];
        handles.extend(slots.iter().filter_map(Slot::holder).map(|holder| holder.process).filter(|process| *process != 0));
        let pending = slots.iter().any(|slot| matches!(slot, Slot::Taken(remote) if remote.pending()));
        unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, if pending { 15 } else { 1000 }) };
        for (index, (place, slot)) in shared.block.places.iter().zip(slots.iter_mut()).enumerate() {
            if catch_unwind(AssertUnwindSafe(|| follow(shared, index, place, slot))).is_err() {
                let owner = place.owner.load(Acquire);
                let _ = catch_unwind(AssertUnwindSafe(|| end(shared, index, slot)));
                *slot = Slot::Free;
                release(place, owner);
            }
        }
    }
}

/// What the DLL knows of a place's holder.
enum Slot {
    Free,
    Taken(Remote),
    /// A holder whose objects the DLL cannot open keeps its place, which tells it so, until it closes or ends.
    Unreachable(Holder),
}

impl Slot {
    fn holder(&self) -> Option<&Holder> {
        match self {
            Slot::Free => None,
            Slot::Taken(remote) => Some(&remote.holder),
            Slot::Unreachable(holder) => Some(holder),
        }
    }
}

fn follow(shared: &Shared, index: usize, place: &Place, slot: &mut Slot) {
    let owner = place.owner.load(Acquire);
    if let Some(holder) = slot.holder() {
        if holder.owner != owner || place.closed.load(Acquire) != 0 || holder.exited() {
            let holder = holder.owner;
            end(shared, index, slot);
            release(place, holder);
        } else if let Slot::Taken(remote) = slot {
            remote.follow(shared, index, place);
        }
        return;
    }
    let session = place.session.load(Acquire);
    if owner == 0 || session == 0 {
        return;
    }
    if place.closed.load(Acquire) != 0 {
        release(place, owner);
        return;
    }
    let Some(holder) = Holder::open(owner, session) else {
        release(place, owner);
        return;
    };
    match Remote::attach(holder) {
        Ok(mut remote) => {
            place.answer.store(answer::TAKEN, Release);
            remote.follow(shared, index, place);
            *slot = Slot::Taken(remote);
        }
        Err(holder) => {
            place.answer.store(answer::UNREACHABLE, Release);
            *slot = Slot::Unreachable(holder);
        }
    }
}

/// Ends the slot's session, and forgets its holder.
fn end(shared: &Shared, index: usize, slot: &mut Slot) {
    if let Slot::Taken(remote) = std::mem::replace(slot, Slot::Free) {
        remote.end(shared, index);
    }
}

/// Frees the place of `owner`, as new for the next holder.
fn release(place: &Place, owner: u64) {
    if owner == 0 || place.owner.load(Acquire) != owner {
        return;
    }
    place.reset();
    let _ = place.owner.compare_exchange(owner, 0, Release, Relaxed);
}

/// Pixels another process filled in a mapping of its own, which the image reads where they lie.
struct Mapped {
    view: View,
    len: usize,
}

// The mapping is not written once it was handed over.
unsafe impl Sync for Mapped {}

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.view.view.Value.cast::<u8>().add(BUFFER_DATA), self.len) }
    }
}

struct Shown {
    entry: ImageEntry,
    state: u32,
    /// This process's copy of a shared NT handle, while it may still be opened.
    handle: HANDLE,
}

impl Drop for Shown {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// The process that holds a place, and the names of its session's objects.
struct Holder {
    owner: u64,
    names: SessionNames,
    /// 0 when the process cannot be opened, as one that runs elevated cannot from a game that does not.
    process: HANDLE,
}

impl Holder {
    fn open(owner: u64, session: u32) -> Option<Self> {
        if bwrapi_protocol::owner::gone(owner) {
            return None;
        }
        let pid = owner as u32;
        let mut process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_DUP_HANDLE, 0, pid) };
        if process == 0 {
            process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        }
        Some(Self { owner, names: SessionNames { pid: unsafe { GetCurrentProcessId() }, holder: pid, session }, process })
    }

    /// A process that cannot be opened is there while the session's mark is: the system drops it with the process.
    fn exited(&self) -> bool {
        if self.process != 0 {
            return unsafe { WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 };
        }
        let mark = unsafe { OpenEventW(PROCESS_SYNCHRONIZE, 0, self.names.of(format_args!("alive")).as_ptr()) };
        if mark != 0 {
            unsafe { CloseHandle(mark) };
            return false;
        }
        unsafe { GetLastError() == ERROR_FILE_NOT_FOUND }
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        if self.process != 0 {
            unsafe { CloseHandle(self.process) };
        }
    }
}

/// A session of another process that holds a place.
struct Remote {
    holder: Holder,
    /// The owner its lists, images, fonts and the rest go by in this process: the address of a box it holds.
    key: Box<u64>,
    lists: SwapReader,
    tables: SwapReader,
    queue: Arc<InputQueue>,
    queued: bool,
    replies: View,
    render: HANDLE,
    /// The render sets `render` at each screen update.
    rendering: bool,
    applied: HashMap<u32, Vec<u8>>,
    fonts: Vec<FontEntry>,
    images: Vec<Shown>,
    /// The session reads the game cursor, one of `Shared::cursor_watchers`.
    watching: bool,
}

impl Remote {
    fn attach(holder: Holder) -> Result<Self, Holder> {
        let names = &holder.names;
        let opened = (|| {
            let ring = size_of::<bwrapi_protocol::overlay::EventRing>();
            let input = open_view(&names.of(format_args!("input")), FILE_MAP_ALL_ACCESS, ring).filter(|view| view.len >= ring)?;
            let replies = open_view(&names.of(format_args!("replies")), FILE_MAP_ALL_ACCESS, size_of::<Replies>())
                .filter(|view| view.len >= size_of::<Replies>())?;
            let render = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, names.of(format_args!("render")).as_ptr()) };
            (render != 0).then_some((input, replies, render))
        })();
        let Some((input, replies, render)) = opened else { return Err(holder) };
        Ok(Self {
            holder,
            key: Box::new(0),
            lists: SwapReader::new("list"),
            tables: SwapReader::new("tables"),
            queue: Arc::new(InputQueue::mapped(input)),
            queued: false,
            replies,
            render,
            rendering: false,
            applied: HashMap::new(),
            fonts: Vec::new(),
            images: Vec::new(),
            watching: false,
        })
    }

    fn owner(&self) -> usize {
        std::ptr::addr_of!(*self.key) as usize
    }

    fn pending(&self) -> bool {
        self.images.iter().any(|shown| shown.state == image_state::PENDING)
    }

    fn follow(&mut self, shared: &Shared, index: usize, place: &Place) {
        if !self.rendering && place.render_wait.load(Acquire) != 0 {
            shared.render_events[index].store(self.render, SeqCst);
            self.rendering = true;
            // An update between the session's look and the store above set nothing.
            unsafe { SetEvent(self.render) };
        }
        let owner = self.owner();
        let names = self.holder.names;
        if let (Some(bytes), Some(reader)) = (self.lists.take(&place.lists, &names), READER.get()) {
            if let Some(list) = reader(bytes) {
                let _ = draw::set(owner, &list.shapes, list.text, list.pixels, list.palette, list.sharp, &list.text_colors);
                wake_render();
            }
        }
        if let Some(bytes) = self.tables.take(&place.tables, &names).map(<[u8]>::to_vec) {
            self.apply(shared, index, &bytes);
            wake_render();
        }
        self.refresh();
    }

    /// Applies each table that changed since the last, and clears each that is no longer there.
    fn apply(&mut self, shared: &Shared, index: usize, bytes: &[u8]) {
        let owner = self.owner();
        let mut present = Vec::new();
        for (kind, body) in Tables::records(bytes) {
            present.push(kind);
            if self.applied.get(&kind).is_some_and(|applied| applied[..] == *body) {
                continue;
            }
            match kind {
                table::HIDDEN => hide(owner, Tables::hidden(body)),
                table::FILTER => match Tables::filter(body) {
                    Some(filter) => draw::set_filter(owner, filter.kind, filter.strength, &filter.params),
                    None => draw::clear_filter(owner),
                },
                table::FONTS => self.fonts(Tables::fonts(body)),
                table::IMAGES => self.images(Tables::images(body)),
                table::CAPTURE => self.capture(Tables::capture(body)),
                table::UI_TINTS => scene::set_tints(owner, &Tables::ui_tints(body)),
                table::UNIT_TINTS => tint_units(owner, &Tables::unit_tints(body)),
                table::CURSOR_SCALE => scale_cursor(owner, Tables::cursor_scale(body)),
                table::WORLD_SHARE => crate::world_share::set(owner, Tables::world_share(body)),
                table::CURSOR_WATCH => self.watch_cursor(shared),
                table::TARGET_WATCH => self.watch_targets(shared, index, Tables::target_watch(body)),
                table::PANELS => panel_html(owner, Tables::panels(body)),
                _ => {}
            }
            self.applied.insert(kind, body.to_vec());
        }
        let gone: Vec<u32> = self.applied.keys().copied().filter(|kind| !present.contains(kind)).collect();
        for kind in gone {
            self.applied.remove(&kind);
            match kind {
                table::HIDDEN => hide(owner, 0),
                table::FILTER => draw::clear_filter(owner),
                table::FONTS => self.fonts(Vec::new()),
                table::IMAGES => self.images(Vec::new()),
                table::CAPTURE => self.capture(None),
                table::UI_TINTS => scene::set_tints(owner, &[]),
                table::UNIT_TINTS => tint_units(owner, &[]),
                table::CURSOR_SCALE => scale_cursor(owner, None),
                table::WORLD_SHARE => crate::world_share::set(owner, None),
                table::TARGET_WATCH => self.watch_targets(shared, index, Vec::new()),
                table::PANELS => crate::panel_pages::remove(owner),
                _ => {}
            }
        }
    }

    /// Replaces the targets the session watches, and the list the render copies their rectangles by.
    fn watch_targets(&mut self, shared: &Shared, index: usize, keys: Vec<TargetKey>) {
        let starts = crate::anchor::set_watches(self.owner(), &keys);
        let mut watches = crate::lock(&shared.target_watches);
        watches.retain(|(place, _)| *place != index);
        if !keys.is_empty() {
            watches.push((index, keys.into_iter().zip(starts).collect()));
        }
        shared.watching_targets.store(watches.len() as u32, Relaxed);
    }

    /// Starts the scene's watch of the cursor for the session, and the render's copy of it into the block.
    fn watch_cursor(&mut self, shared: &Shared) {
        if !self.watching {
            let _ = scene::cursor_place(self.owner());
            shared.cursor_watchers.fetch_add(1, Relaxed);
            self.watching = true;
        }
    }

    fn fonts(&mut self, fonts: Vec<FontEntry>) {
        let owner = self.owner();
        for old in self.fonts.iter().filter(|old| !fonts.iter().any(|font| font.number == old.number)) {
            let _ = draw::set_font(owner, old.number, None, 0.0, 0, false);
        }
        for font in fonts.iter().filter(|font| !self.fonts.contains(font)) {
            let _ = draw::set_font(owner, font.number, Some(&font.name), font.size, font.weight, font.italic);
        }
        self.fonts = fonts;
    }

    fn capture(&mut self, capture: Option<Capture>) {
        match capture {
            Some(capture) => {
                self.queue.capture(capture);
                if !self.queued {
                    queue::set(self.owner(), Some(Arc::clone(&self.queue)));
                    self.queued = true;
                }
            }
            None if self.queued => {
                queue::set(self.owner(), None);
                self.queue.capture(Capture::default());
                self.queued = false;
            }
            None => {}
        }
    }

    fn answer(&self, entry: &ImageEntry, state: u32) {
        if (entry.place as usize) < IMAGE_PLACES {
            let replies = unsafe { &*self.replies.view.Value.cast::<Replies>() };
            replies.entries[entry.place as usize].store(reply(entry.token, state), Release);
        }
    }

    fn images(&mut self, images: Vec<ImageEntry>) {
        let owner = self.owner();
        let kept: Vec<Shown> = std::mem::take(&mut self.images);
        let (same, dropped): (Vec<Shown>, Vec<Shown>) =
            kept.into_iter().partition(|shown| images.iter().any(|entry| entry.token == shown.entry.token));
        for shown in dropped.iter().filter(|shown| !images.iter().any(|entry| entry.number == shown.entry.number)) {
            draw::set_image_bytes(owner, shown.entry.number, 0, 0, None, 0);
        }
        drop(dropped);
        self.images = same;
        for entry in images {
            if self.images.iter().any(|shown| shown.entry.token == entry.token) {
                continue;
            }
            let shown = self.show(entry);
            self.answer(&shown.entry, shown.state);
            self.images.push(shown);
        }
    }

    fn show(&self, entry: ImageEntry) -> Shown {
        let owner = self.owner();
        let failed = Shown { entry, state: image_state::FAILED, handle: 0 };
        match entry.source {
            image_source::PIXELS => {
                let len = (entry.width as usize).checked_mul(entry.height as usize).and_then(|pixels| pixels.checked_mul(4));
                let Some((len, end)) = len.and_then(|len| Some((len, BUFFER_DATA.checked_add(len)?))) else { return failed };
                let name = self.holder.names.of(format_args!("image{}", entry.token));
                let Some(view) = open_view(&name, FILE_MAP_READ, end).filter(|view| view.len >= end) else { return failed };
                if unsafe { view.view.Value.cast::<u64>().read() } != len as u64 {
                    return failed;
                }
                let bytes: Bytes = Arc::new(Mapped { view, len });
                draw::set_image_bytes(owner, entry.number, entry.width as usize, entry.height as usize, Some(bytes), entry.flags);
                Shown { entry, state: draw::image_state(owner, entry.number), handle: 0 }
            }
            image_source::GAME => match draw::set_game_image(owner, entry.number, (entry.handle >> 32) as u32, entry.handle as u32, entry.flags) {
                Ok(()) => Shown { entry, state: draw::image_state(owner, entry.number), handle: 0 },
                Err(_) => failed,
            },
            image_source::SHARED => {
                let mut handle: HANDLE = 0;
                let this = unsafe { GetCurrentProcess() };
                let process = self.holder.process;
                if process == 0 || unsafe { DuplicateHandle(process, entry.handle as HANDLE, this, &mut handle, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
                    return failed;
                }
                let mut shown = Shown { entry, state: image_state::PENDING, handle };
                shown.state = share(owner, &entry, handle);
                if shown.state != image_state::PENDING {
                    unsafe { CloseHandle(handle) };
                    shown.handle = 0;
                }
                shown
            }
            _ => failed,
        }
    }

    /// Answers anew for the images still pending: a texture made since, or a device known since for a shared one.
    fn refresh(&mut self) {
        let owner = self.owner();
        for at in 0..self.images.len() {
            if self.images[at].state != image_state::PENDING {
                continue;
            }
            let entry = self.images[at].entry;
            let state = match entry.source {
                image_source::PIXELS | image_source::GAME => draw::image_state(owner, entry.number),
                _ => share(owner, &entry, self.images[at].handle),
            };
            if state != image_state::PENDING && self.images[at].handle != 0 {
                unsafe { CloseHandle(self.images[at].handle) };
                self.images[at].handle = 0;
            }
            if state != self.images[at].state {
                self.images[at].state = state;
                self.answer(&entry, state);
            }
        }
    }

    fn end(self, shared: &Shared, index: usize) {
        let owner = self.owner();
        if self.rendering {
            shared.render_events[index].store(0, SeqCst);
            while shared.signaling.load(SeqCst) != 0 {
                std::thread::yield_now();
            }
        }
        unsafe { CloseHandle(self.render) };
        if self.queued {
            queue::set(owner, None);
        }
        if self.watching {
            shared.cursor_watchers.fetch_sub(1, Relaxed);
        }
        {
            let mut watches = crate::lock(&shared.target_watches);
            watches.retain(|(place, _)| *place != index);
            shared.watching_targets.store(watches.len() as u32, Relaxed);
        }
        draw::remove(owner);
        draw::remove_images(owner);
        draw::remove_fonts(owner);
        draw::unhide_ui(owner);
        scene::forget(owner);
        crate::anchor::forget(owner);
        crate::world_share::set(owner, None);
        draw::clear_filter(owner);
        crate::panel_pages::remove(owner);
    }
}

fn panel_html(owner: usize, panels: Vec<PanelEntry>) {
    let entries: Vec<(String, Vec<u8>)> = panels.into_iter().map(|entry| (entry.panel, entry.html)).collect();
    crate::panel_pages::replace(owner, &entries);
}

fn share(owner: usize, entry: &ImageEntry, handle: HANDLE) -> u32 {
    match draw::share_image(owner, entry.number, handle, entry.flags) {
        Ok(()) => image_state::READY,
        Err(DrawError::NoDevice) => image_state::PENDING,
        Err(_) => image_state::FAILED,
    }
}

/// The world and the whole HUD go by the draw module, the parts past them by the scene's queue pass.
fn hide(owner: usize, parts: u32) {
    use bwrapi_protocol::scene::{HUD, WORLD};
    draw::hide_ui(owner, parts & (WORLD | HUD));
    scene::hide(owner, parts & !(WORLD | HUD));
}

/// Replaces the owner's unit tints with these.
fn tint_units(owner: usize, tints: &[UnitTintEntry]) {
    let tints: Vec<(u64, UnitTint)> =
        tints.iter().map(|entry| (entry.unit, UnitTint { multiply: entry.multiply, player_color: entry.player_color })).collect();
    scene::set_unit_tints(owner, &tints);
}

fn scale_cursor(owner: usize, scale: Option<(f32, [f32; 2])>) {
    scene::scale_cursor(owner, scale.map(|(scale, anchor)| CursorScale { scale, anchor }));
}

fn wake_render() {
    if !draw::hooked() {
        crate::hook::wake();
    }
}

#[cfg(test)]
mod tests;
