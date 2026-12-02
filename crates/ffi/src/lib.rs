//! Public C ABI 1.0 over the engine; `bwrapi.dll` is also the DLL injected into the game, so an in-game
//! module reaches one copy of the frame hook and shared blocks through this ABI.
//! A session is used by one thread at a time. A frame stays valid until `bwr_release`, which any thread may call.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use bwrapi_engine::{tables::TABLES, Engine, Error, Frame};
use bwrapi_protocol::requests::{kind, Request};
use bwrapi_protocol::Lookup;

macro_rules! named {
    ($table:expr, $name:literal) => {{
        let mut index = 0;
        loop {
            assert!(index < $table.entries.len(), concat!("no entry ", $name));
            if $crate::same_name($table.entries[index].0, $name) {
                break $table.entries[index].1;
            }
            index += 1;
        }
    }};
}

/// Makes `$last`, the last field `$type` had in ABI 1.0, the end of the bytes every caller has. In ABI 1.0 that end is
/// the struct's size on every target: a struct with bytes after its last field would let a later field fall into them.
macro_rules! extensible {
    ($type:ident, $last:ident) => {
        unsafe impl $crate::Extensible for $type {
            const MIN_SIZE: usize = {
                const ZERO: $type = unsafe { std::mem::zeroed() };
                std::mem::offset_of!($type, $last) + std::mem::size_of_val(&ZERO.$last)
            };
        }
        const _: () = assert!(
            <$type as $crate::Extensible>::MIN_SIZE == std::mem::size_of::<$type>(),
            concat!(stringify!($type), " ends at its last field of ABI 1.0")
        );
    };
}

#[macro_use]
mod abi;
mod command;
pub mod generate;
mod lobby;
mod platform;
mod signals;
#[rustfmt::skip]
mod type_numbers;

pub use command::{BwrCommand, BwrResult};
pub use lobby::*;
pub use signals::*;

pub const ABI_MAJOR: u32 = 1;
pub const ABI_MINOR: u32 = 0;

abi_enum! {
    /// What a call returns; every status other than `BWR_OK` comes with a message of that call in `bwr_last_error`.
    /// Each status names what the caller does next: wait for a match (`NOT_IN_GAME`), call again (`TIMEOUT`, `BUSY`),
    /// stop (`GONE`), fix the call (`INVALID`), close the other game or start beside it (`OTHER_GAME`), take another way (`UNSUPPORTED`, `UNSUPPORTED_BUILD`, `INSTALL_FAILED`),
    /// wait for or load the in-game DLL (`NO_DLL`), or read the message (`FAILED`).
    #[repr(u32)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum BwrStatus {
        /// Success.
        Ok = 0,
        /// No match is running.
        NotInGame = 1,
        /// Nothing came in the time given; call again, the match did not change.
        ///
        /// `bwr_step` saw no newer game frame before its timeout. `bwr_acquire` could not read a running
        /// match just now, or waited and the game published nothing since the subscription, or the frame
        /// it is publishing did not finish. `bwr_result_wait` and `bwr_panel_next` saw nothing end or
        /// arrive in their time.
        ///
        /// A subscribed source the published frame does not carry is no timeout: the call returns
        /// `BWR_OK` with that table NULL.
        Timeout = 2,
        /// The game process exited, or no process has the id `bwr_open` or `bwr_inject` was given. Calling again does not help, and no call on this session reaches the game again. Only a call that reaches the game returns it: `bwr_subscribe`, `bwr_close` and `bwr_release` touch no game memory and still succeed, and `bwr_acquire_last` still hands out the last frame of a match that ended before the exit, which the session kept.
        Gone = 3,
        /// A bad argument, wrong from the call alone: a NULL pointer, a `size` below the struct of ABI 1.0, a value
        /// outside its range, a value no constant of the field names, a bit no constant sets, a `reserved` field other than 0, an id that was never issued, a wait on the game thread, or a call that runs on the game thread only made on another.
        Invalid = 4,
        /// The game build has no layout in this `bwrapi.dll`.
        UnsupportedBuild = 5,
        /// The game runs no in-game DLL yet, so nothing executes commands or requests; or its in-game DLL is of another
        /// build than this program (the shared memory has another shape), which the message says. A program waits for
        /// `BWR_CAP_COMMANDS` in `bwr_capabilities`, or loads the DLL with `bwr_inject`.
        NoDll = 6,
        /// Something else holds what the call needs: a request is still running (one runs at a time), every command or
        /// request lane of the game is held by a session of a running program, or another thread is inside a call on the
        /// same session. Call again later.
        Busy = 7,
        /// This session, game or system cannot do it, and calling again does not change that: a call that needs a
        /// `bwr_open_self` session in a process that runs the frame hook, a field value that only some modes take, a
        /// known value that this call never sets, an option the game offers no way to set, a 64-bit game opened from a
        /// 32-bit process, or a system other than Windows.
        Unsupported = 8,
        /// The in-game DLL is in the game and could not install its frame hook;
        /// the message says why. Nothing in that game takes commands or requests. The calls that need no hook keep their
        /// results: `bwr_stage` and `bwr_key` return `BWR_OK`, and a game that publishes no frames gives `bwr_step` a
        /// timeout and `bwr_acquire` no frame.
        InstallFailed = 9,
        /// The call was tried and failed for a reason outside the caller, which the message names: an error of the
        /// system, game memory that cannot be read, a window or web panel the game does not show (yet) or a connection
        /// to one the session does not have, a menu screen that closed or has no such control, or an internal error of
        /// `bwrapi.dll`. Calling again may work once that changes.
        Failed = 10,
        /// `bwr_start` found another StarCraft running, and a game started beside it ends at once because the games hold one
        /// single-instance event: close that game, or start with `BWR_START_FLAG_OTHER_INSTANCES`. No game was started.
        OtherGame = 11,
    }
}

abi_struct! {
    /// Frame header followed by one table pointer per source, in source bit
    /// order; a pointer is NULL when the frame does not carry that source.
    /// A table is `{ size_t rows; const T* column...; }`: one array of `rows`
    /// cells per column, in the column order of its source. A minor version
    /// adds sources at the end of `tables` and columns at the end of a table,
    /// so `size` grows; a program reads the pointers and columns it knows.
    #[repr(C)]
    pub struct BwrFrame {
        /// The bytes of this header `bwrapi.dll` wrote, up to the end of its
        /// last table pointer and without the padding a `sizeof(BwrFrame)` may
        /// hold after it: pointer `n` is there when `offsetof(BwrFrame, tables)
        /// + (n + 1) * sizeof(void*)` is at most `size`.
        pub size: u32,
        /// `BWR_FRAME_FLAG_*` bits.
        #[csharp = "BwrFrameFlags"]
        pub flags: u32,
        /// Increases by one with every frame this session acquires.
        pub sequence: u64,
        /// `BWR_SOURCE_*` bits of the tables this frame carries: the subscribed
        /// sources that could be read.
        #[csharp = "BwrSource"]
        pub sources: u64,
        /// Increases when a new match starts. A game running the in-game DLL
        /// counts its matches once for every session; a session on a game without
        /// it counts the matches it saw itself, so two such sessions may differ.
        pub match_id: u32,
        /// Game frame number.
        pub game_frame: u32,
        /// Map width in build tiles. A frame carries it at least when it was read
        /// with `BWR_SOURCE_VISION`, `BWR_SOURCE_TERRAIN`, `BWR_SOURCE_WALKABILITY`
        /// or `BWR_SOURCE_REGIONS`; a session that reads a published frame, or a
        /// `bwr_open_self` session on the game thread, may see it regardless of
        /// its own sources. 0 when the frame does not carry it.
        pub map_width: u16,
        /// Map height in build tiles; carried and 0 as `map_width`.
        pub map_height: u16,
        /// Local player id; 255 in a replay, for a player in an observer slot
        /// (`BWR_FRAME_FLAG_OBSERVER`) and when the game names none.
        pub local_player: u8,
        /// Always 0.
        pub reserved: [u8; 3],
        /// Each points at `{ size_t rows; const T* column... }`.
        #[abi(tables)]
        pub tables: [*const usize; TABLE_COUNT],
    }
}

pub const TABLE_COUNT: usize = 49;
const _: () = assert!(TABLES.len() == TABLE_COUNT);

/// The end of the last table pointer, which an x86 `sizeof(BwrFrame)` pads past.
const FRAME_BYTES: usize = std::mem::offset_of!(BwrFrame, tables) + TABLE_COUNT * std::mem::size_of::<usize>();

constants! {
    /// BwrFrame.flags bits.
    /// - `TORN`: The game frame advanced while the frame was read, twice in a row; rows may mix two game frames.
    ///   Only a read from another process without the in-game DLL can be torn.
    /// - `REPLAY`: The frame is from a replay.
    /// - `OBSERVER`: The local player watches the match from an observer slot of the lobby: the frame has no local
    ///   player, and the BWAPI server shows such a game everything, as it shows a replay.
    pub const FRAME_FLAGS: [(&str, u32); 3] = {
        use bwrapi_engine::frame_flag::*;
        [("TORN", TORN), ("REPLAY", REPLAY), ("OBSERVER", OBSERVER)]
    };
}

constants! {
    /// How frame table cells encode their values.
    /// - `ID_SLOT_MASK`: The bits of a `units` id that hold its pool slot plus one, as a `bullets` id, a finder entry
    ///   and the other pool ids hold theirs whole: slot = (id & `BWR_ID_SLOT_MASK`) - 1, and a value 0 there names no slot.
    /// - `VICTORY_WON`: A Players `victory` value: the player won.
    /// - `VICTORY_DEFEATS`: A Players `victory` value `v` below 32 is a defeat when bit `v` of this mask is set: 1, 2,
    ///   4 and 6, as BWAPI's `isDefeated` takes them.
    pub const VALUE_ENCODINGS: [(&str, u32); 3] = {
        use bwrapi_layout::bwgame::victory_status;
        let mut defeats = 0u32;
        let mut value = 0;
        while value < 32 {
            if victory_status::is_defeat(value) {
                defeats |= 1 << value;
            }
            value += 1;
        }
        [("ID_SLOT_MASK", u16::MAX as u32), ("VICTORY_WON", victory_status::WON as u32), ("VICTORY_DEFEATS", defeats)]
    };
}

pub struct BwrSession {
    engine: Engine,
    error: CString,
    #[cfg(windows)]
    link: platform::Link,
    is_self: bool,
    /// A chat line `bwr_chat_next` took from the game but could not hand out whole.
    chat: Option<(u32, u32, Vec<u8>)>,
    /// The thread that is inside a call on the session, 0 when none is: a call from another thread is refused.
    caller: AtomicUsize,
}

impl BwrSession {
    pub(crate) fn new(engine: Engine) -> Self {
        Self {
            engine,
            error: CString::default(),
            #[cfg(windows)]
            link: platform::Link::default(),
            is_self: false,
            chat: None,
            caller: AtomicUsize::new(0),
        }
    }
}

/// What `bwr_acquire` hands out; `view` comes first so the frame pointer is
/// the lease pointer.
#[repr(C)]
struct Lease {
    view: BwrFrame,
    _frame: Arc<Frame>,
    _tables: Vec<usize>,
}

thread_local! {
    static OPEN_ERROR: RefCell<CString> = RefCell::new(CString::default());
    /// The session this thread's last call was refused on; its message is in `OPEN_ERROR` whoever holds the session now.
    static REFUSED_ON: Cell<usize> = const { Cell::new(0) };
}

fn message(text: impl ToString) -> CString {
    CString::new(text.to_string().replace('\0', " ")).unwrap_or_default()
}

fn invalid(session: &mut BwrSession, reason: &str) -> BwrStatus {
    fail(session, BwrStatus::Invalid, reason)
}

fn fail(session: &mut BwrSession, status: BwrStatus, reason: impl ToString) -> BwrStatus {
    session.error = message(reason);
    status
}

/// A call on a game's process that exited fails the same way, whatever it asks.
fn require_running(session: &mut BwrSession) -> Result<(), BwrStatus> {
    if session.engine.is_alive() {
        Ok(())
    } else {
        Err(fail(session, BwrStatus::Gone, "the game process exited"))
    }
}

/// The calls that act on the game process itself through its frame hook.
fn require_self(session: &mut BwrSession) -> Result<(), BwrStatus> {
    if session.is_self {
        Ok(())
    } else {
        Err(fail(session, BwrStatus::Unsupported, "this call needs a bwr_open_self session inside a game that runs the frame hook"))
    }
}

pub(crate) const fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0;
    while index < a.len() {
        if a[index] != b[index] {
            return false;
        }
        index += 1;
    }
    true
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    let text = payload.downcast_ref::<&str>().copied().or_else(|| payload.downcast_ref::<String>().map(String::as_str)).unwrap_or("unknown panic");
    format!("internal error of bwrapi.dll, not a bad argument: {text}")
}

fn status_text(status: BwrStatus) -> &'static str {
    match status {
        BwrStatus::Ok => "",
        BwrStatus::NotInGame => "no match is running",
        BwrStatus::Timeout => "nothing came in the time given",
        BwrStatus::Gone => "the game process exited",
        BwrStatus::Invalid => "a bad argument",
        BwrStatus::UnsupportedBuild => "the game build has no layout in this bwrapi.dll",
        BwrStatus::NoDll => "the game runs no in-game DLL",
        BwrStatus::Busy => "a request is still running, or every lane of the game is held",
        BwrStatus::Unsupported => "this session or game cannot do that",
        BwrStatus::InstallFailed => "the in-game DLL could not install its frame hook",
        BwrStatus::Failed => "the call failed",
        BwrStatus::OtherGame => "another StarCraft is already running",
    }
}

fn finish(error: &mut CString, status: BwrStatus) -> BwrStatus {
    if status != BwrStatus::Ok && error.as_bytes().is_empty() {
        *error = message(status_text(status));
    }
    status
}

fn global_failure(status: BwrStatus, text: impl ToString) -> BwrStatus {
    OPEN_ERROR.with(|error| *error.borrow_mut() = message(text));
    status
}

/// A panic fails the call instead of unwinding across the C boundary.
fn guarded_global(call: impl FnOnce() -> BwrStatus) -> BwrStatus {
    REFUSED_ON.with(|refused| refused.set(0));
    OPEN_ERROR.with(|error| *error.borrow_mut() = CString::default());
    let status = match std::panic::catch_unwind(AssertUnwindSafe(call)) {
        Ok(status) => status,
        Err(payload) => global_failure(BwrStatus::Failed, panic_text(payload.as_ref())),
    };
    OPEN_ERROR.with(|error| finish(&mut error.borrow_mut(), status))
}

/// A panic fails the call instead of unwinding across the C boundary.
///
/// # Safety
/// `session` is NULL or from `bwr_open`/`bwr_open_self`.
unsafe fn guarded(session: *mut BwrSession, call: impl FnOnce(&mut BwrSession) -> BwrStatus) -> BwrStatus {
    if session.is_null() {
        return guarded_global(|| global_failure(BwrStatus::Invalid, "session is NULL"));
    }
    let me = thread_token();
    let caller = &(*session).caller;
    let outermost = match caller.compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed) {
        Ok(_) => true,
        Err(holder) if holder == me => false,
        Err(_) => {
            let status = guarded_global(|| {
                global_failure(BwrStatus::Busy, "another thread is inside a call on this session: a session is used by one thread at a time")
            });
            REFUSED_ON.with(|refused| refused.set(session as usize));
            return status;
        }
    };
    REFUSED_ON.with(|refused| refused.set(0));
    let status = guarded_entered(&mut *session, call);
    if outermost {
        caller.store(0, Ordering::Release);
    }
    status
}

/// A token that differs between the threads that are alive at once.
fn thread_token() -> usize {
    thread_local!(static TOKEN: u8 = const { 0 });
    TOKEN.with(|token| std::ptr::from_ref(token) as usize)
}

fn guarded_entered(session: &mut BwrSession, call: impl FnOnce(&mut BwrSession) -> BwrStatus) -> BwrStatus {
    if !session.error.as_bytes().is_empty() {
        session.error = CString::default();
    }
    let status = match std::panic::catch_unwind(AssertUnwindSafe(|| call(session))) {
        Ok(status) => status,
        Err(payload) => fail(session, BwrStatus::Failed, panic_text(payload.as_ref())),
    };
    finish(&mut session.error, status)
}

/// A struct of this ABI that grows only at its end, so the caller's size of it tells which fields it has: its own
/// `size` field when it is passed alone, the element size given with an array of it. `MIN_SIZE` ends at its last
/// field of ABI 1.0, which every caller has; [`extensible!`] sets it and it stays when fields are added.
///
/// # Safety
/// The struct is `repr(C)` and every field is valid all zero; [`read_sized`] and [`write_sized`] also need a `u32`
/// `size` as its first field.
pub(crate) unsafe trait Extensible: Sized {
    const MIN_SIZE: usize;
}

/// # Safety
/// `input` is valid for `size` bytes of reads.
pub(crate) unsafe fn read_prefix<T: Extensible>(input: *const u8, size: usize) -> Option<T> {
    if size < T::MIN_SIZE {
        return None;
    }
    let mut value = std::mem::zeroed::<T>();
    std::ptr::copy_nonoverlapping(input, (&mut value as *mut T).cast::<u8>(), size.min(std::mem::size_of::<T>()));
    Some(value)
}

/// Writes `value` as an element of `size` bytes: what the caller's element has of it, and zero past the DLL's own.
///
/// # Safety
/// `out` is valid for `size` bytes of writes, and `size` is at least `T::MIN_SIZE`.
pub(crate) unsafe fn write_prefix<T: Extensible>(out: *mut u8, size: usize, value: &T) {
    let own = std::mem::size_of::<T>();
    std::ptr::copy_nonoverlapping((value as *const T).cast::<u8>(), out, size.min(own));
    if size > own {
        std::ptr::write_bytes(out.add(own), 0, size - own);
    }
}

/// # Safety
/// `input` is valid for the reads its own `size` names.
pub(crate) unsafe fn read_sized<T: Extensible>(input: *const T) -> Option<T> {
    read_prefix(input.cast(), input.cast::<u32>().read_unaligned() as usize)
}

/// # Safety
/// `out` is valid for the writes its own `size` names.
pub(crate) unsafe fn write_sized<T: Extensible>(out: *mut T, mut value: T) -> bool {
    let size = out.cast::<u32>().read_unaligned() as usize;
    if size < T::MIN_SIZE {
        return false;
    }
    let written = size.min(std::mem::size_of::<T>());
    (&mut value as *mut T).cast::<u32>().write(written as u32);
    std::ptr::copy_nonoverlapping((&value as *const T).cast::<u8>(), out.cast::<u8>(), written);
    true
}

fn status(error: &Error) -> BwrStatus {
    match error {
        Error::NotInGame => BwrStatus::NotInGame,
        Error::Timeout | Error::Unread => BwrStatus::Timeout,
        Error::Gone => BwrStatus::Gone,
        Error::Memory(_) => BwrStatus::Failed,
        Error::UnsupportedBuild { .. } => BwrStatus::UnsupportedBuild,
    }
}

/// The frame may be shared with engines of other subscriptions: the session sees its own sources only.
fn lease(frame: Arc<Frame>, sequence: u64, subscribed: u64) -> Box<Lease> {
    let sources = frame.sources & subscribed;
    let mut tables = Vec::new();
    let mut offsets = [None; TABLE_COUNT];
    for (index, info) in TABLES.iter().enumerate() {
        if sources & 1 << index == 0 {
            continue;
        }
        let table = frame.table(index).expect("a table per source");
        offsets[index] = Some(tables.len());
        tables.push(table.rows());
        tables.extend((0..info.columns.len()).map(|column| table.column_ptr(column) as usize));
    }
    let pointers = offsets.map(|offset| offset.map_or(std::ptr::null(), |offset| tables[offset..].as_ptr()));
    Box::new(Lease {
        view: BwrFrame {
            size: FRAME_BYTES as u32,
            flags: frame.flags,
            sequence,
            sources,
            match_id: frame.match_id,
            game_frame: frame.game_frame,
            map_width: frame.map_width,
            map_height: frame.map_height,
            local_player: frame.local_player,
            reserved: [0; 3],
            tables: pointers,
        },
        _frame: frame,
        _tables: tables,
    })
}

export! {
    /// ABI version of this `bwrapi.dll`: `major << 16 | minor`.
    ///
    /// A program works with a DLL of the same major number as the header's `BWR_ABI_MAJOR`. Within a major version a
    /// minor version only adds: fields at the end of a struct, columns at the end of a table, and new sources, functions
    /// and constants. A program that uses something a minor version added checks that the DLL's minor number is at
    /// least that one; an older DLL ignores the fields past its own struct and has no such column, source or function.
    ///
    /// A struct that goes across alone starts with `size`. One the program passes in carries the program's `sizeof`:
    /// the DLL reads that many bytes, at most its own struct, and takes the fields a smaller `size` leaves out as 0. One
    /// the DLL writes into the program's memory carries the program's `sizeof` before the call, and the bytes the DLL
    /// wrote after it. One the DLL hands out (`BwrFrame`, and the `BwrInput` of an input callback) carries the bytes the
    /// DLL wrote. The elements of an array (`BwrCommand`, `BwrShape`, `BwrMenuControl`, `BwrRunningGame`,
    /// `BwrMatchPlayer`, and the `BwrInput` and `BwrEvent` a poll writes) are stepped by the program's `sizeof` of the
    /// element, which the call or struct that takes the array takes once, beside the count; elements the DLL writes are
    /// filled with 0 past the DLL's own struct, and a polled `BwrInput` or `BwrEvent` still carries in its own `size` the
    /// bytes the DLL wrote. A size below the struct of ABI 1.0 fails with `BWR_INVALID`.
    ///
    /// A value the DLL does not know fails the call with `BWR_INVALID`: a bit no constant of the field sets, a value no
    /// constant of the field names, a `reserved` field other than 0. The one exception is `bwr_subscribe`, which keeps
    /// the source bits it does not know.
    pub extern "C" fn bwr_abi_version() -> u32 {
        ABI_MAJOR << 16 | ABI_MINOR
    }
}

export! {
    /// Opens a session on game `pid`; no match needs to run yet.
    ///
    /// `*out` receives the session, which is used by one thread at a time and closed with `bwr_close`. A call that finds another thread inside a call on the session returns `BWR_BUSY` and leaves the other call alone; its message is in `bwr_last_error`. A call the session's own callback makes from inside a call of the same thread is no other thread.
    ///
    /// When the game runs the in-game DLL the session copies the frames its game thread publishes, taken at the frame boundary. Otherwise it reads the game memory from this process, where a read can see a frame the game is still updating (`BWR_FRAME_FLAG_TORN` only reports a frame number that changed during the read). The tables are the same either way. A session opened before the game loaded the in-game DLL copies the published frames, and `bwr_submit` and the requests reach the DLL, once the DLL runs.
    ///
    /// An in-game DLL of another build than this program shares memory of another shape: the session then reads the game's memory directly as without the DLL, and `bwr_submit` and the requests fail with `BWR_NO_DLL` when the command or request memory differs. `bwr_capabilities` reports the difference as `BWR_NO_DLL` with a message, whichever memory differs.
    ///
    /// Returns `BWR_GONE` when no process has the id `pid` or it ended, `BWR_FAILED` when the process cannot be opened (no right to read it), `BWR_UNSUPPORTED` for a 64-bit game opened from a 32-bit process (it cannot list a 64-bit process's modules: open it from a 64-bit process), `BWR_UNSUPPORTED_BUILD` when its build has no layout, and `BWR_UNSUPPORTED` on a system other than Windows; `bwr_last_error(NULL)` gives the message.
    ///
    /// # Safety
    /// `out` must be valid for one pointer write.
    pub unsafe extern "C" fn bwr_open(pid: u32, #[csharp = "out nint session"] out: *mut *mut BwrSession) -> BwrStatus {
        guarded_global(|| {
            if out.is_null() {
                return global_failure(BwrStatus::Invalid, "out is NULL");
            }
            *out = std::ptr::null_mut();
            match platform::open(pid) {
                Ok(session) => {
                    *out = Box::into_raw(Box::new(session));
                    BwrStatus::Ok
                }
                Err((status, text)) => global_failure(status, text),
            }
        })
    }
}

export! {
    /// Opens a session on the calling process: the game thread reads its own
    /// memory at the frame boundary instead of through another process, once
    /// for all the sessions of the process that acquire at that boundary, and
    /// `bwr_submit` queues on the in-game command ring when this process runs
    /// one. The callbacks and chat capture take only such a session; drawing,
    /// hiding, the filter and input capture take a `bwr_open` session too.
    /// The session type and lifetime
    /// rules are those of [`bwr_open`]; failures read with `bwr_last_error(NULL)`.
    ///
    /// # Safety
    /// `out` must be valid for one pointer write.
    pub unsafe extern "C" fn bwr_open_self(#[csharp = "out nint session"] out: *mut *mut BwrSession) -> BwrStatus {
        guarded_global(|| {
            if out.is_null() {
                return global_failure(BwrStatus::Invalid, "out is NULL");
            }
            *out = std::ptr::null_mut();
            match Engine::in_process() {
                Ok(engine) => {
                    let mut session = BwrSession::new(engine);
                    session.is_self = true;
                    platform::attach_self(&mut session);
                    *out = Box::into_raw(Box::new(session));
                    BwrStatus::Ok
                }
                Err(error) => global_failure(status(&error), &error),
            }
        })
    }
}

export! {
    /// Registers `callback` with `user` on `session`, which must come from `bwr_open_self`: the frame hook calls it
    /// once per game frame on the game thread, and the game waits until it returns. Inside the callback the session may
    /// `bwr_acquire`, `bwr_release`, `bwr_submit` and `bwr_result_poll`; what `bwr_submit` queues there runs at the same
    /// frame boundary, right after the callback returns.
    ///
    /// Every session has its own callback and user value, and the callbacks of all sessions in the process (the BWAPI
    /// server's among them) run in the order they were first registered; a session's second registration replaces its
    /// own callback and keeps its place. `NULL` removes the session's callback, and closing the session does too. A
    /// change made inside a callback takes effect at once: a callback of the same pass that it removed or replaced is
    /// not run.
    ///
    /// Fails with `BWR_UNSUPPORTED` for a `bwr_open` session and when this process runs no frame hook, so nothing would
    /// call it.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; the callback and `user`,
    /// when the callback is not NULL, stay valid until this session registers
    /// another callback, removes it or closes. A replacement or removal made from
    /// another thread returns once a call of the old callback in progress has
    /// returned, and the old callback is not called after it, so its `user` may
    /// be freed then; a thread the callback waits for must not make it, or both
    /// wait forever. One made inside a callback returns at once, and the old
    /// callback is not called after the call in progress returns.
    pub unsafe extern "C" fn bwr_set_frame_callback(
        session: *mut BwrSession,
        callback: Option<extern "C" fn(*mut std::ffi::c_void)>,
        user: *mut std::ffi::c_void,
    ) -> BwrStatus {
        guarded(session, |session| {
            if let Err(status) = require_self(session) {
                return status;
            }
            platform::set_frame_callback(session, callback, user)
        })
    }
}

export! {
    /// Registers `callback` with `user` on `session`, which must come from `bwr_open_self`: the frame hook calls it on
    /// the game thread on every pass that does not advance a game frame (a menu, a paused game, a game waiting for a
    /// player's turn, a finished replay, or a second pass at the same frame). The game waits until it returns. A
    /// callback of `bwr_set_frame_callback` does not run on these passes.
    ///
    /// In a menu it runs every 10 ms; in a paused match, a paused replay and a finished replay once per frame time of
    /// the game's speed (`BWR_CAP_EVERY_FRAME` tells how the game's loop reaches it).
    ///
    /// The rules are those of `bwr_set_frame_callback`: inside the callback the session may `bwr_acquire`,
    /// `bwr_release`, `bwr_submit` and `bwr_result_poll`, and what `bwr_submit` queues runs right after the callback
    /// returns; every session has its own callback and user value, they run in the order they were first registered,
    /// a second registration replaces the first and keeps its place, `NULL` removes it, and closing the session does
    /// too. Fails with `BWR_UNSUPPORTED` for a `bwr_open` session and when this process runs no frame hook.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; the callback and `user`
    /// follow the rules of `bwr_set_frame_callback`.
    pub unsafe extern "C" fn bwr_set_loop_callback(
        session: *mut BwrSession,
        callback: Option<extern "C" fn(*mut std::ffi::c_void)>,
        user: *mut std::ffi::c_void,
    ) -> BwrStatus {
        guarded(session, |session| {
            if let Err(status) = require_self(session) {
                return status;
            }
            platform::set_loop_callback(session, callback, user)
        })
    }
}

export! {
    /// Registers `callback` with `user` on `session`, which must come from `bwr_open_self`, to receive the player's
    /// input: for every mouse, key, focus and IME message the game window gets, the game's window procedure calls it on
    /// the game thread with the event as a `BwrInput`, before the game handles the message. Mouse points are game screen
    /// pixels, as `bwr_mouse` takes them, and render pixels, as a `BWR_RESOLUTION_RENDER` draw list takes them.
    ///
    /// A callback that returns nonzero keeps the message from the game, and the callbacks of the sessions after it do
    /// not see the event; one that returns 0 lets it go on. `BWR_INPUT_FOCUS_GAINED`, `BWR_INPUT_FOCUS_LOST` and
    /// `BWR_INPUT_MOUSE_LEAVE` cannot be kept: the system tells the game of them whatever the callback returns, so every
    /// callback sees them and the return value is ignored.
    ///
    /// A character typed through an IME (Korean, Chinese, Japanese) comes as the system composes it:
    /// `BWR_INPUT_IME_START`, then a `BWR_INPUT_IME_UPDATE` with the string being composed each time it changes,
    /// a `BWR_INPUT_IME_RESULT` with the string the player committed, and `BWR_INPUT_IME_END`; `bwr_input_text` reads
    /// the string inside the call. One message can commit a string and start the next one: its `BWR_INPUT_IME_RESULT`
    /// comes first, then its `BWR_INPUT_IME_UPDATE`, and a callback that keeps either keeps the message. A kept
    /// `BWR_INPUT_IME_START` or `BWR_INPUT_IME_UPDATE` keeps the system's composition window and the game's own
    /// composition from showing it. The committed string comes once more as `BWR_INPUT_CHAR` events only when its
    /// message went on to the game: a text field that keeps the IME events takes the committed string from
    /// `BWR_INPUT_IME_RESULT`, and one that lets them go on takes it from `BWR_INPUT_CHAR`, so neither counts it twice.
    ///
    /// A message that arrives while a frame or loop callback runs (a callback that presses a menu button makes the game
    /// handle messages inside the call) goes to the game without a call. A key sent with `bwr_key` and no modifier flag
    /// is a key message like the player's and arrives here, and so does every event sent with `bwr_mouse`; a key sent
    /// with a modifier flag goes to the game directly and does not.
    ///
    /// Every session has its own callback and user value, they are called in the order they were first registered, a
    /// second registration replaces the first and keeps its place, `NULL` removes it, and closing the session does
    /// too. Fails with `BWR_UNSUPPORTED` for a `bwr_open` session and when this process runs no frame hook.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; the callback and `user`
    /// follow the rules of `bwr_set_frame_callback`, and the event is valid only
    /// during the call.
    pub unsafe extern "C" fn bwr_set_input_callback(
        session: *mut BwrSession,
        callback: Option<BwrInputCallback>,
        user: *mut std::ffi::c_void,
    ) -> BwrStatus {
        guarded(session, |session| {
            if let Err(status) = require_self(session) {
                return status;
            }
            platform::set_input_callback(session, callback, user)
        })
    }
}

export! {
    /// Writes the text of an input event to `buffer` and its length to `*out_length` (see Text in the overview): inside an
    /// input callback, of the event the callback was called with; elsewhere, of the last event `bwr_input_poll` handed out
    /// on the session with text. For `BWR_INPUT_IME_UPDATE` it is the string being composed (empty once the player erased
    /// it), for `BWR_INPUT_IME_RESULT` the string the player committed, and empty for every other event.
    ///
    /// Fails with `BWR_INVALID` outside a call of an input callback on this thread on a session that has never polled
    /// a queue, for a NULL `out_length` and for a NULL `buffer` with a `capacity` above 0.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `buffer` is valid for `capacity` bytes of writes and `out_length`
    /// for one write.
    pub unsafe extern "C" fn bwr_input_text(session: *mut BwrSession, buffer: *mut c_char, capacity: u32, out_length: *mut u32) -> BwrStatus {
        guarded(session, |session| {
            if out_length.is_null() || (buffer.is_null() && capacity != 0) {
                return invalid(session, "out_length must not be NULL, nor buffer with a capacity");
            }
            match platform::input_text(session) {
                Some(text) => {
                    write_text(&text, buffer, capacity, out_length);
                    BwrStatus::Ok
                }
                None => invalid(session, "bwr_input_text reads the event of an input callback or of bwr_input_poll: call it inside one, or after a poll"),
            }
        })
    }
}

export! {
    /// Takes the player's input into a queue of `session` that `bwr_input_poll` reads: for a `bwr_open` session of
    /// another process, which no input callback can reach, and for a `bwr_open_self` session that would rather read a
    /// queue. The events are `BwrInput` as the input callbacks get them.
    ///
    /// The session takes the mouse events inside the `rect_count` rectangles at `rects` (4 `int32_t` each: left, top,
    /// right and bottom, the right and bottom edges not inside) in the pixels of `resolution` (`BWR_RESOLUTION_*`: game
    /// screen pixels as `BwrInput.x`, or render pixels as `BwrInput.render_x`), the keyboard with `BWR_CAPTURE_FLAG_KEYBOARD`
    /// and the whole mouse with `BWR_CAPTURE_FLAG_MOUSE`. What it takes goes to its queue and not to the game. A mouse button
    /// that went down in what it takes stays its own until the button comes up, wherever the pointer goes. With
    /// `BWR_CAPTURE_FLAG_WATCH` the events it does not take go to its queue too, and on to the game. Focus and leave events,
    /// which nothing keeps from the game, go to every queue that takes anything.
    ///
    /// The queues stand among the input callbacks of the game's sessions and in their order: a session's queue comes
    /// where the session first set a callback or a capture, and an event kept before it does not reach it. A call
    /// replaces the session's capture; no flags and no rectangles end it, and closing the session does too. The events
    /// queued before a change stay in the queue. The game window's messages that arrive while a frame or loop callback
    /// runs go to the game, as for the callbacks.
    ///
    /// Fails with `BWR_INVALID` when `flags` has a bit no `BWR_CAPTURE_FLAG_*` sets, `resolution` is not a
    /// `BWR_RESOLUTION_*` value or `rects` is NULL with a `rect_count` above 0; with `BWR_NO_DLL` when the game runs no
    /// in-game DLL; with `BWR_BUSY` when every place for the sessions of other processes is held; and with
    /// `BWR_UNSUPPORTED` for a `bwr_open_self` session in a process that runs no frame hook.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `rects` is NULL or holds `rect_count * 4` values.
    pub unsafe extern "C" fn bwr_input_capture(
        session: *mut BwrSession,
        #[csharp = "BwrCaptureFlags flags"] flags: u32,
        #[csharp = "BwrDrawResolution resolution"] resolution: u32,
        rects: *const i32,
        rect_count: u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            let known = INPUT_CAPTURE_FLAGS.entries.iter().fold(0, |mask, (_, bit)| mask | bit);
            if flags & !known != 0 {
                return invalid(session, "flags has a bit no BWR_CAPTURE_FLAG_ sets");
            }
            if !DRAW_RESOLUTIONS.entries.iter().any(|(_, value)| *value == resolution) {
                return invalid(session, "resolution is not a BWR_RESOLUTION_* value");
            }
            if rects.is_null() && rect_count != 0 {
                return invalid(session, "rects is NULL with a rect_count above 0");
            }
            let values = slice(rects, rect_count as usize * 4);
            let rects = values.chunks_exact(4).map(|rect| [rect[0], rect[1], rect[2], rect[3]]).collect();
            platform::input_capture(session, bwrapi_protocol::overlay::Capture { flags, resolution, rects })
        })
    }
}

export! {
    /// Takes the events queued for `session` since its last poll (see `bwr_input_capture`), oldest first: writes up to
    /// `capacity` of them to `events`, each `input_size` bytes (the caller's `sizeof(BwrInput)`, see
    /// `bwr_abi_version`), their count to `*out_count` and to `*out_lost` the count of events lost before them. The
    /// queue holds the last 512 events; the older ones are lost when the session does not poll in time, and a session
    /// that lost some (`*out_lost` above 0) takes the keys and buttons it holds down as up again. An event with
    /// text (`BWR_INPUT_IME_UPDATE`, `BWR_INPUT_IME_RESULT`) is the last of a call, so `bwr_input_text` right after reads
    /// its text; a text longer than 208 bytes is cut at a character. A session without a capture reads no events.
    ///
    /// Fails with `BWR_INVALID` when `events` is NULL with a `capacity` above 0, `input_size` is below the `BwrInput`
    /// of ABI 1.0 or an out pointer is NULL, and as `bwr_input_capture` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `events` is NULL or valid for `capacity * input_size` bytes of
    /// writes; `out_count` and `out_lost` for one write each.
    pub unsafe extern "C" fn bwr_input_poll(
        session: *mut BwrSession,
        events: *mut BwrInput,
        input_size: u32,
        capacity: u32,
        out_count: *mut u32,
        out_lost: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_count.is_null() || out_lost.is_null() {
                return invalid(session, "out_count and out_lost must not be NULL");
            }
            *out_count = 0;
            *out_lost = 0;
            if events.is_null() && capacity != 0 {
                return invalid(session, "events is NULL with a capacity above 0");
            }
            if (input_size as usize) < <BwrInput as Extensible>::MIN_SIZE {
                return invalid(session, "input_size is below the BwrInput of ABI 1.0: set it to sizeof(BwrInput)");
            }
            let mut taken = vec![bwrapi_protocol::input::InputEvent::default(); capacity as usize];
            match platform::input_poll(session, &mut taken) {
                Ok((count, lost)) => {
                    for (index, event) in taken[..count].iter().enumerate() {
                        // `BwrInput` and `InputEvent` have one layout, checked beside `BwrInput`.
                        let mut event = std::mem::transmute::<bwrapi_protocol::input::InputEvent, BwrInput>(*event);
                        event.size = (input_size as usize).min(std::mem::size_of::<BwrInput>()) as u32;
                        write_prefix(events.cast::<u8>().add(index * input_size as usize), input_size as usize, &event);
                    }
                    *out_count = count as u32;
                    *out_lost = lost;
                    BwrStatus::Ok
                }
                Err(status) => status,
            }
        })
    }
}

export! {
    /// Registers `callback` with `user` on `session`, which must come from `bwr_open_self`: the game calls it on the game
    /// thread once per screen update it draws, right before it draws the update's draw lists, so what the callback draws
    /// with `bwr_draw` shows in that same update. Screen updates come as often as the game presents its screen, also
    /// between game frames, in the menus and while the game is paused, and not while the game draws nothing (its window
    /// minimized). The game waits until the callback returns, so its time is the screen's. A callback that animates
    /// measures the time between two calls itself.
    ///
    /// Inside the callback the session may make any call but those that wait, which fail on the game thread (see
    /// below). `bwr_draw`, `bwr_image_set`, `bwr_image_share`, `bwr_text_size`, `bwr_hide_ui` and `bwr_set_filter` take
    /// effect in the update being drawn, the other calls of the screen from the next update on; `bwr_text_size` with
    /// `BWR_RESOLUTION_RENDER` measures at that update's render size. `bwr_acquire` reads the game as it stands, the
    /// last frame the game stepped, with a read of its own that no frame boundary shares, so it costs a whole read of
    /// the subscribed sources each time: keep the frame of the frame callback instead where it will do. `bwr_release`,
    /// `bwr_submit` (its commands run at the next frame boundary) and `bwr_result_poll` work as on the game thread
    /// elsewhere. `bwr_step`, `bwr_result_wait` and `bwr_render_wait` fail on the game thread; the callback must not
    /// wait for another thread either, as the screen does not update until it returns.
    ///
    /// A screen update the game draws while a frame, loop or render callback runs (a frame callback that presses a menu
    /// button runs the game's dialog loop, which draws) calls no render callback.
    ///
    /// The rules are those of `bwr_set_frame_callback`: every session has its own callback and user value, they run in
    /// the order they were first registered, a second registration replaces the first and keeps its place, `NULL`
    /// removes it, and closing the session does too. Fails with `BWR_UNSUPPORTED` for a `bwr_open` session and when
    /// this process runs no frame hook: the game cannot call a function of another process, so a session there waits
    /// for the screen updates with `bwr_render_wait` and draws after each.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; the callback and `user`
    /// follow the rules of `bwr_set_frame_callback`.
    pub unsafe extern "C" fn bwr_set_render_callback(
        session: *mut BwrSession,
        callback: Option<extern "C" fn(*mut std::ffi::c_void)>,
        user: *mut std::ffi::c_void,
    ) -> BwrStatus {
        guarded(session, |session| {
            if let Err(status) = require_self(session) {
                return status;
            }
            platform::set_render_callback(session, callback, user)
        })
    }
}

export! {
    /// Closes `session`; NULL does nothing. Frames acquired from it stay valid
    /// until they are released. Its frame, loop, input and render callbacks and its draw list end; from
    /// another thread the call returns once a call of its callbacks in progress has returned,
    /// inside a callback at once (see `bwr_set_frame_callback`).
    ///
    /// # Safety
    /// `session` is NULL or from `bwr_open`/`bwr_open_self`, and not used afterwards.
    pub unsafe extern "C" fn bwr_close(session: *mut BwrSession) {
        if !session.is_null() {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(session))));
        }
    }
}

export! {
    /// Selects the sources (`BWR_SOURCE_*` bits) the following `bwr_acquire`
    /// calls read; a new session reads none. Fewer sources make a faster read. A bit
    /// no `BWR_SOURCE_*` of this DLL sets is kept and reads nothing, so a program built with a newer
    /// header may ask for a source an older DLL lacks: the frame's `sources` leaves it out.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_subscribe(session: *mut BwrSession, #[csharp = "BwrSource sources"] sources: u64) -> BwrStatus {
        guarded(session, |session| {
            session.engine.subscribe(sources);
            BwrStatus::Ok
        })
    }
}

export! {
    /// Reads the subscribed sources of the current game frame into a new frame, without waiting for a new game frame (see `bwr_step`).
    ///
    /// `*out` receives the frame (NULL on failure). The frame and its tables stay valid and unchanged until `bwr_release`; several frames may be held at once. Its `sources` names the tables it carries: a subscribed source that could not be read is missing and its table pointer is NULL.
    ///
    /// A `bwr_open_self` session that acquires on the game thread at a frame boundary shares the one read the boundary makes for every reader in the process; its frame still carries only the session's subscribed tables.
    ///
    /// On a game running the in-game DLL the frame is the copy its game thread published at the frame boundary. While a match is paused, or a network game has waited 250 ms for a player's turn (`Players.waiting`), and steps no frame, the same game frame is published again every 50 ms (in a paused game with code patches, on its first paused pass after each 50 ms), and on the next pass when a pause starts or ends. Right after a subscription change the call waits briefly for the new sources; a source still not carried then stays NULL.
    ///
    /// Returns `BWR_NOT_IN_GAME` outside a match. Returns `BWR_TIMEOUT` when a match runs but its state could not be read just now (call again; it is no change of match), when nothing was published since the subscription, or when the frame being published stays mid-write within the wait. Returns `BWR_GONE` when the process exited and `BWR_FAILED` when its memory cannot be read.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one pointer write.
    pub unsafe extern "C" fn bwr_acquire(session: *mut BwrSession, #[csharp = "out BwrFrame* frame"] out: *mut *const BwrFrame) -> BwrStatus {
        if !out.is_null() {
            *out = std::ptr::null();
        }
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            match platform::acquire(session) {
                Ok(frame) => {
                    *out = Box::into_raw(lease(frame, session.engine.sequence(), session.engine.sources())).cast::<BwrFrame>();
                    BwrStatus::Ok
                }
                Err(error) => {
                    session.error = message(&error);
                    status(&error)
                }
            }
        })
    }
}

export! {
    /// Reads the last frame the game published of the match that ended last into a new frame, as `bwr_acquire` hands one
    /// out: the match's result stays readable after the match, in `BWR_SOURCE_PLAYERS` (`victory`, `left_game`, the
    /// scores) and `BWR_SOURCE_GAME` (`local_result`), with `game_frame` its length and `match_id` the match.
    ///
    /// A match ends for this call when the game publishes a frame of no match or of another match, so the menus after it, a
    /// restart and a replay seeking back all end one. The frame stays readable until the next match ends. It carries the
    /// frame tables of the sources the game published then, which are those its readers had subscribed to: a program
    /// subscribes to the tables it wants before the match ends. The tables read once per match (`TERRAIN` to
    /// `TRIGGER_ACTIONS`) are not kept, and their pointers are NULL.
    ///
    /// Needs a `bwr_open` session on a game running the in-game DLL, which publishes its frames; a `bwr_open_self` session
    /// sees every frame in its frame callback and keeps the one it wants. Returns `BWR_NOT_IN_GAME` before a match ended,
    /// `BWR_NO_DLL` on a game without the in-game DLL, `BWR_UNSUPPORTED` for a `bwr_open_self` session, `BWR_TIMEOUT` when
    /// the frame was being written for the whole wait (call again) and `BWR_GONE` when the process exited with no match
    /// ended. A session that read the game's frames before it exited still gets the last frame of a match that ended.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one pointer write.
    pub unsafe extern "C" fn bwr_acquire_last(session: *mut BwrSession, #[csharp = "out BwrFrame* frame"] out: *mut *const BwrFrame) -> BwrStatus {
        if !out.is_null() {
            *out = std::ptr::null();
        }
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            if session.is_self {
                return fail(session, BwrStatus::Unsupported, "a bwr_open_self session reads every frame itself: keep the last one of the match");
            }
            platform::follow_dll(session);
            if !session.engine.reads_published() {
                return fail(session, BwrStatus::NoDll, "the last frame of a match is kept by the in-game DLL, which this game does not run");
            }
            match session.engine.acquire_last() {
                Ok(frame) => {
                    *out = Box::into_raw(lease(frame, session.engine.sequence(), session.engine.sources())).cast::<BwrFrame>();
                    BwrStatus::Ok
                }
                Err(error) => fail(session, status(&error), &error),
            }
        })
    }
}

export! {
    /// Waits up to `timeout_ms` for a game frame newer than the one this session acquired last, or a new match; `bwr_acquire` then reads it.
    ///
    /// Returns `BWR_OK` at once when there already is one, `BWR_TIMEOUT` when none came, `BWR_NOT_IN_GAME` outside a match and `BWR_GONE` when the process exited. The game may have stepped more than one frame since; compare `game_frame`. A paused game steps no frame, so the call times out; `bwr_acquire` then reads the frame the game publishes again, which shows the pause and the commands the game ran with it.
    ///
    /// A frame callback runs once per game frame and needs no step. Nothing waits on the game thread, where no frame can come while it waits: there this call, like `bwr_result_wait`, fails with `BWR_INVALID`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_step(session: *mut BwrSession, timeout_ms: u32) -> BwrStatus {
        guarded(session, |session| {
            if platform::on_game_thread() {
                return invalid(session, "the game thread cannot wait for a frame that only it advances");
            }
            if let Err(status) = require_running(session) {
                return status;
            }
            platform::follow_dll(session);
            match session.engine.step(std::time::Duration::from_millis(u64::from(timeout_ms))) {
                Ok(()) => BwrStatus::Ok,
                Err(error) => {
                    session.error = message(&error);
                    status(&error)
                }
            }
        })
    }
}

export! {
    /// Releases a frame from `bwr_acquire` or `bwr_acquire_last`; NULL does nothing. Any thread may
    /// call it, also after the `bwr_close` of the session that acquired it.
    ///
    /// # Safety
    /// `frame` is NULL or from `bwr_acquire` or `bwr_acquire_last` and not released before.
    pub unsafe extern "C" fn bwr_release(frame: *const BwrFrame) {
        if !frame.is_null() {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(frame.cast_mut().cast::<Lease>()))));
        }
    }
}

export! {
    /// Queues `count` commands and returns at once; the ids written to `out_ids` (one per command) name them in `bwr_result_poll`.
    ///
    /// `commands` is an array of `count` elements of `command_size` bytes each, the program's `sizeof(BwrCommand)` (see `bwr_abi_version`).
    ///
    /// Needs a game running the in-game DLL; a session opened before the game loaded it reaches it once it runs. A command is submitted against the session's last acquired frame: it runs only in that frame's match, and its units are the ids of that frame. A session whose last acquire found no match, or that acquired none, submits commands that run in the match running at the frame boundary that executes them. A command that reaches the frame boundary outside its match ends `BWR_RESULT_UNAVAILABLE`, except `BWR_COMMAND_SET_MAP`, which needs no match.
    ///
    /// Commands queue on the session's own lane of the game's command queue and run at its next frame boundary. Inside a frame callback that is this very boundary, and a command that finds the lane full (256 queued) runs the queued ones first, so a callback may submit any number. From another thread a full lane is waited on for a moment, then the command ends `BWR_RESULT_UNAVAILABLE`; the game thread outside a frame callback, which nothing would drain for, does not wait and ends it the same way at once.
    ///
    /// A session's commands run in the order it submitted them; commands that reach the same frame boundary run in the order of their ids. The lane is the session's from its first submit until it closes, so a program that stops or exits halfway holds up no other session; the game frees the lane of a program that exited.
    ///
    /// A field a command's kind does not read is ignored. What the game thread finds wrong with a field the kind reads (out of range, more than 24 units) ends the command `BWR_RESULT_FAILED`, not the call, and `bwr_result_message` says why.
    ///
    /// Returns `BWR_GONE` when the game process exited, `BWR_NO_DLL` when the game runs no in-game DLL, `BWR_INSTALL_FAILED` when that DLL could not install its frame hook, and `BWR_BUSY`, queuing none, when the 16 lanes are all held by other sessions of running programs. Returns `BWR_INVALID`, and queues none, for NULL `commands` or `out_ids`, `count` 0, a `command_size` below the `BwrCommand` of ABI 1.0, a `kind` that is no `BWR_COMMAND_*` value (0 among them), a bit of `flags` no `BWR_COMMAND_FLAG_*` sets, a `reserved` other than 0, or NULL `units` with `unit_count` above 0 in a unit kind.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `commands` holds `count` commands of
    /// `command_size` bytes each, whose `units` arrays are valid; `out_ids` is valid for `count` writes.
    pub unsafe extern "C" fn bwr_submit(
        session: *mut BwrSession,
        commands: *const BwrCommand,
        count: u32,
        command_size: u32,
        #[csharp = "ulong* ids"] out_ids: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if commands.is_null() || out_ids.is_null() || count == 0 {
                return invalid(session, "commands and out_ids must not be NULL and count must be above 0");
            }
            let stride = command_size as usize;
            let mut parsed = Vec::with_capacity((count as usize).min(SUBMIT_RESERVE));
            for index in 0..count as usize {
                let Some(command) = read_prefix::<BwrCommand>(commands.cast::<u8>().add(index * stride), stride) else {
                    return invalid(session, "command_size is below the BwrCommand of ABI 1.0: pass sizeof(BwrCommand)");
                };
                match command::convert(&command) {
                    Ok(command) => parsed.push(command),
                    Err(reason) => return invalid(session, reason),
                }
            }
            platform::submit(session, &parsed, out_ids)
        })
    }
}

/// A count is not trusted as the size to reserve before the commands it counts are read.
const SUBMIT_RESERVE: usize = 256;

export! {
    /// Current result of `id`, an id of `bwr_submit` or of a request (`bwr_lobby_*`, `bwr_menu_press`, `bwr_menu_select`,
    /// `bwr_file_copy`, `bwr_game_save`), into `*out`, without waiting. `out->size` is set before the call (see
    /// `bwr_abi_version`).
    ///
    /// A queued command reads `BWR_RESULT_PENDING` until the frame boundary executes it; a request reads it until its
    /// effect shows in the game or it fails. The game keeps the results of the newest 1024 command ids and the newest 64
    /// request ids; an older one reads `BWR_RESULT_EXPIRED`. The ids are the game's, so any session on the game may poll
    /// them. When the result is not `BWR_RESULT_OK`, `bwr_result_message` says why.
    ///
    /// Fails with `BWR_INVALID` for a NULL `out`, a `size` below the `BwrResult` of ABI 1.0 or an id the game never issued
    /// (0 among them), with `BWR_GONE` when the game process exited, with `BWR_NO_DLL` when the game runs no in-game DLL and with `BWR_INSTALL_FAILED` when that DLL could not install its frame hook.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one write.
    pub unsafe extern "C" fn bwr_result_poll(session: *mut BwrSession, id: u64, #[csharp = "ref BwrResult result"] out: *mut BwrResult) -> BwrStatus {
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            match result(session, id) {
                Ok((result, _)) => write_result(session, out, result),
                Err(status) => status,
            }
        })
    }
}

/// The top bit of an id tells a request from a command.
pub(crate) const REQUEST_ID: u64 = 1 << 63;

/// The state, frame and reason a command or request ended with.
pub(crate) type Ended = (u32, u32, String);

fn result(session: &mut BwrSession, id: u64) -> Result<(BwrResult, String), BwrStatus> {
    if id & !REQUEST_ID == 0 {
        return Err(invalid(session, "id 0 names no command or request"));
    }
    let (lookup, never_issued) = platform::lookup(session, id)?;
    let (state, frame_hint, text) = match lookup {
        Lookup::Kept(kept) => kept,
        Lookup::Pending => (command::RESULT_PENDING, 0, String::new()),
        Lookup::Expired => (command::RESULT_EXPIRED, 0, String::new()),
        Lookup::Unknown => return Err(invalid(session, never_issued)),
    };
    Ok((BwrResult { size: 0, state, id, frame_hint, reserved: 0 }, text))
}

unsafe fn write_result(session: &mut BwrSession, out: *mut BwrResult, result: BwrResult) -> BwrStatus {
    if write_sized(out, result) {
        BwrStatus::Ok
    } else {
        invalid(session, "BwrResult.size is below the BwrResult of ABI 1.0: set it to sizeof(BwrResult)")
    }
}

export! {
    /// Waits up to `timeout_ms` for `id` (as in `bwr_result_poll`) to end and writes its result to `*out`: `BWR_OK` once
    /// it ended (any state but `BWR_RESULT_PENDING`), `BWR_TIMEOUT` with the result still `BWR_RESULT_PENDING` when it did
    /// not. Waiting longer is the program's choice and a timeout does not stop the command or request: `bwr_lobby_cancel`
    /// ends a request. Fails as `bwr_result_poll` does, and with `BWR_INVALID` on the game thread of the process (a frame
    /// callback), which would wait for itself.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out` is valid for one write.
    pub unsafe extern "C" fn bwr_result_wait(session: *mut BwrSession, id: u64, timeout_ms: u32, #[csharp = "ref BwrResult result"] out: *mut BwrResult) -> BwrStatus {
        guarded(session, |session| {
            if out.is_null() {
                return invalid(session, "out is NULL");
            }
            if platform::on_game_thread() {
                return invalid(session, "the game thread cannot wait for a result that only it makes");
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(u64::from(timeout_ms));
            loop {
                let result = match result(session, id) {
                    Ok((result, _)) => result,
                    Err(status) => return status,
                };
                let pending = result.state == command::RESULT_PENDING;
                let status = write_result(session, out, result);
                if status != BwrStatus::Ok || !pending {
                    return status;
                }
                if std::time::Instant::now() >= deadline {
                    return fail(session, BwrStatus::Timeout, "the command or request did not end within timeout_ms");
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        })
    }
}

export! {
    /// Writes why `id` (as in `bwr_result_poll`) did not end `BWR_RESULT_OK` to `buffer` and its length to `*out_length`
    /// (see Text in the overview): for a command a sentence of this ABI, for a request the text the game put up, in its
    /// language, or this ABI's own. Empty while the id is pending, once it ended `BWR_RESULT_OK`, and once it expired.
    /// Fails as `bwr_result_poll` does, and with `BWR_INVALID` for a NULL `out_length` or a NULL `buffer` with a
    /// `capacity` above 0.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `buffer` is valid for `capacity` bytes of writes and `out_length`
    /// for one write.
    pub unsafe extern "C" fn bwr_result_message(
        session: *mut BwrSession,
        id: u64,
        buffer: *mut c_char,
        capacity: u32,
        out_length: *mut u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_length.is_null() || (buffer.is_null() && capacity != 0) {
                return invalid(session, "out_length must not be NULL, nor buffer with a capacity");
            }
            match result(session, id) {
                Ok((_, text)) => {
                    write_text(&text, buffer, capacity, out_length);
                    BwrStatus::Ok
                }
                Err(status) => status,
            }
        })
    }
}

export! {
    /// Loads a DLL into running game `pid` through a window hook (UTF-8 paths).
    ///
    /// With `export_name` NULL it loads the in-game DLL alone: `module` is the `bwrapi.dll` to load, NULL for the DLL that holds this function. It returns once the DLL installed its frame hook, at once when the game runs it already. A program that only reads and commands needs nothing more.
    ///
    /// With `export_name` set it loads the module DLL at `module`: `export_name` names the module's `WH_CALLWNDPROC` hook procedure, which runs on the game thread and installs the module there. The hook is removed after its first message, so a module that stays must pin itself in memory. The `bwrapi.dll` beside the module is loaded first when the game does not run one yet. Loading the same file again does not load a second copy.
    ///
    /// The DLL must have the game's pointer width; a game of the other width is loaded by the `bwrapi-inject.exe` beside it. Sessions opened with `bwr_open` before the injection take commands and requests once the DLL runs.
    ///
    /// Returns `BWR_INVALID` for a NULL `module` with an `export_name` and for a non-UTF-8 argument, `BWR_GONE` when no process has the id `pid` or it ended, `BWR_FAILED` when the load fails (no game window yet, a DLL that does not load or install) and `BWR_UNSUPPORTED` on a system other than Windows; the message is read with `bwr_last_error(NULL)`.
    ///
    /// # Safety
    /// `module` and `export_name` are NUL-terminated strings or NULL.
    pub unsafe extern "C" fn bwr_inject(pid: u32, #[csharp = "string? module"] module: *const c_char, #[csharp = "string? exportName"] export_name: *const c_char) -> BwrStatus {
        guarded_global(|| {
            if module.is_null() && !export_name.is_null() {
                return global_failure(BwrStatus::Invalid, "a module with an export_name needs its path in module");
            }
            let text = |pointer: *const c_char| (!pointer.is_null()).then(|| CStr::from_ptr(pointer).to_str()).transpose();
            let (Ok(module), Ok(export_name)) = (text(module), text(export_name)) else {
                return global_failure(BwrStatus::Invalid, "module and export_name must be UTF-8");
            };
            match platform::inject(pid, module, export_name) {
                Ok(()) => BwrStatus::Ok,
                Err((status, error)) => global_failure(status, error),
            }
        })
    }
}

export! {
    /// Message of the last call on `session` that returned a status other than
    /// `BWR_OK`; with `session` NULL, of the calling thread's last call that has
    /// no session (`bwr_open`, `bwr_open_self`, `bwr_inject`, `bwr_start`,
    /// `bwr_config_string`, `bwr_config_int`, `bwr_instance_number`, `bwr_games`, `bwr_picture_read`) or was given a NULL session.
    /// Every such call sets a message of its own and clears it first, so the
    /// message is empty after a call that returned `BWR_OK`. UTF-8, valid until
    /// the next call on the same session or thread.
    ///
    /// # Safety
    /// `session` is NULL or from `bwr_open`/`bwr_open_self`.
    pub unsafe extern "C" fn bwr_last_error(session: *const BwrSession) -> *const c_char {
        match session.as_ref() {
            Some(session) => {
                let holder = session.caller.load(Ordering::Acquire);
                if REFUSED_ON.with(Cell::get) == std::ptr::from_ref(session) as usize {
                    OPEN_ERROR.with(|error| error.borrow().as_ptr())
                } else if holder == 0 || holder == thread_token() {
                    session.error.as_ptr()
                } else {
                    OPEN_ERROR.with(|error| error.borrow().as_ptr())
                }
            }
            None => OPEN_ERROR.with(|error| error.borrow().as_ptr()),
        }
    }
}

export! {
    /// Has the in-game DLL of the game of `session` read its configuration and apply it to the game: the BWAPI
    /// configuration file `bwapi-data/bwapi.ini` beside the game's executable (or the file `BWAPI_CONFIG_INI` names), each
    /// key of which the variable `BWAPI_CONFIG_<SECTION>__<KEY>` of the game's environment overrides (see
    /// `BwrStartOptions.environment`). It applies the `[auto_menu]` menu automation and its replay save, the `[starcraft]`
    /// seed override and lag drop, and the `[window]` placement. A missing file is BWAPI's defaults. The DLL applies
    /// nothing on its own: a game nobody calls this for keeps the game's own behavior whatever the file says. Once applied,
    /// the settings are read again at every match start and end; calling this again reads the file again, and while a
    /// lobby request has the menus, the auto menu settings it reads wait for the lobby to end.
    ///
    /// It is a request as `bwr_lobby_create` is, from a `bwr_open` session as from a `bwr_open_self` session: the id written
    /// to `*out_id` names it in `bwr_result_poll`, and it ends `BWR_RESULT_OK` once the game thread applied the
    /// configuration, at the thread's next pass. Id, `BWR_BUSY` and failures are those of `bwr_lobby_create`.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_id` is valid for one write.
    pub unsafe extern "C" fn bwr_config_apply(session: *mut BwrSession, out_id: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_id.is_null() {
                return invalid(session, "out_id is NULL");
            }
            *out_id = 0;
            platform::post(session, Request::new(kind::CONFIG), out_id)
        })
    }
}

export! {
    /// Reads one value of the BWAPI configuration as `bwr_config_apply` reads
    /// it, in the calling process: the variable `BWAPI_CONFIG_<SECTION>__<KEY>` when it is set, else the key
    /// in the file `BWAPI_CONFIG_INI` names or in `bwapi-data/bwapi.ini` beside the
    /// executable of this process. Writes the value to `buffer` and its length to
    /// `*out_length` as every call that writes text does (see Text in the
    /// overview); a key that is not set is the empty string. Fails with
    /// `BWR_INVALID` for a NULL or non-UTF-8 `section` or `key`, a NULL
    /// `out_length`, or a NULL `buffer` with a `capacity` above 0.
    ///
    /// # Safety
    /// `section` and `key` are NUL-terminated strings; `buffer` is valid for
    /// `capacity` bytes of writes and `out_length` for one write.
    pub unsafe extern "C" fn bwr_config_string(
        section: *const c_char,
        key: *const c_char,
        buffer: *mut c_char,
        capacity: u32,
        out_length: *mut u32,
    ) -> BwrStatus {
        guarded_global(|| {
            if section.is_null() || key.is_null() || out_length.is_null() || (buffer.is_null() && capacity != 0) {
                return global_failure(BwrStatus::Invalid, "section, key and out_length must not be NULL, nor buffer with a capacity");
            }
            let (Ok(section), Ok(key)) = (CStr::from_ptr(section).to_str(), CStr::from_ptr(key).to_str()) else {
                return global_failure(BwrStatus::Invalid, "section and key must be UTF-8");
            };
            write_text(&platform::config_string(section, key), buffer, capacity, out_length);
            BwrStatus::Ok
        })
    }
}

export! {
    /// Reads one integer of the BWAPI configuration: the variable
    /// `BWAPI_CONFIG_<SECTION>__<KEY>` when it is set, else the key in the file
    /// `BWAPI_CONFIG_INI` names or in `bwapi-data/bwapi.ini` beside the executable
    /// of this process. The file value reads as the Windows profile API reads an
    /// integer. Writes the value to `*value`, or `default_value` when the key is
    /// not set. Fails with `BWR_INVALID` for a NULL or non-UTF-8 `section` or
    /// `key`, or a NULL `value`.
    ///
    /// # Safety
    /// `section` and `key` are NUL-terminated strings; `value` is valid for one write.
    pub unsafe extern "C" fn bwr_config_int(section: *const c_char, key: *const c_char, default_value: i32, value: *mut i32) -> BwrStatus {
        guarded_global(|| {
            if section.is_null() || key.is_null() || value.is_null() {
                return global_failure(BwrStatus::Invalid, "section, key and value must not be NULL");
            }
            let (Ok(section), Ok(key)) = (CStr::from_ptr(section).to_str(), CStr::from_ptr(key).to_str()) else {
                return global_failure(BwrStatus::Invalid, "section and key must be UTF-8");
            };
            *value = platform::config_int(section, key, default_value);
            BwrStatus::Ok
        })
    }
}

export! {
    /// Writes to `*value` the instance number of this process, BWAPI's `instanceID`:
    /// the number of running processes of this executable, this one included, so
    /// the first game is 1. Fails with `BWR_INVALID` for a NULL `value`.
    ///
    /// # Safety
    /// `value` is valid for one write.
    pub unsafe extern "C" fn bwr_instance_number(value: *mut u32) -> BwrStatus {
        guarded_global(|| {
            if value.is_null() {
                return global_failure(BwrStatus::Invalid, "value must not be NULL");
            }
            *value = platform::instance_number();
            BwrStatus::Ok
        })
    }
}

/// The longest prefix of `text` of at most `limit` bytes that does not end inside a UTF-8 character.
pub(crate) fn utf8_prefix(text: &[u8], limit: usize) -> &[u8] {
    let mut length = limit.min(text.len());
    while length > 0 && length < text.len() && text[length] & 0xC0 == 0x80 {
        length -= 1;
    }
    &text[..length]
}

pub(crate) unsafe fn write_text(text: &str, buffer: *mut c_char, capacity: u32, out_length: *mut u32) {
    *out_length = u32::try_from(text.len()).unwrap_or(u32::MAX);
    if capacity == 0 {
        return;
    }
    let text = utf8_prefix(text.as_bytes(), capacity as usize - 1);
    std::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast::<u8>(), text.len());
    *buffer.add(text.len()) = 0;
}

constants! {
    /// `BwrChat.kind` values; 0 is no line.
    /// - `SENT`: A line the local player typed, kept instead of sent.
    /// - `RECEIVED`: A line the game recorded as received.
    pub const CHAT_KINDS: [(&str, u32); 2] = {
        use bwrapi_protocol::chat::chat_kind::*;
        [("SENT", SENT), ("RECEIVED", RECEIVED)]
    };
}

constants! {
    /// `bwr_key` actions.
    /// - `PRESS`: A key press: the key goes down and comes up again.
    /// - `DOWN`: The key goes down.
    /// - `UP`: The key comes up.
    /// - `CHAR`: A typed character, the UTF-16 code unit `key`.
    /// - `SHIFT`: Or-ed into an action: shift is down for that event.
    /// - `CONTROL`: Or-ed into an action: control is down for that event, as for a control group (`BWR_KEY_PRESS | BWR_KEY_CONTROL` and a digit).
    /// - `ALT`: Or-ed into an action: alt is down for that event.
    pub const KEY_ACTIONS: [(&str, u32); 7] = {
        use bwrapi_protocol::input::{key_action::*, modifier};
        [("PRESS", PRESS), ("DOWN", DOWN), ("UP", UP), ("CHAR", TYPED), ("SHIFT", modifier::SHIFT), ("CONTROL", modifier::CONTROL), ("ALT", modifier::ALT)]
    };
}

export! {
    /// Sends a keyboard message to the window of the game of `session`, as the player's keyboard would: `key` is a
    /// Windows virtual-key code (the UTF-16 code unit for `BWR_KEY_CHAR`) and `action` a `BWR_KEY_*` value. The game
    /// takes its menu and match keys this way, for example `S`, `E`, `O` and `U` in its main menu. Without a modifier
    /// it works from any process on any game, with or without the in-game DLL, and returns once the message is posted;
    /// what the game does with it shows later. The call only posts a message, so any thread may make it, the game
    /// thread among them. The mouse is `bwr_mouse`.
    ///
    /// The keys that change a key (control with a digit assigns a control group, shift, alt) are or-ed into `action` as
    /// `BWR_KEY_SHIFT`, `BWR_KEY_CONTROL` and `BWR_KEY_ALT`: the game gets the modifier down before that key and up
    /// after it, unless the player holds it, all in one step of the game's thread, and the player's own keyboard is not
    /// touched. A modifier needs the in-game DLL. The game reads a modifier for its keys from the key state of its
    /// thread, which only real input and these flags change, so a modifier sent as a `BWR_KEY_DOWN` and a `BWR_KEY_UP`
    /// of its own around a key is not held for that key.
    ///
    /// Fails with `BWR_INVALID` for an unknown action, with `BWR_NO_DLL` when a modifier is or-ed in and the game runs
    /// no in-game DLL, with `BWR_FAILED` when the game has no window (yet) and with `BWR_GONE` when it exited.
    ///
    /// A game that runs a BWAPI server may drop the orders this call makes: see Keys, mouse and files in the overview.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_key(session: *mut BwrSession, key: u32, #[csharp = "BwrKeyAction action"] action: u32) -> BwrStatus {
        guarded(session, |session| {
            if !KEY_ACTIONS.entries.iter().any(|(_, value)| *value == action & !MODIFIER_KEYS) {
                return invalid(session, "action is not a BWR_KEY_ action");
            }
            platform::post_key(session, key, action)
        })
    }
}

constants! {
    /// `bwr_mouse` actions.
    /// - `MOVE`: The pointer moves to the point.
    /// - `LEFT_DOWN`: The left button goes down at the point.
    /// - `LEFT_UP`: The left button comes up at the point.
    /// - `RIGHT_DOWN`: The right button goes down at the point.
    /// - `RIGHT_UP`: The right button comes up at the point.
    /// - `WHEEL_UP`: The wheel turns one notch away from the player at the point.
    /// - `WHEEL_DOWN`: The wheel turns one notch toward the player at the point.
    /// - `SHIFT`: Or-ed into an action: shift is down for that event. A click adds the unit to the selection, or takes it out when it is selected; a right click queues the order.
    /// - `CONTROL`: Or-ed into an action: control is down for that event. A click selects the units of the clicked unit's type that are on the screen.
    /// - `ALT`: Or-ed into an action: alt is down for that event. A click does what control does.
    pub const MOUSE_ACTIONS: [(&str, u32); 10] = {
        use bwrapi_protocol::input::{modifier, mouse_action::*};
        [
            ("MOVE", MOVE),
            ("LEFT_DOWN", LEFT_DOWN),
            ("LEFT_UP", LEFT_UP),
            ("RIGHT_DOWN", RIGHT_DOWN),
            ("RIGHT_UP", RIGHT_UP),
            ("WHEEL_UP", WHEEL_UP),
            ("WHEEL_DOWN", WHEEL_DOWN),
            ("SHIFT", modifier::SHIFT),
            ("CONTROL", modifier::CONTROL),
            ("ALT", modifier::ALT),
        ]
    };
}

pub(crate) use bwrapi_protocol::input::MODIFIERS as MODIFIER_KEYS;

export! {
    /// Puts a mouse event of the player at game screen pixel (`x`, `y`) into the game of `session`: `action` is a
    /// `BWR_MOUSE_*` value. The point is in the pixels `BwrViewport.mouse_x` and `mouse_y` count: the game screen is 480
    /// pixels tall and as wide as the window makes it (640 at 4:3; `BwrViewport.screen_width` and `screen_height`
    /// give both), and a point outside it is taken at its nearest
    /// edge. A click is a `BWR_MOUSE_LEFT_DOWN` and a `BWR_MOUSE_LEFT_UP` at one point, a selection box a down, moves
    /// and an up, and each call is one event in the order of the calls.
    ///
    /// The game takes the point from the call and not from the real pointer, so the player's mouse stays where it is
    /// and keeps working, the window needs no focus, and no capture is left behind. The game keeps the point (its
    /// pointer, the highlight under it, the shape of a building to place) until the player's mouse moves or clicks;
    /// their next move takes the pointer back. The game itself still moves the real pointer when a match starts.
    ///
    /// Each event goes the way of the player's mouse: the input callbacks and the captures of `bwr_input_capture` see it
    /// first, as the window message the mouse sends for it, and one that keeps it keeps it from the game.
    ///
    /// The keys that change a click (shift to add to a selection or queue an order, control or alt for the units of one
    /// type on the screen) are or-ed into `action` as `BWR_MOUSE_SHIFT`, `BWR_MOUSE_CONTROL` and `BWR_MOUSE_ALT`: the
    /// game gets the key down before that event and up after it, unless the player holds the key, and the player's own
    /// keyboard is not touched.
    ///
    /// Needs the in-game DLL and runs on the game thread at its next message, so a call returns once the message is
    /// posted; what the game does with it shows later. Any thread may make the call, the game thread among them.
    ///
    /// Fails with `BWR_INVALID` for an unknown action, with `BWR_NO_DLL` when the game runs no in-game DLL, with
    /// `BWR_FAILED` when the game has no window (yet) and with `BWR_GONE` when it exited.
    ///
    /// A game that runs a BWAPI server may drop the orders this call makes: see Keys, mouse and files in the overview.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_mouse(session: *mut BwrSession, x: i32, y: i32, #[csharp = "BwrMouseAction action"] action: u32) -> BwrStatus {
        guarded(session, |session| {
            if !MOUSE_ACTIONS.entries.iter().any(|(_, value)| *value == action & !MODIFIER_KEYS) {
                return invalid(session, "action is not a BWR_MOUSE_ action");
            }
            platform::post_mouse(session, x, y, action)
        })
    }
}

constants! {
    /// `BwrInput.kind` values. A later DLL may pass a kind not in this table: a callback gives the game the events of
    /// a kind it does not know by returning 0.
    /// - `KEY_DOWN`: A key went down; `key` is its virtual-key code.
    /// - `KEY_UP`: A key came up; `key` is its virtual-key code.
    /// - `CHAR`: A typed character; `key` is its UTF-16 code unit.
    /// - `MOUSE_MOVE`: The pointer moved to (`x`, `y`).
    /// - `MOUSE_DOWN`: The mouse button `button` went down at (`x`, `y`).
    /// - `MOUSE_UP`: The mouse button `button` came up at (`x`, `y`).
    /// - `MOUSE_DOUBLE`: The mouse button `button` went down a second time in a double click, at (`x`, `y`).
    /// - `MOUSE_WHEEL`: The wheel moved by `wheel` with the pointer at (`x`, `y`).
    /// - `MOUSE_HWHEEL`: The sideways wheel moved by `wheel`, positive to the right, with the pointer at (`x`, `y`).
    /// - `MOUSE_LEAVE`: The pointer left the game window. It cannot be kept from the game.
    /// - `FOCUS_GAINED`: The game window got the keyboard focus. It cannot be kept from the game.
    /// - `FOCUS_LOST`: The game window lost the keyboard focus; the keys held then come up without a `KEY_UP`. It cannot be
    ///   kept from the game.
    /// - `IME_START`: The IME began composing a string.
    /// - `IME_UPDATE`: The string being composed changed; `bwr_input_text` reads it.
    /// - `IME_RESULT`: The player committed a string; `bwr_input_text` reads it.
    /// - `IME_END`: The IME ended composing.
    pub const INPUT_KINDS: [(&str, u8); 16] = {
        use bwrapi_protocol::input::input_kind::*;
        [
            ("KEY_DOWN", KEY_DOWN),
            ("KEY_UP", KEY_UP),
            ("CHAR", CHAR),
            ("MOUSE_MOVE", MOUSE_MOVE),
            ("MOUSE_DOWN", MOUSE_DOWN),
            ("MOUSE_UP", MOUSE_UP),
            ("MOUSE_DOUBLE", MOUSE_DOUBLE),
            ("MOUSE_WHEEL", MOUSE_WHEEL),
            ("MOUSE_HWHEEL", MOUSE_HWHEEL),
            ("MOUSE_LEAVE", MOUSE_LEAVE),
            ("FOCUS_GAINED", FOCUS_GAINED),
            ("FOCUS_LOST", FOCUS_LOST),
            ("IME_START", IME_START),
            ("IME_UPDATE", IME_UPDATE),
            ("IME_RESULT", IME_RESULT),
            ("IME_END", IME_END),
        ]
    };
}
constants! {
    /// `BwrInput.button` values.
    /// - `LEFT`: The left button.
    /// - `RIGHT`: The right button.
    /// - `MIDDLE`: The middle button.
    /// - `X1`: The first extra button.
    /// - `X2`: The second extra button.
    pub const INPUT_BUTTONS: [(&str, u8); 5] = {
        use bwrapi_protocol::input::input_button::*;
        [("LEFT", LEFT), ("RIGHT", RIGHT), ("MIDDLE", MIDDLE), ("X1", X1), ("X2", X2)]
    };
}

abi_struct! {
    /// One input event of the player, as `bwr_set_input_callback` passes it. Its `kind` may be one the program's header
    /// does not list, from a newer DLL: a callback returns 0 for a kind it does not know.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct BwrInput {
        /// The bytes of the event `bwrapi.dll` wrote: its own `sizeof(BwrInput)` (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_INPUT_*`, or a kind a later DLL adds: ignore a kind you do not know and return 0 for it.
        #[csharp = "BwrInputKind"]
        pub kind: u8,
        /// `BWR_BUTTON_*`; 0 for an event without a button.
        #[csharp = "BwrButton"]
        pub button: u8,
        /// 1 for a key down the keyboard repeats while the key is held.
        pub repeat: u8,
        /// Always 0.
        pub reserved: u8,
        /// The `BWR_KEY_SHIFT`, `BWR_KEY_CONTROL` and `BWR_KEY_ALT` bits held when the message came, as `bwr_key` takes them.
        pub modifiers: u32,
        /// Key events: the virtual-key code. `BWR_INPUT_CHAR`: the UTF-16 code unit.
        pub key: u32,
        /// Mouse events: the point's x in game screen pixels, as `bwr_mouse` takes them.
        pub x: i32,
        /// Mouse events: the point's y in game screen pixels.
        pub y: i32,
        /// `BWR_INPUT_MOUSE_WHEEL`: the wheel movement, 120 for a notch, positive away from the player.
        /// `BWR_INPUT_MOUSE_HWHEEL`: the sideways movement, positive to the right.
        pub wheel: i32,
        /// Mouse events: the point's x in the pixels the game renders at (`Viewport.render_width`), as a
        /// `BWR_RESOLUTION_RENDER` draw list takes them, with a fraction where the window's client size and the render
        /// size differ. NaN for an event without a point and before the game's first screen update.
        pub render_x: f32,
        /// Mouse events: the point's y in render pixels (`Viewport.render_height`); NaN as `render_x` is.
        pub render_y: f32,
    }
}

typedef! {
    /// Called with the player's input event and the `user` value of `bwr_set_input_callback`; returns nonzero to keep the event from the game.
    pub type BwrInputCallback = extern "C" fn(*const BwrInput, *mut std::ffi::c_void) -> i32;
}

abi_struct! {
    /// Who a chat line from `bwr_chat_next` is of; the call writes its text to the caller's buffer.
    #[repr(C)]
    pub struct BwrChat {
        /// The caller's `sizeof(BwrChat)`, set before the call; the call sets it
        /// to the bytes it wrote (see `bwr_abi_version`).
        pub size: u32,
        /// `BWR_CHAT_*`; 0 when no line waits.
        #[csharp = "BwrChatKind"]
        pub kind: u32,
        /// The game player number a received line came from; `UINT32_MAX` for a
        /// sent line.
        pub player: u32,
    }
}

extensible!(BwrChat, player);

pub(crate) fn copy_text(out: &mut [u8], text: &[u8]) {
    let text = utf8_prefix(text, out.len() - 1);
    out[..text.len()].copy_from_slice(text);
    out[text.len()..].fill(0);
}

export! {
    /// Turns the in-game chat capture on (`enable` 1) or off (0) for `session`,
    /// which must come from `bwr_open_self`. While some session has it on, a line the
    /// local player types into the chat box is not sent but kept, and the lines the
    /// game records as received are kept with their sending player; each session
    /// that has it on takes every line with `bwr_chat_next`. With no session
    /// capturing, typed lines are sent as usual. Turning it off, or closing the
    /// session, drops the session's lines that were not taken.
    /// Every line the player types is kept, a window command such as `/wmode` among them.
    /// Fails with `BWR_UNSUPPORTED` for a `bwr_open` session and when this
    /// process runs no frame hook, and with `BWR_INVALID` for an `enable` above 1.
    ///
    /// # Safety
    /// `session` is from `bwr_open_self`.
    pub unsafe extern "C" fn bwr_chat_capture(session: *mut BwrSession, enable: u32) -> BwrStatus {
        guarded(session, |session| {
            if let Err(status) = require_self(session) {
                return status;
            }
            if enable > 1 {
                return invalid(session, "enable is 0 or 1");
            }
            platform::capture_chat(session, enable == 1)
        })
    }
}

export! {
    /// Takes the oldest chat line `session` kept: its kind and player into `*out`, its text (UTF-8) into `buffer` and the
    /// text's length into `*out_length` (see Text in the overview). `out->size` is set before the call (see
    /// `bwr_abi_version`). A line is taken whole or not at all: one whose text does not fit (`*out_length` is `capacity` or
    /// more) writes no text and stays the next line, so a call with a bigger buffer gets it. `out->kind` is 0,
    /// `*out_length` 0 and `buffer` empty when no line waits, and for a session that captures nothing. The session must come from
    /// `bwr_open_self`, as for `bwr_chat_capture`. Fails with `BWR_INVALID` for a NULL `out` or `out_length`, a `size` below
    /// the `BwrChat` of ABI 1.0 or a NULL `buffer` with a `capacity` above 0, and with `BWR_UNSUPPORTED` for a `bwr_open`
    /// session.
    ///
    /// # Safety
    /// `session` is from `bwr_open_self`; `out` is valid for one write, `buffer` for `capacity` bytes of writes and
    /// `out_length` for one write.
    pub unsafe extern "C" fn bwr_chat_next(
        session: *mut BwrSession,
        #[csharp = "ref BwrChat chat"] out: *mut BwrChat,
        buffer: *mut c_char,
        capacity: u32,
        out_length: *mut u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if let Err(status) = require_self(session) {
                return status;
            }
            if out.is_null() || out_length.is_null() || (buffer.is_null() && capacity != 0) {
                return invalid(session, "out and out_length must not be NULL, nor buffer with a capacity");
            }
            if session.chat.is_none() {
                session.chat = platform::next_chat(session);
            }
            let (kind, player, length) = match &session.chat {
                Some((kind, player, text)) => (*kind, *player, text.len()),
                None => (0, u32::MAX, 0),
            };
            if !write_sized(out, BwrChat { size: 0, kind, player }) {
                return invalid(session, "BwrChat.size is below the BwrChat of ABI 1.0: set it to sizeof(BwrChat)");
            }
            *out_length = u32::try_from(length).unwrap_or(u32::MAX);
            if length < capacity as usize {
                let text = session.chat.take().map(|(_, _, text)| text).unwrap_or_default();
                std::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast::<u8>(), text.len());
                *buffer.add(text.len()) = 0;
            }
            BwrStatus::Ok
        })
    }
}

const REPLAY_COMMANDS_MIN_CAPACITY: u32 = 1024;

export! {
    /// Copies the commands of the match's replay stream, from the stream offset `from_offset` on, into `buffer`: the
    /// commands the game recorded, every player's, or in a replay the commands it has played. Needs no subscription and
    /// does not touch the game thread.
    ///
    /// The stream starts at offset 0 with the match, and each reader keeps the offset it is at: the `*out_next_offset`
    /// of its last call, 0 before the first. Only commands of game frames the game has finished are copied, as many as
    /// `capacity` holds, so no command is handed out twice or missed, whatever other readers do. `capacity` is at least
    /// 1024, enough for any game frame.
    ///
    /// An entry is, little endian and packed: `u32` game frame, `u8` slot of the player that gave the command in the
    /// game's network layer, `u8` length, then `length` bytes of the command as the replay file holds it, the id
    /// first. `*out_written` is the bytes copied and `*out_next_offset` the offset to ask from next; with no new frame
    /// the call writes nothing and returns the same offset.
    ///
    /// A `from_offset` past the end of the stream means a new match began: the call writes nothing and sets
    /// `*out_next_offset` to 0, so the reader reads the new match from its start. A replay's stream ends at the
    /// commands of the frames it has played, so a replay sought back shows as a new match to a reader that read ahead
    /// of it.
    ///
    /// Fails with `BWR_INVALID` for a NULL pointer or a smaller `capacity`, with `BWR_NOT_IN_GAME` outside a match,
    /// `BWR_TIMEOUT` when the game's buffer could not be read just now (call again), `BWR_GONE` when the process
    /// exited and `BWR_FAILED` when its memory cannot be read.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `buffer` is valid for
    /// `capacity` bytes of writes; `out_written` and `out_next_offset` are valid for
    /// one write each.
    pub unsafe extern "C" fn bwr_replay_commands(
        session: *mut BwrSession,
        from_offset: u64,
        buffer: *mut u8,
        capacity: u32,
        out_written: *mut u32,
        out_next_offset: *mut u64,
    ) -> BwrStatus {
        guarded(session, |session| {
            if buffer.is_null() || out_written.is_null() || out_next_offset.is_null() || capacity < REPLAY_COMMANDS_MIN_CAPACITY {
                return invalid(session, "buffer and the outputs must not be NULL and capacity must be at least 1024");
            }
            *out_written = 0;
            *out_next_offset = from_offset;
            let Ok(from) = usize::try_from(from_offset) else {
                *out_next_offset = 0;
                return BwrStatus::Ok;
            };
            match session.engine.replay_commands(from, std::slice::from_raw_parts_mut(buffer, capacity as usize)) {
                Ok(Some((written, next))) => {
                    *out_written = written as u32;
                    *out_next_offset = next as u64;
                    BwrStatus::Ok
                }
                Ok(None) => {
                    *out_next_offset = 0;
                    BwrStatus::Ok
                }
                Err(error) => {
                    session.error = message(&error);
                    status(&error)
                }
            }
        })
    }
}

constants! {
    /// `BwrShape.kind` values, BWAPI's shape types.
    /// - `TEXT`: Text at (`x1`, `y1`).
    /// - `BOX`: Rectangle from (`x1`, `y1`) to (`x2`, `y2`).
    /// - `TRIANGLE`: Corners (`x1`, `y1`), (`x2`, `y2`), (`extra1`, `extra2`).
    /// - `CIRCLE`: Center (`x1`, `y1`), radius `extra1`.
    /// - `ELLIPSE`: Center (`x1`, `y1`), radii `extra1` (x) and `extra2` (y).
    /// - `DOT`: One pixel at (`x1`, `y1`).
    /// - `LINE`: From (`x1`, `y1`) to (`x2`, `y2`).
    /// - `IMAGE`: The `extra1` by `extra2` RGBA pixels at `data_offset` of the list's `pixels`, drawn into the rectangle from (`x1`, `y1`) to (`x2`, `y2`).
    /// - `SPRITE`: The image `image` of `bwr_image_set`, or its `source_*` rectangle, drawn into the rectangle from (`x1`, `y1`) to (`x2`, `y2`) and multiplied by `color`.
    /// - `CLIP`: Draws nothing; the shapes after it in its list are cut to the rectangle from (`x1`, `y1`) to (`x2`, `y2`) in its `coordinates`, until the next `CLIP` takes its place or the list ends. A rectangle of no width or height cuts nothing.
    /// - `OPACITY`: Draws nothing; the alpha of the shapes after it in its list is multiplied by the alpha byte of `color` (its fourth byte, whatever the list's `colors`), until the next `OPACITY` takes its place or the list ends. 255 multiplies by 1.
    pub const SHAPE_KINDS: [(&str, u8); 11] = {
        use bwrapi_protocol::draw::shape_kind::*;
        [
            ("TEXT", TEXT),
            ("BOX", BOX),
            ("TRIANGLE", TRIANGLE),
            ("CIRCLE", CIRCLE),
            ("ELLIPSE", ELLIPSE),
            ("DOT", DOT),
            ("LINE", LINE),
            ("IMAGE", IMAGE),
            ("SPRITE", SPRITE),
            ("CLIP", CLIP),
            ("OPACITY", OPACITY),
        ]
    };
}
constants! {
    /// `BwrShape.coordinates` values: BWAPI's coordinate types and the map anchor. The pixels of `SCREEN`, `MOUSE` and
    /// `MAP_ANCHOR` are those of the list's `resolution`.
    /// - `SCREEN`: Pixels from the top-left of the game screen.
    /// - `MAP`: Map pixels, placed and scaled as the game screen shows the map.
    /// - `MOUSE`: Pixels from the cursor.
    /// - `MAP_ANCHOR`: Pixels from where the game screen shows the map pixel (`anchor_x`, `anchor_y`): a shape that stays on its place of the map and keeps its size on the screen.
    pub const SHAPE_COORDINATES: [(&str, u8); 4] = {
        use bwrapi_protocol::draw::coordinates::*;
        [("SCREEN", SCREEN), ("MAP", MAP), ("MOUSE", MOUSE), ("MAP_ANCHOR", MAP_ANCHOR)]
    };
}
constants! {
    /// `BwrShape.target` values: what a shape is placed on (see `BwrShape`).
    /// - `NONE`: Nothing: the shape lies in its `coordinates`.
    /// - `UNIT`: The unit or building of id `target_id`, its rectangle as `target_box` says.
    /// - `PART`: The part `target_id` (one `BWR_PART_*` bit) of the game's console: `MINIMAP`, `PORTRAIT`, `UNIT_INFO`, `COMMAND_CARD`, `MENU_BUTTON`, `RESOURCES`, `SCOREBOARD` or `CHAT_INPUT` (while it shows, or while a session hides it), or `CURSOR`, the game cursor's quad.
    /// - `CONTROL`: The control of id `target_id` of the menu screen named by `target_name_offset` and `target_name_len`, as `bwr_menu_read` lists them, the id read as a signed 64-bit value (-32768 to 32767); id 0 is the screen itself.
    /// - `MINIMAP`: The minimap's map, the part of the minimap that shows the map, which the game shapes to the map's sides; `target_x`, `target_y`, `span_x` and `span_y` are map pixels.
    /// - `SCREEN`: The whole screen the game draws.
    pub const SHAPE_TARGETS: [(&str, u8); 6] = {
        use bwrapi_protocol::draw::target::*;
        [("NONE", NONE), ("UNIT", UNIT), ("PART", PART), ("CONTROL", CONTROL), ("MINIMAP", MINIMAP), ("SCREEN", SCREEN)]
    };
}
constants! {
    /// `BwrShape.target_box` values: the rectangle of a unit.
    /// - `COLLISION`: The box the unit takes on the map (its type's dimensions around its place).
    /// - `PICTURE`: The pictures the game draws the unit with this screen update, turret included, with the empty margin of their frames; the collision box until they are found.
    pub const TARGET_BOXES: [(&str, u8); 2] = {
        use bwrapi_protocol::draw::target_box::*;
        [("COLLISION", COLLISION), ("PICTURE", PICTURE)]
    };
}
constants! {
    /// `BwrShape.target_edge` bits, OR them to give several.
    /// - `KEEP`: A shape whose point lies off the screen is drawn with that point moved to the nearest place on the screen's edge and the shape moved inward until it lies on the screen (a text only by its point), and a unit wholly off the screen is drawn too: an arrow toward it.
    /// - `TURN`: A shape `KEEP` moved is turned by the direction from its point to where the point would be, 0 to the right: a box, image, sprite or text turned toward the unit.
    pub const TARGET_EDGES: [(&str, u8); 2] = {
        use bwrapi_protocol::draw::target_edge::*;
        [("KEEP", KEEP), ("TURN", TURN)]
    };
}
constants! {
    /// `BwrShape.layer` values: where among the game's own drawing a shape is drawn, bottom to top `TERRAIN`, `UNDER_UNIT`, `OVER_UNIT`, `SPRITES`, `WORLD`, `CONSOLE`, `CURSOR`.
    /// - `CONSOLE`: Over the game screen and its console, under the cursor.
    /// - `TERRAIN`: Over the terrain and the creep, under every unit, building and sprite; under the fog of war and the console.
    /// - `SPRITES`: Over every unit, building and sprite; under the fog of war and the console.
    /// - `WORLD`: Over the world and its fog of war, under the console and the game menu.
    /// - `CURSOR`: Over the cursor and everything else.
    /// - `UNDER_UNIT`: Just under the pictures of the unit the shape is placed on (`target` `UNIT`), over the shadows and the units drawn before it; not drawn until its pictures are found.
    /// - `OVER_UNIT`: Just over the unit's pictures, under the units drawn after it.
    pub const DRAW_LAYERS: [(&str, u8); 7] = {
        use bwrapi_protocol::draw::layer::*;
        [
            ("CONSOLE", CONSOLE),
            ("TERRAIN", TERRAIN),
            ("SPRITES", SPRITES),
            ("WORLD", WORLD),
            ("CURSOR", CURSOR),
            ("UNDER_UNIT", UNDER_UNIT),
            ("OVER_UNIT", OVER_UNIT),
        ]
    };
}
constants! {
    /// `bwr_image_game` and `bwr_picture_read` kinds: the game's own pictures, read from its data, straight RGBA. The icons and wireframes are white and gray masks the game colors as it draws them: the sprite's `color` is multiplied into them, and with `BWR_IMAGE_FLAG_TINT` they are drawn wholly in it.
    /// - `COMMAND_ICON`: A command card icon; a unit type's icon is the one of its unit type id.
    /// - `WIREFRAME`: The wireframe of one selected unit, of its unit type id: a strip of square frames side by side, the parts to color by hit points first.
    /// - `GROUP_WIREFRAME`: The small wireframe of a unit in a selected group.
    /// - `TRANSPORT_WIREFRAME`: The wireframe of a unit inside a transport.
    /// - `UNIT`: A frame of a sprite picture without its team color: `id` is the images.dat number shifted 16 bits up, plus the frame.
    pub const GAME_IMAGES: [(&str, u32); 5] = {
        use bwrapi_protocol::draw::game_image::*;
        [
            ("COMMAND_ICON", COMMAND_ICON),
            ("WIREFRAME", WIREFRAME),
            ("GROUP_WIREFRAME", GROUP_WIREFRAME),
            ("TRANSPORT_WIREFRAME", TRANSPORT_WIREFRAME),
            ("UNIT", UNIT),
        ]
    };
}
constants! {
    /// `BwrDrawList.resolution` values: the pixels the list's Screen, Mouse and map anchor coordinates and its lengths count.
    /// - `GAME`: The 480 rows of the game screen (`Viewport.screen_width` by `screen_height`), which the window stretches: BWAPI's shapes, drawn pixel for pixel as BWAPI draws them.
    /// - `RENDER`: The pixels the game renders the screen in (`Viewport.render_width` by `render_height`): every shape is drawn by the game's renderer at that resolution, in the list's order, each blended over what lies below it by its alpha; text in the game's fonts goes above the other shapes of every list (see `BwrShape`).
    pub const DRAW_RESOLUTIONS: [(&str, u32); 2] = {
        use bwrapi_protocol::draw::resolution::*;
        [("GAME", GAME), ("RENDER", RENDER)]
    };
}
constants! {
    /// `BwrDrawList.colors` values, what `BwrShape.color` holds.
    /// - `RGBA`: Color bytes R, G, B, A in memory order, the alpha not multiplied into the colors (straight alpha). A text starts in its shape's `color`, or in the game's default text color when `color` is 0; a color code in the text switches to that code's entry of `text_colors`, or to the color the game gives the code when the entry is 0.
    /// - `PALETTE`: The low byte is an index of the game's current palette, as BWAPI's colors are; text takes the game's own text colors and `text_colors` is ignored.
    pub const DRAW_COLORS: [(&str, u32); 2] = [("RGBA", 0), ("PALETTE", 1)];
}
constants! {
    /// `bwr_image_set`, `bwr_image_share`, `bwr_image_game` and `bwr_picture_read` flags, a bit each, OR them to give several.
    /// - `PREMULTIPLIED`: The color of each pixel is already multiplied by its alpha.
    /// - `NEAREST`: Drawn into a rectangle of another size, each pixel takes the nearest pixel of the image, for pixel art; without it the image is smoothed and shrinks without shimmer.
    /// - `TINT`: Only for the game's own pictures (`bwr_image_game`, `bwr_picture_read`), whose pixels the caller does not hold: the picture's brightness becomes how much of each pixel it covers, the brightest pixel of the picture fully, and its pixels white, so a sprite draws it wholly in its `color`, as bright as that color, where without the flag the color is multiplied into the picture's own gray.
    /// - `SD`: Only for the game's own pictures: the picture comes from the game's SD art (a command icon of 32 pixels at most) whether the game draws SD or HD; without it `bwr_image_game` takes the art the game draws in and `bwr_picture_read` the HD art.
    pub const IMAGE_FLAGS: [(&str, u32); 4] = {
        use bwrapi_protocol::draw::image_flag::*;
        [("PREMULTIPLIED", PREMULTIPLIED), ("NEAREST", NEAREST), ("TINT", TINT), ("SD", SD)]
    };
}
constants! {
    /// `bwr_image_state` values.
    /// - `NONE`: The session has set no image of the number.
    /// - `PENDING`: Set and not drawn yet: its texture is being made, the in-game DLL has not taken it from the session's process yet, or the game's device that opens a shared texture is not known yet. Sprites of it draw the image it replaces, or nothing.
    /// - `READY`: Sprites draw it.
    /// - `FAILED`: It cannot be drawn: the memory or the game's device could not make its texture, the device could not open the shared texture, the game's data could not give the picture of `bwr_image_game`, or the in-game DLL could not reach the pixels or the handle the session handed over. Sprites of it draw nothing.
    pub const IMAGE_STATES: [(&str, u32); 4] = {
        use bwrapi_protocol::draw::image_state::*;
        [("NONE", NONE), ("PENDING", PENDING), ("READY", READY), ("FAILED", FAILED)]
    };
}
constants! {
    /// `bwr_input_capture` flags, a bit each, OR them to give several.
    /// - `KEYBOARD`: Every key, character and IME event goes to the session's queue and not to the game.
    /// - `MOUSE`: Every mouse event goes to the queue and not to the game.
    /// - `WATCH`: The events the capture does not take go to the queue too, and on to the game.
    pub const INPUT_CAPTURE_FLAGS: [(&str, u32); 3] = {
        use bwrapi_protocol::overlay::capture::*;
        [("KEYBOARD", KEYBOARD), ("MOUSE", MOUSE), ("WATCH", WATCH)]
    };
}
constants! {
    /// `BwrShape.align` values: which point of each line of a text in a font lies at the shape's `x1`.
    /// - `LEFT`: The line's left end.
    /// - `CENTER`: The line's middle.
    /// - `RIGHT`: The line's right end.
    pub const TEXT_ALIGNS: [(&str, u8); 3] = {
        use bwrapi_protocol::draw::align::*;
        [("LEFT", LEFT), ("CENTER", CENTER), ("RIGHT", RIGHT)]
    };
}
constants! {
    /// `BwrShape.valign` values: which point of the lines of a text in a font lies at the shape's `y1`.
    /// - `TOP`: The top of the first line.
    /// - `MIDDLE`: The middle of all lines.
    /// - `BOTTOM`: The bottom of the last line.
    /// - `BASELINE`: The baseline of the first line.
    pub const TEXT_VALIGNS: [(&str, u8); 4] = {
        use bwrapi_protocol::draw::valign::*;
        [("TOP", TOP), ("MIDDLE", MIDDLE), ("BOTTOM", BOTTOM), ("BASELINE", BASELINE)]
    };
}
constants! {
    /// `BwrShape.ease` values: how a keyed shape's motion goes over its `duration`.
    /// - `LINEAR`: At one speed.
    /// - `IN`: Starts slowly and speeds up.
    /// - `OUT`: Starts fast and slows down to its end.
    /// - `IN_OUT`: Starts and ends slowly.
    /// - `SPRING`: Goes past its end by about a tenth and swings back to it.
    pub const EASES: [(&str, u8); 5] = {
        use bwrapi_protocol::draw::ease::*;
        [("LINEAR", LINEAR), ("IN", IN), ("OUT", OUT), ("IN_OUT", IN_OUT), ("SPRING", SPRING)]
    };
}
constants! {
    /// `BwrShape.wave` values: how a repeating shape goes from its rest to its far state in each `pulse_period`.
    /// - `SINE`: Smoothly there and back.
    /// - `TRIANGLE`: There and back at one speed.
    /// - `SQUARE`: At rest for the first half, in the far state for the second: a blink.
    /// - `SAW`: From its rest to the far state over the period, then back at once: a ripple.
    pub const WAVES: [(&str, u8); 4] = {
        use bwrapi_protocol::draw::wave::*;
        [("SINE", SINE), ("TRIANGLE", TRIANGLE), ("SQUARE", SQUARE), ("SAW", SAW)]
    };
}
constants! {
    /// `bwr_set_filter` kinds.
    /// - `NONE`: No filter; clears the session's filter.
    /// - `TINT`: A translucent color over the whole screen: `values` are red, green, blue and alpha, each 0 to 1, and the alpha is scaled by `strength` (all four 0 or missing is opaque black).
    /// - `SCANLINE`: Every second row of the window darkened, black at `strength` alpha.
    /// - `VIGNETTE`: The screen darkened toward its corners, black at up to `strength` alpha.
    pub const FILTER_KINDS: [(&str, u32); 4] = {
        use bwrapi_protocol::draw::filter_kind::*;
        [("NONE", 0), ("TINT", TINT), ("SCANLINE", SCANLINE), ("VIGNETTE", VIGNETTE)]
    };
}
pub(crate) use bwrapi_protocol::draw::FILTER_PARAMS;

constants! {
    /// Parts of the game's screen, a bit each, OR them to give several. `bwr_hide_ui` and `bwr_tint_ui` take them, and a `BWR_TARGET_PART` shape names one.
    /// - `WORLD`: The game's own world (terrain, units, sprites, fog); what is hidden shows black.
    /// - `HUD`: The game's own on-screen interface (console, minimap, command card, portrait, resource bar and its text). The world, the overlay and the cursor stay. The console's place stays dark unless `bwr_world_height` draws the world behind it.
    /// - `MINIMAP`: The minimap, its black ground and its buttons; its place shows what is under it, the console frame or, with
    ///   `bwr_world_height`, the world. The game still takes the clicks there as the minimap's.
    /// - `PORTRAIT`: The selected unit's portrait.
    /// - `UNIT_INFO`: The selected units' name, wireframe, hit points and counts in the console's middle.
    /// - `COMMAND_CARD`: The command buttons; the console art of their slots stays.
    /// - `MENU_BUTTON`: The console's menu button.
    /// - `RESOURCES`: The minerals, gas and supply at the top right.
    /// - `SCOREBOARD`: The list at the top left the game shows in some modes.
    /// - `CHAT_INPUT`: The line a player types a message into.
    /// - `CONSOLE_FRAME`: The console's own art, the frame around the minimap, the unit information, the portrait and
    ///   the command card, the background of the unit information and the boxes above it (the game time).
    /// - `CURSOR`: The game's cursor. A program that draws its own cursor in `BWR_COORDINATES_MOUSE` shapes keeps the
    ///   point the game clicks at: the mouse point of the same screen update.
    /// - `SHADOWS`: The shadows of units and buildings.
    /// - `SELECTION_CIRCLES`: The circles under selected units.
    /// - `HEALTH_BARS`: The bars under selected units.
    /// - `TEXT`: The game's own text on the screen (console, resources, menus).
    /// - `MINIMAP_TERRAIN`: The minimap's black ground, terrain, creep and the lines along the map's edges.
    /// - `MINIMAP_FOG`: The minimap's fog over what the player does not see.
    /// - `MINIMAP_UNITS`: The dots of units and buildings on the minimap, all in one picture the game redraws about once a
    ///   second: their color and size are the game's. A program that draws its own dots in `BWR_TARGET_MINIMAP` shapes
    ///   picks both.
    /// - `MINIMAP_ALERTS`: The pings and the flashes of units under attack on the minimap.
    /// - `MINIMAP_VIEW`: The outline of the part of the map the screen shows.
    ///
    /// The console dialogs (`MINIMAP` to `CHAT_INPUT`) are hidden as the game hides a dialog, by its visible flag, which
    /// is given back once no session hides it; opening and closing the game menu keeps them hidden, and a dialog the
    /// game makes again (a new match) is hidden again at the next screen update. A hidden dialog's place still takes
    /// the player's clicks: a click where the hidden menu button is opens the game menu.
    pub const PART_BITS: [(&str, u32); 21] = {
        use bwrapi_protocol::scene::*;
        [
            ("WORLD", WORLD),
            ("HUD", HUD),
            ("MINIMAP", MINIMAP),
            ("PORTRAIT", PORTRAIT),
            ("UNIT_INFO", UNIT_INFO),
            ("COMMAND_CARD", COMMAND_CARD),
            ("MENU_BUTTON", MENU_BUTTON),
            ("RESOURCES", RESOURCES),
            ("SCOREBOARD", SCOREBOARD),
            ("CHAT_INPUT", CHAT_INPUT),
            ("CONSOLE_FRAME", CONSOLE_FRAME),
            ("CURSOR", CURSOR),
            ("SHADOWS", SHADOWS),
            ("SELECTION_CIRCLES", SELECTION_CIRCLES),
            ("HEALTH_BARS", HEALTH_BARS),
            ("TEXT", TEXT),
            ("MINIMAP_TERRAIN", MINIMAP_TERRAIN),
            ("MINIMAP_FOG", MINIMAP_FOG),
            ("MINIMAP_UNITS", MINIMAP_UNITS),
            ("MINIMAP_ALERTS", MINIMAP_ALERTS),
            ("MINIMAP_VIEW", MINIMAP_VIEW),
        ]
    };
}

abi_struct! {
    /// One shape of [`BwrDrawList`]: BWAPI's shape, with its corners, radii and
    /// third triangle corner in `x1`..`extra2` as BWAPI keeps them, its color, and
    /// for text the size and the UTF-8 bytes `data_offset .. data_offset +
    /// data_len` of the list's text. Shapes are drawn as BWAPI draws them, pixel
    /// for pixel on the game screen; text characters up to U+00FF use the game's
    /// bitmap fonts and the others the game's TrueType font, which draws all of
    /// them while the bitmap fonts cannot be read. An image shape
    /// copies the bytes `data_offset .. data_offset + data_len` of the list's
    /// `pixels`, `extra1` by `extra2` pixels of 4 bytes R, G, B, A in memory
    /// order, top row first (`data_len` is `extra1 * extra2 * 4`), into the
    /// rectangle from (`x1`, `y1`) up to but not including (`x2`, `y2`): a
    /// rectangle of another size takes the nearest source pixel of each of its
    /// pixels, a pixel with alpha 0 is skipped and every other pixel replaces the
    /// screen pixel as it is, and a rectangle of no width or height draws
    /// nothing; a pixel with an alpha between lies over the pixels the list
    /// drew before it. A sprite draws an image of `bwr_image_set` or
    /// `bwr_image_share` with the game's renderer, smoothed when its rectangle
    /// is of another size, above the shapes drawn pixel for pixel and below the
    /// characters in the TrueType font.
    ///
    /// In a list of `BWR_RESOLUTION_RENDER` the game's renderer draws every
    /// shape at the resolution the game renders in, in the list's order, each
    /// blended over what lies below it by the alpha of its color or pixels:
    /// boxes with corners rounded by `radius`, triangles, circles, ellipses,
    /// dots and lines with smoothed edges, edges faded over `feather` pixels,
    /// outlines and lines `stroke` pixels wide, and images and sprites
    /// smoothed, a shrunk one without shimmer. The columns from `slice` on
    /// shape them further: a fill or outline that fades from `color` to
    /// `color2`, a dashed line or outline, a circle or ellipse cut to an arc
    /// or a pie slice, a box, image or sprite turned by `rotation`, and an
    /// image or sprite stretched by its middle only. Text in the game's fonts
    /// (`font` 0) is drawn in the game's TrueType font for every character,
    /// above every other shape of every list, whatever its place in its list;
    /// `BWR_SHAPE_CLIP` and `BWR_SHAPE_OPACITY` before it in its list still
    /// cut and fade it. A game whose Direct3D 11 device cannot be used draws
    /// the same shapes from rectangles of the game's renderer: without rounded
    /// corners, faded or smoothed edges, dashes or round arc ends, and with
    /// each color fade blended between the corners of its rectangles.
    ///
    /// A text shape whose `font` is a font of `bwr_font_set` is drawn in that
    /// font of Windows by the game's renderer, in a list of either resolution,
    /// in its list's order like the other shapes the renderer draws: a later
    /// shape covers it, `CLIP` and `OPACITY` act on it, and `rotation` turns it
    /// around (`x1`, `y1`). Its glyphs are rasterized at the size they take on
    /// the screen, sharp at any resolution (a glyph above 256 pixels from a
    /// smaller bitmap whose edge stays sharp); a character the font lacks is drawn
    /// in an installed font that has it, and the color codes switch its color
    /// as in the game's text (its first color is that of a text in the game's
    /// fonts). Newlines start a line, a tab is four spaces wide, and the codes
    /// that align the game's text are left out: the columns from `font` on
    /// give it an outline, a shadow, its alignment around (`x1`, `y1`), the
    /// width its lines wrap at, the room between its lines and characters and
    /// the most lines it shows. A game whose Direct3D 11 device cannot be used
    /// draws the same glyphs from textures of the game's renderer. A font the
    /// session has not set draws nothing. Glyphs seen for the first time are
    /// rasterized beside the game's thread: a text shows, whole, from the screen
    /// update after they are ready, a few milliseconds as a rule. Characters are
    /// laid out one by one, each with its own glyph, kerned by the font's
    /// kerning pairs: there are no ligatures, joined or combined characters,
    /// right-to-left lines or reordered scripts.
    ///
    /// A list of `BWR_RESOLUTION_GAME` draws its shapes as BWAPI does and
    /// ignores the columns after `data_len` but for its sprites and its text in
    /// fonts, which take them as in a `RENDER` list; `CLIP` and `OPACITY` act
    /// on those only. Its other shapes take the motion columns (`key` to
    /// `spin`) in whole pixels of the game screen, without turning.
    ///
    /// The columns from `anchor_x` on that a shape does not read are 0: the
    /// columns of other kinds (`image` and `source_*` but in a sprite, `font`
    /// but in a text), the columns of a text in a font while `font` is 0,
    /// `anchor_*` but in `BWR_COORDINATES_MAP_ANCHOR`, the columns of a
    /// target the shape is not placed on, and `duration` to `enter_y` without
    /// a `key`. `bwr_draw` refuses a shape with another value there, as a
    /// later minor version may give such a column a meaning. A column a
    /// `BWR_RESOLUTION_GAME` list passes over (see above) is not held to 0, as
    /// the same shape reads it once it is placed or drawn on another layer.
    ///
    /// Lengths count the list's pixels. `radius`, the radii and `slice` grow
    /// with the map's zoom for `BWR_COORDINATES_MAP` as the coordinates do;
    /// `stroke`, `feather`, `dash`, `gap`, a font's size and the lengths of
    /// text in a font keep their size on the screen.
    /// Angles are degrees, clockwise on the screen.
    ///
    /// A shape with a `target` is placed on it instead of in its `coordinates`, which are not read: a unit or
    /// building, a part of the game's console, a control of a menu screen, the minimap's map or the whole screen. The
    /// in-game DLL works out the target's rectangle at every screen update, so the shape follows it without a new list.
    /// The shape's first point (`x1`, `y1`, a circle's center, a text's place) is measured in the list's pixels from
    /// the point `target_x`, `target_y` of the rectangle (shares of its width and height from its top left: 0.5, 0.5
    /// its middle, 0.5, 1 its bottom middle, and below 0 or above 1 outside it). Its other points (`x2`, `y2`, a
    /// triangle's third corner) are measured from that point moved `span_x`, `span_y` of the rectangle further, and a
    /// circle's or ellipse's radii grow by that much: a bar from (0, 1) with a span of (1, 0) is as wide as the unit, a
    /// sprite from (0, 0) with a span of (1, 1) covers the minimap. Lengths keep their size on the screen. A shape on a
    /// target that does not show is not drawn: a unit that died, is carried, is inside a building or is out of the
    /// player's sight (a replay or an observer sees every unit), a console part or control whose screen is not open.
    /// A unit wholly off the screen is not drawn either, unless `target_edge` keeps it at the screen's edge. A
    /// placed shape, and a shape of another `layer`, of a `BWR_RESOLUTION_GAME` list is drawn by the game's renderer
    /// as the shapes of a `RENDER` list are, in the list's pixels.
    ///
    /// `layer` puts a shape among the game's own drawing: over the console (the default), over the terrain and under
    /// every unit, over every unit, over the world and under the console, over the cursor, or just under or just over
    /// the unit it is placed on. Shapes on the world (`TERRAIN`, `SPRITES`, `UNDER_UNIT`, `OVER_UNIT`) are drawn on the
    /// game's world before its fog of war and its console go over it, so the fog darkens them and the console covers
    /// them. The game draws its ground and air units in one layer in one order, so no layer lies between the two; and
    /// it draws the console's contents and the game menu in one layer, so none lies between those.
    ///
    /// A shape with a `key` moves: the in-game DLL draws every screen update between the lists a session sends, so a
    /// program sends where its shapes go and need not send a list at every update. When a list holds a key the
    /// session's last list held, the shape goes from where it shows at that update to where the new list puts it over
    /// `duration` milliseconds, after `delay`, as `ease` says: its points and lengths, `anchor_x`, `anchor_y`,
    /// `slice`, `dash`, `gap`, the outline and shadow of text, `source_*`, the angles, `target_x`, `target_y`,
    /// `span_x`, `span_y`, the `backdrop_*` columns and its colors (as alpha-weighted RGBA; the indices of a `PALETTE`
    /// list change at once). `rotation`, `angle` and `arc_start` turn the short way round; `arc_sweep` goes from its
    /// number to the new one. Its other columns take their new values at once, and a list that puts a key where it goes
    /// already leaves its motion as it is, so a list sent again at every update costs no motion. A key whose shape has another kind,
    /// `coordinates`, target, image, font or text comes in anew while the shape it had goes away: a text that changes
    /// fades over the old one. A key the last list did not hold comes in from the `enter_*` columns (moved, sized
    /// around its middle and with its alpha multiplied by `enter_alpha`), and a key the new list leaves out goes away to
    /// them, drawn where it stood among the shapes until it is gone; a key that comes back while it goes away comes back
    /// from where it shows, and a key goes away as one shape however often it came and went. An `OPACITY` shape's motion acts on the shapes
    /// after it: they fade and move with it, and when its key goes away the shapes after it that the new list leaves
    /// out (every shape without a key among them) go with it, so a panel comes and goes whole with a key on its
    /// `OPACITY` shape only. A new list that comes while shapes move takes them on from where they show. Text in a
    /// font, its color and its place move; its size does not. The `pulse_*` columns, `wave` and `spin` repeat over
    /// whatever the shape is doing, counted from when its key came in or, without a key, from the session's first
    /// list. The motion runs on the screen's clock, while the game is paused too. Keys are the session's own; a key
    /// that a list holds twice moves its first shape only. A shape at rest costs nothing more than one without a key.
    ///
    /// A box, circle or ellipse with a `backdrop_blur` is glass: the game's screen under it, blurred, is drawn under
    /// its color, which tints it (a `color` of low alpha leaves the blur clear). The screen under glass is the game's
    /// world as this screen update shows it, its units and fog of war included, taken when the game has drawn it and
    /// before it draws its console, its menus and the lists' shapes: glass over the console or a menu blurs the world
    /// behind them, not them, and no shape of any list is in it. Glass on the world (`TERRAIN`, `SPRITES`, `UNDER_UNIT`,
    /// `OVER_UNIT`) draws its color alone: the game is drawing the world there still. Glass needs `BWR_CAP_COMPOSER`
    /// and draws its color alone without it, and while the game does not draw it (a minimized window) the composer
    /// draws its color alone after a few screen updates and waits for it again a while later.
    ///
    /// An element of `BwrDrawList.shapes`, whose `shape_size` is its size.
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct BwrShape {
        /// `BWR_SHAPE_*`.
        #[csharp = "BwrShapeKind"]
        pub kind: u8,
        /// `BWR_COORDINATES_*`.
        #[csharp = "BwrShapeCoordinates"]
        pub coordinates: u8,
        /// 1 fills a box, triangle, circle or ellipse; 0 draws its outline. 0 or 1.
        pub solid: u8,
        /// Text size, 0 small .. 3 huge.
        pub text_size: u8,
        /// First corner, center or position x.
        pub x1: i32,
        /// First corner, center or position y.
        pub y1: i32,
        /// Second corner x of a box, triangle or line.
        pub x2: i32,
        /// Second corner y of a box, triangle or line.
        pub y2: i32,
        /// Third triangle corner x, or the x radius of a circle or ellipse.
        pub extra1: i32,
        /// Third triangle corner y, or the y radius of an ellipse.
        pub extra2: i32,
        /// Color, as the list's `colors` says.
        pub color: u32,
        /// First byte of a text shape's UTF-8 in the list's `text`, or of an image shape's pixels in the list's `pixels`.
        pub data_offset: u32,
        /// Bytes of a text shape's UTF-8, or of an image shape's pixels.
        pub data_len: u32,
        /// `BWR_COORDINATES_MAP_ANCHOR`: the map pixel x the shape's coordinates are measured from.
        pub anchor_x: i32,
        /// `BWR_COORDINATES_MAP_ANCHOR`: the map pixel y.
        pub anchor_y: i32,
        /// The image a sprite draws, a number of `bwr_image_set` (1 on); a sprite of 0, or of an image the session has not set, draws nothing.
        pub image: u32,
        /// Left edge of the part of the image a sprite draws, in the image's pixels.
        pub source_x: i32,
        /// Top edge of that part.
        pub source_y: i32,
        /// Width of that part; with a `source_height` of 0 too, the sprite draws the whole image.
        pub source_width: i32,
        /// Height of that part.
        pub source_height: i32,
        /// Image or sprite: the band along each edge of the image (or its `source_*` part), in the image's pixels, that keeps its size while the middle stretches to fill the rectangle: a frame or a speech bubble. The band is drawn one list pixel to an image pixel, and shrinks with a rectangle less than twice its width. 0 stretches the whole image.
        pub slice: i32,
        /// Box, image or sprite: the angle the rectangle is turned by around its middle, in degrees clockwise; 0 is upright.
        pub rotation: f32,
        /// The width of a line and of the outline of a box, triangle, circle or ellipse, in pixels inside the edge; 0 is 1.
        pub stroke: i32,
        /// The radius of a box's rounded corners, in pixels as a circle's radius is; 0 keeps them square.
        pub radius: i32,
        /// The width in pixels over which the edge of a box, circle or ellipse fades out, as for a shadow; 0 smooths the edge over one pixel.
        pub feather: i32,
        /// Box, triangle, circle, ellipse or line: the color the fill or outline fades to, as the list's `colors` says, from `color` on the side `angle` points away from; 0 draws in `color` alone (for a fade to transparent take `color` with alpha 0, which is not 0).
        pub color2: u32,
        /// The direction `color` fades to `color2` along, over the whole shape: 0 from left to right, 90 from top to bottom; it turns with the shape's `rotation`.
        pub angle: f32,
        /// Line or outline: the length of each dash, in pixels along it; 0 draws it whole. The dashes are spread evenly: around a closed outline the pattern fits a whole number of times, and a line or arc starts and ends on a dash.
        pub dash: i32,
        /// The length between two dashes, in pixels; 0 with a `dash` above 0 is as long as `dash`.
        pub gap: i32,
        /// Circle or ellipse with an `arc_sweep`: where the arc starts, in degrees clockwise from the top; an ellipse measures it on the circle it is stretched from.
        pub arc_start: f32,
        /// Circle or ellipse: how far the arc reaches from `arc_start`, in degrees clockwise (counterclockwise below 0). A filled one is a pie slice, an outline an arc with round ends. 0, 360 and beyond draw the whole shape.
        pub arc_sweep: f32,
        /// Text: the font of `bwr_font_set` the text is drawn in; 0 draws it in the game's fonts of `text_size`, which take none of the columns after this one.
        pub font: u32,
        /// Text in a font: the width of the outline around each glyph, in pixels outside its edge; 0 draws none. An outline or shadow that reaches beyond 30 pixels of a glyph's bitmap (rasterized at its size, at most 256 pixels high) is drawn around a smaller bitmap of the glyph, magnified, so its shape follows the glyph less closely; one that would need a bitmap of the glyph below 4 pixels high is cut to what that bitmap holds.
        pub outline: i32,
        /// Text in a font: the outline's color, as the list's `colors` says.
        pub outline_color: u32,
        /// Text in a font: how far right of the text its shadow lies, in pixels.
        pub shadow_x: i32,
        /// Text in a font: how far below the text its shadow lies, in pixels.
        pub shadow_y: i32,
        /// Text in a font: the width in pixels over which the shadow's edge fades out, as `feather` fades a box; 0 keeps it sharp.
        pub shadow_blur: i32,
        /// Text in a font: the shadow's color, as the list's `colors` says; 0 draws no shadow. The shadow has the shape of the text with its outline, below both.
        pub shadow_color: u32,
        /// Text in a font: the width its lines wrap at, in pixels. A line breaks after a space or a hyphen, before or after an ideograph or kana, and between the characters of a word wider than it; 0 breaks lines at newlines only.
        pub wrap_width: i32,
        /// Text in a font: the pixels added between two lines; below 0 takes some away.
        pub line_gap: i32,
        /// Text in a font: the pixels added after each character; below 0 takes some away.
        pub letter_gap: i32,
        /// Text in a font: `BWR_ALIGN_*`, which point of each line lies at `x1`.
        #[csharp = "BwrTextAlign"]
        pub align: u8,
        /// Text in a font: `BWR_VALIGN_*`, which point of the lines lies at `y1`.
        #[csharp = "BwrTextVAlign"]
        pub valign: u8,
        /// Text in a font: the most lines drawn; a text with more ends its last line in an ellipsis (U+2026), cut to fit `wrap_width`. 0 draws all of them.
        pub max_lines: u16,
        /// `BWR_TARGET_*`: what the shape is placed on; `NONE` places it in its `coordinates`.
        #[csharp = "BwrShapeTarget"]
        pub target: u8,
        /// `BWR_TARGET_BOX_*`: the rectangle of a unit the shape is placed on.
        #[csharp = "BwrTargetBox"]
        pub target_box: u8,
        /// `BWR_LAYER_*`: where among the game's own drawing the shape is drawn.
        #[csharp = "BwrDrawLayer"]
        pub layer: u8,
        /// `BWR_TARGET_EDGE_*` bits: a shape on a target off the screen kept at its edge.
        #[csharp = "BwrTargetEdge"]
        pub target_edge: u8,
        /// The target: a unit's id (`BwrUnits.id`), one `BWR_PART_*` bit of a part, or a control's id (0 for its screen itself).
        pub target_id: u64,
        /// The point of the target's rectangle the shape starts at, a share of its width from its left; on `MINIMAP` a map pixel x.
        pub target_x: f32,
        /// The share of the rectangle's height from its top; on `MINIMAP` a map pixel y.
        pub target_y: f32,
        /// How much further than (`target_x`, `target_y`) the shape's other points start, a share of the rectangle's width; on `MINIMAP` in map pixels.
        pub span_x: f32,
        /// How much further down, a share of the rectangle's height; on `MINIMAP` in map pixels.
        pub span_y: f32,
        /// `CONTROL`: the first byte of the name of the control's screen (as `bwr_menu_read` names it, any case) in the list's `text`.
        pub target_name_offset: u32,
        /// `CONTROL`: the bytes of that name.
        pub target_name_len: u32,
        /// The shape's number among the shapes of its session's lists, which carries its motion from one list to the next; 0 has none: the shape shows as its list puts it.
        pub key: u32,
        /// Milliseconds a keyed shape takes to move from where it shows to where a new list puts it, to come in and to go away; 0 moves at once.
        pub duration: u16,
        /// Milliseconds before that motion starts.
        pub delay: u16,
        /// `BWR_EASE_*`: how the motion speeds up and slows down.
        #[csharp = "BwrEase"]
        pub ease: u8,
        /// The alpha a keyed shape comes in from and goes away to, multiplying its own: 0 fades it in and out, 255 shows it at once.
        pub enter_alpha: u8,
        /// The size a keyed shape comes in from and goes away to, in percent more than its own around its middle: -100 grows it from a point. -100 or more.
        pub enter_scale: i8,
        /// `BWR_WAVE_*`: how a repeating shape goes to its far state and back in each `pulse_period`.
        #[csharp = "BwrWave"]
        pub wave: u8,
        /// How far right of its place a keyed shape comes in from and goes away to, in pixels.
        pub enter_x: i16,
        /// How far below its place it comes in from and goes away to.
        pub enter_y: i16,
        /// Milliseconds of one repeat of the shape's far state; 0 does not repeat.
        pub pulse_period: u16,
        /// Milliseconds into the first repeat the shape starts at: shapes of one period and other phases take turns.
        pub pulse_phase: u16,
        /// Repeats before the shape rests; 0 repeats while it shows.
        pub pulse_count: u16,
        /// How far right the far state lies, in pixels.
        pub pulse_x: i16,
        /// How far below the far state lies.
        pub pulse_y: i16,
        /// The far state's size, in percent more than the shape's around its middle. -100 or more.
        pub pulse_scale: i8,
        /// How much of its alpha the shape loses in the far state: 255 blinks it out.
        pub pulse_fade: u8,
        /// The color the shape takes in the far state, as the list's `colors` says; 0 keeps its colors.
        pub pulse_color: u32,
        /// Degrees a second the shape turns clockwise while it shows: a box, image, sprite or text around its middle or its point, a circle's or ellipse's arc around its center.
        pub spin: f32,
        /// Box, circle or ellipse: the game's screen under the shape, blurred over about this many pixels, is drawn under its color, which tints it; 0 draws none.
        pub backdrop_blur: u16,
        /// How much the blurred screen is darkened: 255 to black.
        pub backdrop_darken: u8,
        /// How much the blurred screen loses its colors: 255 to gray.
        pub backdrop_desaturate: u8,
    }
}

abi_struct! {
    /// The shapes [`bwr_draw`] draws, in drawing order, their text, what their
    /// colors hold, and for RGBA colors the color of each text color code
    /// (BWAPI's Text codes).
    #[repr(C)]
    pub struct BwrDrawList {
        /// The caller's `sizeof(BwrDrawList)` (see `bwr_abi_version`).
        pub size: u32,
        /// Shapes at `shapes`.
        pub count: u32,
        /// The shapes, in drawing order, `shape_size` bytes apart.
        pub shapes: *const BwrShape,
        /// UTF-8 bytes the text shapes point into; need not be NUL-terminated.
        #[abi(text)]
        pub text: *const u8,
        /// RGBA pixel bytes the image shapes point into, whatever `colors` is.
        pub pixels: *const u8,
        /// The caller's `sizeof(BwrShape)` (see `bwr_abi_version`).
        pub shape_size: u32,
        /// Bytes at `text`.
        pub text_bytes: u32,
        /// Bytes at `pixels`.
        pub pixel_bytes: u32,
        /// `BWR_COLORS_*`.
        #[csharp = "BwrDrawColors"]
        pub colors: u32,
        /// RGBA colors: the RGBA of each text color code, 0 for the color the
        /// game gives the code; the glyph pixels of a bitmap font are shaded
        /// from it as the game shades its white text.
        pub text_colors: [u32; 32],
        /// `BWR_RESOLUTION_*`.
        #[csharp = "BwrDrawResolution"]
        pub resolution: u32,
        /// 0.
        pub reserved: u32,
    }
}

export! {
    /// Draws `list` into the game screen on `session`: every screen update the game draws until the session's next call
    /// shows the list, above the game screen and its console and below the cursor. The list is copied before the call
    /// returns; `NULL` or an empty list draws nothing.
    ///
    /// A `bwr_open` session of another process hands its list whole to the game's in-game DLL in shared memory: a thread
    /// of the DLL takes it as it comes, reads it as this call reads it, and draws it with the lists of the game's own
    /// sessions by the same rules, so a screen update shows the earlier list or the new one, never a part. That session's
    /// list, images, fonts, hidden parts, filter and input capture end when it closes or its process ends.
    ///
    /// A session's list replaces only its own earlier list: the lists of the other sessions (the BWAPI server's among
    /// them) are drawn too, and closing the session ends its list. All lists are drawn in three layers,
    /// each holding the lists in the order the sessions first drew: at the bottom the shapes of `BWR_RESOLUTION_GAME`
    /// lists drawn pixel for pixel, with their text in the bitmap fonts; above them the sprites and the text in fonts of
    /// `bwr_font_set` of every list and the shapes of `BWR_RESOLUTION_RENDER` lists; at the top the text in the game's
    /// TrueType font of every list. The shapes stay
    /// until the session's next call, over the menus and after the match too. A game whose screen updates are off
    /// (`BWR_COMMAND_SET_GUI` with `x` 0) draws nothing until they are on again.
    ///
    /// Fails with `BWR_INVALID`, naming the shape and its column, when `shapes` is NULL with a `count` above 0, a shape's
    /// `kind` is not a `BWR_SHAPE_*` value, its `coordinates` not a `BWR_COORDINATES_*` value (but for an `OPACITY`
    /// shape, which has no place), its `solid` above 1, its `text_size` above 3, its `align`, `valign`, `ease` or
    /// `wave` not a `BWR_ALIGN_*`, `BWR_VALIGN_*`, `BWR_EASE_*` or `BWR_WAVE_*` value, its `enter_scale` or
    /// `pulse_scale` below -100, an angle of it or its `spin` not a finite number, or a column it does not read not 0
    /// (see `BwrShape`), a
    /// text shape names bytes outside the text, an image shape names bytes outside the pixels or has an `extra1` or
    /// `extra2` of 0 or less or a `data_len` other than `extra1 * extra2 * 4`, `colors` is not a `BWR_COLORS_*` value,
    /// `resolution` is not a `BWR_RESOLUTION_*` value, `reserved` is not 0 or `shape_size` is below the `BwrShape` of
    /// ABI 1.0; with `BWR_FAILED`, keeping the session's earlier list, when the memory cannot hold a copy of the list's
    /// pixels; with `BWR_NO_DLL` for a `bwr_open` session on a game that runs no in-game DLL; with `BWR_BUSY` when every
    /// place for the sessions of other processes (16) is held; and with `BWR_UNSUPPORTED` for a `bwr_open_self` session
    /// in a process that runs no frame hook.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `list` is NULL or holds
    /// `count` shapes, `text_bytes` bytes of text and `pixel_bytes` bytes of
    /// pixels.
    pub unsafe extern "C" fn bwr_draw(session: *mut BwrSession, list: *const BwrDrawList) -> BwrStatus {
        guarded(session, |session| match checked_list(list) {
            Ok(checked) => platform::draw(session, list, &checked),
            Err(reason) => invalid(session, &reason),
        })
    }
}

/// A list `bwr_draw` takes: its shapes as this DLL's own, and the bytes they point into. Other systems draw none.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct CheckedList<'a> {
    pub(crate) shapes: std::borrow::Cow<'a, [BwrShape]>,
    pub(crate) text: &'a [u8],
    pub(crate) pixels: &'a [u8],
    pub(crate) colors: u32,
    pub(crate) resolution: u32,
    pub(crate) text_colors: [u32; 32],
}

/// The list at `list` as `bwr_draw` takes it, or why it refuses it; the in-game DLL reads the lists of other processes
/// with it too.
///
/// # Safety
/// `list` is NULL or holds `count` shapes, `text_bytes` bytes of text and `pixel_bytes` bytes of pixels, alive for `'a`.
pub(crate) unsafe fn checked_list<'a>(list: *const BwrDrawList) -> Result<CheckedList<'a>, String> {
    let list = if list.is_null() { None } else { Some(read_sized(list)) };
    match list {
        None => Ok(CheckedList { shapes: std::borrow::Cow::Borrowed(&[]), text: &[], pixels: &[], colors: 0, resolution: 0, text_colors: [0; 32] }),
        Some(None) => Err("BwrDrawList.size is below the BwrDrawList of ABI 1.0".to_owned()),
        Some(Some(list)) if !DRAW_COLORS.entries.iter().any(|(_, value)| *value == list.colors) => {
            Err("BwrDrawList.colors is not a BWR_COLORS_* value".to_owned())
        }
        Some(Some(list)) if !DRAW_RESOLUTIONS.entries.iter().any(|(_, value)| *value == list.resolution) => {
            Err("BwrDrawList.resolution is not a BWR_RESOLUTION_* value".to_owned())
        }
        Some(Some(list)) if list.reserved != 0 => Err("BwrDrawList.reserved is not 0".to_owned()),
        Some(Some(list)) if list.shapes.is_null() && list.count != 0 => Err("BwrDrawList.shapes is NULL with a count above 0".to_owned()),
        Some(Some(list)) => {
            let Some(shapes) = elements::<BwrShape>(list.shapes.cast(), list.count, list.shape_size) else {
                return Err("BwrDrawList.shape_size is below the BwrShape of ABI 1.0: set it to sizeof(BwrShape)".to_owned());
            };
            if let Some(reason) = shapes.iter().enumerate().find_map(|(index, shape)| refused_shape(index, shape)) {
                return Err(reason);
            }
            let (text, pixels) = (slice(list.text, list.text_bytes as usize), slice(list.pixels, list.pixel_bytes as usize));
            if let Some(reason) = refused_name(&shapes, text) {
                return Err(reason);
            }
            Ok(CheckedList { shapes, text, pixels, colors: list.colors, resolution: list.resolution, text_colors: list.text_colors })
        }
    }
}

export! {
    /// Sets image `image` of `session` to the `width` by `height` pixels at
    /// `pixels`: 4 bytes R, G, B, A in memory order for each pixel, top row first, the alpha not multiplied into the
    /// colors unless `flags` has `BWR_IMAGE_FLAG_PREMULTIPLIED`. `flags` are the `BWR_IMAGE_FLAG_*` bits. The sprites of the
    /// session's lists (`BWR_SHAPE_SPRITE`) draw it once it is ready, a few milliseconds after the call as a rule, and
    /// draw it clean however far they shrink it. The pixels are copied before the call returns. Setting a number again
    /// replaces the image, in the sprites already drawn too, which draw the image it replaces until the new one is ready;
    /// a NULL `pixels` removes it, and closing the session removes all of its images. Every session has its own numbers,
    /// which `bwr_image_share` shares. An image the memory or the game's device cannot make ready draws nothing;
    /// `bwr_image_state` tells when it is ready or failed. A `bwr_open` session of another process copies the pixels
    /// once into shared memory, which the in-game DLL draws from as they lie, and keeps no copy of its own.
    ///
    /// Image numbers start at 1: 0 names no image, as a sprite's `image` 0 draws nothing.
    ///
    /// Fails with `BWR_INVALID` when `image` is 0, `flags` has a bit no `BWR_IMAGE_FLAG_*` sets or `BWR_IMAGE_FLAG_TINT` or `SD`, or `pixels` is not NULL and
    /// `width` or `height` is 0 or above 16384; with `BWR_FAILED`, keeping the image the number had, when the memory
    /// cannot hold a copy of the pixels or the session already holds 4096 other images; and as `bwr_draw` does when the
    /// game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `pixels` is NULL or holds `width * height * 4` bytes.
    pub unsafe extern "C" fn bwr_image_set(
        session: *mut BwrSession,
        image: u32,
        width: u32,
        height: u32,
        pixels: *const u8,
        #[csharp = "BwrImageFlags flags"] flags: u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if image == 0 {
                return invalid(session, IMAGE_ZERO);
            }
            if flags & !IMAGE_FLAG_BITS != 0 {
                return invalid(session, "flags has a bit no BWR_IMAGE_FLAG_ sets, or TINT or SD, which only the game's own pictures take");
            }
            if pixels.is_null() {
                return platform::image_set(session, image, 0, 0, None, flags);
            }
            if !(1..=IMAGE_SIDE_LIMIT).contains(&width) || !(1..=IMAGE_SIDE_LIMIT).contains(&height) {
                return invalid(session, "width and height are 1 to 16384");
            }
            let (width, height) = (width as usize, height as usize);
            platform::image_set(session, image, width, height, Some(slice(pixels, width * height * 4)), flags)
        })
    }
}

export! {
    /// Makes image `image` of `session` the Direct3D 11 texture a process
    /// shares by `handle`, in place of what `bwr_image_set` gave that number. The sprites of the session's lists
    /// (`BWR_SHAPE_SPRITE`) then draw what the texture holds at each screen update, with no copy: what the other process
    /// draws into it shows from the next screen update on. The texture's colors are taken as R, G, B, A, the alpha not
    /// multiplied into them unless `flags` has `BWR_IMAGE_FLAG_PREMULTIPLIED`; `flags` are the `BWR_IMAGE_FLAG_*` bits. Nothing
    /// waits for the other process: a screen update may show a scene it is still drawing. `handle` is an NT handle of
    /// `IDXGIResource1::CreateSharedHandle` (a texture made with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`) valid in the
    /// calling process; the handles of `IDXGIResource::GetSharedHandle` are not taken. The session keeps the texture
    /// until it sets the number again, removes it with `bwr_image_set` and a NULL `pixels`, or closes, or until the game
    /// makes its renderer anew.
    ///
    /// The game's Direct3D 11 device is taken at the game's next screen update after the first call that needs it: this
    /// call, `bwr_image_set` with pixels, or `bwr_draw` with a sprite or a `BWR_RESOLUTION_RENDER` list. On a
    /// `bwr_open_self` session a call made before that update fails with `BWR_FAILED`, and a call after it finds the
    /// device.
    ///
    /// A `bwr_open` session of another process hands the handle to the in-game DLL and returns: the DLL opens the texture
    /// as soon as it knows the game's device, and `bwr_image_state` tells whether it could. The handle goes over as the
    /// DLL's own copy, which the DLL takes from this process (the game needs the right to duplicate this process's
    /// handles); the caller may close its handle once the call returned.
    ///
    /// Fails with `BWR_INVALID` when `image` is 0, `handle` is NULL or not a handle of this process, or `flags` has a bit
    /// no `BWR_IMAGE_FLAG_*` sets or `BWR_IMAGE_FLAG_TINT` or `SD`; with `BWR_FAILED` when the session already holds 4096 other images; on a `bwr_open_self`
    /// session with `BWR_FAILED` while the game's device is not known yet, as above, and when the device cannot open a
    /// texture by `handle` (the message tells these apart), and with `BWR_UNSUPPORTED` when this process runs no frame
    /// hook and when the game renders without Direct3D 11 or its device cannot draw the texture; and on a `bwr_open`
    /// session as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_image_share(session: *mut BwrSession, image: u32, handle: *mut c_void, #[csharp = "BwrImageFlags flags"] flags: u32) -> BwrStatus {
        guarded(session, |session| {
            if image == 0 {
                return invalid(session, IMAGE_ZERO);
            }
            if handle.is_null() {
                return invalid(session, "handle is NULL");
            }
            if flags & !IMAGE_FLAG_BITS != 0 {
                return invalid(session, "flags has a bit no BWR_IMAGE_FLAG_ sets, or TINT or SD, which only the game's own pictures take");
            }
            platform::image_share(session, image, handle, flags)
        })
    }
}

export! {
    /// Writes to `*out_state` how image `image` of `session` stands (`BWR_IMAGE_STATE_*`): set or not, its texture
    /// being made, ready, or failed. An image of `bwr_image_set` is made into a texture on a worker thread a few
    /// milliseconds after the call; a texture of `bwr_image_share` that a `bwr_open` session handed over waits for the
    /// in-game DLL to open it. While the game's Direct3D 11 device is not used the images are drawn as they are, so an
    /// image is ready at once.
    ///
    /// Fails with `BWR_INVALID` for an `image` of 0 or a NULL `out_state`, and as `bwr_draw` does when the game cannot
    /// be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_state` is valid for one write.
    pub unsafe extern "C" fn bwr_image_state(session: *mut BwrSession, image: u32, #[csharp = "out BwrImageState state"] out_state: *mut u32) -> BwrStatus {
        guarded(session, |session| {
            if out_state.is_null() {
                return invalid(session, "out_state is NULL");
            }
            *out_state = named!(IMAGE_STATES, "NONE");
            if image == 0 {
                return invalid(session, IMAGE_ZERO);
            }
            match platform::image_state(session, image) {
                Ok(state) => {
                    *out_state = state;
                    BwrStatus::Ok
                }
                Err(status) => status,
            }
        })
    }
}

export! {
    /// Waits up to `timeout_ms` milliseconds for the game to draw a screen update this call has not yet returned for,
    /// and writes the game's count of screen updates to `*out_count`. The first call on a session waits for the next
    /// update. A `bwr_open` session of another process, which no render callback reaches, draws in step with the
    /// screen this way: it waits, then draws its list for the next update. The game does not wait for the session, and
    /// updates that come while it does not wait are counted, not queued.
    ///
    /// Fails with `BWR_TIMEOUT` when no update came in the time, with `BWR_INVALID` for a NULL `out_count` and on the
    /// game thread (which draws the updates), and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_count` is valid for one write.
    pub unsafe extern "C" fn bwr_render_wait(session: *mut BwrSession, timeout_ms: u32, out_count: *mut u64) -> BwrStatus {
        guarded(session, |session| {
            if out_count.is_null() {
                return invalid(session, "out_count is NULL");
            }
            *out_count = 0;
            match platform::render_wait(session, std::time::Duration::from_millis(u64::from(timeout_ms))) {
                Ok(count) => {
                    *out_count = count;
                    BwrStatus::Ok
                }
                Err(status) => status,
            }
        })
    }
}

const IMAGE_FLAG_BITS: u32 = named!(IMAGE_FLAGS, "PREMULTIPLIED") | named!(IMAGE_FLAGS, "NEAREST");
const PICTURE_FLAG_BITS: u32 = named!(IMAGE_FLAGS, "TINT") | named!(IMAGE_FLAGS, "SD");
const GAME_IMAGE_FLAG_BITS: u32 = IMAGE_FLAG_BITS | PICTURE_FLAG_BITS;
const IMAGE_ZERO: &str = "image 0 names no image: number the images from 1";

/// Why `shape`, the `index`th of a list, cannot be drawn; `None` when it can.
fn refused_shape(index: usize, shape: &BwrShape) -> Option<String> {
    refused_column(shape, true).map(|reason| format!("BwrDrawList.shapes[{index}].{reason}"))
}

/// The column of `shape` that holds a value it cannot take, and why; its kind and its place only when it is `placed`.
fn refused_column(shape: &BwrShape, placed: bool) -> Option<String> {
    let known = |table: &[(&str, u8)], value: u8| table.iter().any(|(_, known)| *known == value);
    let opacity = shape.kind == named!(SHAPE_KINDS, "OPACITY");
    let on_target = shape.target != named!(SHAPE_TARGETS, "NONE");
    let edges = TARGET_EDGES.entries.iter().fold(0, |mask, (_, bit)| mask | bit);
    let by_unit = shape.layer == named!(DRAW_LAYERS, "UNDER_UNIT") || shape.layer == named!(DRAW_LAYERS, "OVER_UNIT");
    let reason = if placed && !known(&SHAPE_KINDS.entries, shape.kind) {
        "kind is not a BWR_SHAPE_* value"
    } else if placed && !opacity && !on_target && !known(&SHAPE_COORDINATES.entries, shape.coordinates) {
        "coordinates is not a BWR_COORDINATES_* value"
    } else if !known(&SHAPE_TARGETS.entries, shape.target) {
        "target is not a BWR_TARGET_* value"
    } else if !known(&TARGET_BOXES.entries, shape.target_box) {
        "target_box is not a BWR_TARGET_BOX_* value"
    } else if shape.target_edge & !edges != 0 {
        "target_edge has a bit no BWR_TARGET_EDGE_* sets"
    } else if !known(&DRAW_LAYERS.entries, shape.layer) {
        "layer is not a BWR_LAYER_* value"
    } else if by_unit && shape.target != named!(SHAPE_TARGETS, "UNIT") {
        "layer UNDER_UNIT or OVER_UNIT needs a target UNIT"
    } else if shape.target == named!(SHAPE_TARGETS, "PART") && !placeable_part(shape.target_id) {
        "target_id of a target PART is not one BWR_PART_* bit of a part shapes are placed on"
    } else if shape.target == named!(SHAPE_TARGETS, "CONTROL") && !control_id(shape.target_id) {
        "target_id of a target CONTROL is not a control id, -32768 to 32767 as a signed 64-bit value"
    } else if shape.solid > 1 {
        "solid is above 1"
    } else if shape.text_size > 3 {
        "text_size is above 3"
    } else if !known(&TEXT_ALIGNS.entries, shape.align) {
        "align is not a BWR_ALIGN_* value"
    } else if !known(&TEXT_VALIGNS.entries, shape.valign) {
        "valign is not a BWR_VALIGN_* value"
    } else if !known(&EASES.entries, shape.ease) {
        "ease is not a BWR_EASE_* value"
    } else if !known(&WAVES.entries, shape.wave) {
        "wave is not a BWR_WAVE_* value"
    } else if shape.enter_scale < -100 {
        "enter_scale is below -100"
    } else if shape.pulse_scale < -100 {
        "pulse_scale is below -100"
    } else if let Some(name) = [
        ("rotation", shape.rotation),
        ("angle", shape.angle),
        ("arc_start", shape.arc_start),
        ("arc_sweep", shape.arc_sweep),
        ("target_x", shape.target_x),
        ("target_y", shape.target_y),
        ("span_x", shape.span_x),
        ("span_y", shape.span_y),
        ("spin", shape.spin),
    ]
    .into_iter()
    .find_map(|(name, value)| (!value.is_finite()).then_some(name))
    {
        return Some(format!("{name} is not a finite number"));
    } else if let Some(name) = unread_column(shape, placed) {
        return Some(format!("{name} is not 0, and a shape of this kind and place does not read it"));
    } else {
        return None;
    };
    Some(reason.to_owned())
}

/// The first column from `anchor_x` on that is not 0 though `shape` does not read it: one of another kind, a text's
/// columns of a font while `font` is 0, the motion of a shape without a `key`, and, when the shape is `placed`, a
/// column of a place it does not have.
fn unread_column(shape: &BwrShape, placed: bool) -> Option<&'static str> {
    use bwrapi_protocol::draw::{coordinates, shape_kind::*, target};
    let kind = if placed { shape.kind } else { TEXT };
    let of = |kinds: &[u8]| kinds.contains(&kind);
    let lines = of(&[BOX, TRIANGLE, CIRCLE, ELLIPSE, LINE]);
    let rounds = of(&[BOX, CIRCLE, ELLIPSE]);
    let font = kind == TEXT && shape.font != 0;
    let on = |targets: &[u8]| !placed || targets.contains(&shape.target);
    let any_target = !placed || shape.target != target::NONE;
    let anchored = !placed || (shape.target == target::NONE && shape.kind != OPACITY && shape.coordinates == coordinates::MAP_ANCHOR);
    let keyed = shape.key != 0;
    let zero = |value: f32| value == 0.0;
    [
        ("anchor_x", shape.anchor_x == 0, anchored),
        ("anchor_y", shape.anchor_y == 0, anchored),
        ("image", shape.image == 0, kind == SPRITE),
        ("source_x", shape.source_x == 0, kind == SPRITE),
        ("source_y", shape.source_y == 0, kind == SPRITE),
        ("source_width", shape.source_width == 0, kind == SPRITE),
        ("source_height", shape.source_height == 0, kind == SPRITE),
        ("slice", shape.slice == 0, of(&[IMAGE, SPRITE])),
        ("rotation", zero(shape.rotation), of(&[BOX, IMAGE, SPRITE]) || font),
        ("stroke", shape.stroke == 0, lines),
        ("radius", shape.radius == 0, kind == BOX),
        ("feather", shape.feather == 0, rounds),
        ("color2", shape.color2 == 0, lines),
        ("angle", zero(shape.angle), lines),
        ("dash", shape.dash == 0, lines),
        ("gap", shape.gap == 0, lines),
        ("arc_start", zero(shape.arc_start), of(&[CIRCLE, ELLIPSE])),
        ("arc_sweep", zero(shape.arc_sweep), of(&[CIRCLE, ELLIPSE])),
        ("font", shape.font == 0, kind == TEXT),
        ("outline", shape.outline == 0, font),
        ("outline_color", shape.outline_color == 0, font),
        ("shadow_x", shape.shadow_x == 0, font),
        ("shadow_y", shape.shadow_y == 0, font),
        ("shadow_blur", shape.shadow_blur == 0, font),
        ("shadow_color", shape.shadow_color == 0, font),
        ("wrap_width", shape.wrap_width == 0, font),
        ("line_gap", shape.line_gap == 0, font),
        ("letter_gap", shape.letter_gap == 0, font),
        ("align", shape.align == 0, font),
        ("valign", shape.valign == 0, font),
        ("max_lines", shape.max_lines == 0, font),
        ("target_box", shape.target_box == 0, on(&[target::UNIT])),
        ("target_edge", shape.target_edge == 0, any_target),
        ("target_id", shape.target_id == 0, on(&[target::UNIT, target::PART, target::CONTROL])),
        ("target_x", zero(shape.target_x), any_target),
        ("target_y", zero(shape.target_y), any_target),
        ("span_x", zero(shape.span_x), any_target),
        ("span_y", zero(shape.span_y), any_target),
        ("target_name_offset", shape.target_name_offset == 0, on(&[target::CONTROL])),
        ("target_name_len", shape.target_name_len == 0, on(&[target::CONTROL])),
        ("duration", shape.duration == 0, keyed),
        ("delay", shape.delay == 0, keyed),
        ("ease", shape.ease == 0, keyed),
        ("enter_alpha", shape.enter_alpha == 0, keyed),
        ("enter_scale", shape.enter_scale == 0, keyed),
        ("enter_x", shape.enter_x == 0, keyed),
        ("enter_y", shape.enter_y == 0, keyed),
        ("spin", zero(shape.spin), of(&[BOX, IMAGE, SPRITE, TEXT, CIRCLE, ELLIPSE])),
        ("backdrop_blur", shape.backdrop_blur == 0, rounds),
        ("backdrop_darken", shape.backdrop_darken == 0, rounds),
        ("backdrop_desaturate", shape.backdrop_desaturate == 0, rounds),
    ]
    .into_iter()
    .find_map(|(name, is_zero, read)| (!is_zero && !read).then_some(name))
}

/// Whether `id` is one bit of a console part or of the cursor.
fn placeable_part(id: u64) -> bool {
    u32::try_from(id).is_ok_and(|bit| bit.count_ones() == 1 && bit & bwrapi_protocol::scene::PLACEABLE != 0)
}

fn control_id(id: u64) -> bool {
    i16::try_from(id as i64).is_ok()
}

/// Why the `index`th of `shapes` names bytes outside `text` for the screen of its control, or no UTF-8.
fn refused_name(shapes: &[BwrShape], text: &[u8]) -> Option<String> {
    shapes.iter().enumerate().find_map(|(index, shape)| {
        if shape.target != named!(SHAPE_TARGETS, "CONTROL") {
            return None;
        }
        let start = shape.target_name_offset as usize;
        let name = start.checked_add(shape.target_name_len as usize).and_then(|end| text.get(start..end));
        match name.map(std::str::from_utf8) {
            Some(Ok(_)) => None,
            Some(Err(_)) => Some(format!("BwrDrawList.shapes[{index}].target_name_offset names bytes of the text that are not UTF-8")),
            None => Some(format!("BwrDrawList.shapes[{index}].target_name_offset and target_name_len name bytes outside the text")),
        }
    })
}

export! {
    /// Sets font `font` of `session` to the font family `name` installed in
    /// Windows (UTF-8, NUL-terminated: a family name such as `Segoe UI`, in any of the languages it is named in),
    /// `pixel_size` pixels high (the font's em, in the pixels of the list that draws it), in the face of the family
    /// nearest `weight` (1 to 999: 400 regular, 700 bold; 0 is 400), italic when `italic` is 1. The text shapes of the
    /// session's lists whose `font` is the number draw in it from the next screen update on. A weight or slant the family
    /// has no face of is simulated. A character the font lacks is drawn in the installed font Windows takes for it in the
    /// user's language, scaled to the font; a character no installed font has is left out.
    ///
    /// Setting a number again replaces its font in the shapes already drawn too; a NULL `name` removes it (and the other
    /// arguments are not read), and closing the session removes all of its fonts. Every session has its own numbers.
    /// Font 0 is the game's own font and is not set. The call can be made on any thread. A `bwr_open` session of another
    /// process sets the font in its own process too, where `bwr_text_size` measures it, and the in-game DLL sets the
    /// same family for the game.
    ///
    /// Fails with `BWR_INVALID` when `font` is 0, `name` is not UTF-8, `pixel_size` is not above 0 and at most 2048,
    /// `weight` is above 999 or `italic` above 1; with `BWR_FAILED`, keeping the font the number had, when no family
    /// installed in Windows has the name (no other family is taken in its place: the program chooses another); with
    /// `BWR_UNSUPPORTED` for a `bwr_open_self` session in a process that runs no frame hook and when DirectWrite 2
    /// (Windows 8.1 and later) cannot be loaded; and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `name` is NULL or a NUL-terminated string.
    pub unsafe extern "C" fn bwr_font_set(
        session: *mut BwrSession,
        font: u32,
        #[csharp = "string? name"] name: *const c_char,
        pixel_size: f32,
        weight: u32,
        italic: u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if font == 0 {
                return invalid(session, "font 0 is the game's font: number the fonts from 1");
            }
            if name.is_null() {
                return platform::font_set(session, font, None, 0.0, 0, false);
            }
            let Ok(name) = CStr::from_ptr(name).to_str() else {
                return invalid(session, "name must be UTF-8");
            };
            if !(pixel_size > 0.0 && pixel_size <= FONT_SIZE_LIMIT) {
                return invalid(session, "pixel_size is above 0 and at most 2048");
            }
            if weight > 999 {
                return invalid(session, "weight is 1 to 999, or 0 for 400");
            }
            if italic > 1 {
                return invalid(session, "italic is 0 or 1");
            }
            platform::font_set(session, font, Some(name), pixel_size, if weight == 0 { 400 } else { weight }, italic == 1)
        })
    }
}

const FONT_SIZE_LIMIT: f32 = 2048.0;

export! {
    /// Measures `text`, `text_bytes` bytes of UTF-8 that need no NUL (as `BwrDrawList.text` is), as the text shape
    /// `shape` draws it in a list of `resolution` (`BWR_RESOLUTION_*`), and writes its width to `*out_width` and its
    /// height to `*out_height`, in that resolution's pixels. `shape_size` is the caller's `sizeof(BwrShape)` (see
    /// `bwr_abi_version`); the shape's place, kind, color and `data_*` are not read, its other columns are checked as
    /// `bwr_draw` checks them. A box of the size so stands behind
    /// the text with no gap.
    ///
    /// In a font of `bwr_font_set` (`font` above 0) the text is measured as the shape lays it out: its lines wrapped at
    /// `wrap_width` and cut to `max_lines`, the room of `letter_gap` and `line_gap` added. The width is that of the
    /// widest line without its spaces at the end, the height the lines' count times the font's line height plus the
    /// gaps between them, both rounded up and no less than 0; the outline and the shadow reach beyond them. An empty
    /// text is one line high. The call can be made on any thread.
    ///
    /// In the game's fonts (`font` 0, `text_size` 0 to 3) the width is that of the widest line and the height the
    /// lines' count times a line's height: the codes that color or align the text take no width, a newline starts a
    /// line, and an empty text is one line high. Each list measures in the fonts it draws in (see `BwrShape`): a `GAME`
    /// list measures characters up to U+00FF in the game's bitmap font and the others in its TrueType font, all of them
    /// in the TrueType font while the bitmap fonts cannot be read, and a `RENDER` list every character in the TrueType
    /// font; a tab is twice the widest character of the bitmap font, or four spaces of the TrueType font. The game's
    /// font functions run, so this call is made on the game's thread only: from a frame, loop or input callback.
    ///
    /// A `bwr_open` session of another process measures in its fonts of `bwr_font_set` in its own process, without
    /// asking the game. It cannot measure in the game's fonts, which only the game's own functions on its thread measure.
    ///
    /// Fails with `BWR_INVALID` when `shape` is NULL, `shape_size` is below the `BwrShape` of ABI 1.0, a column of the
    /// shape holds a value `bwr_draw` refuses, the session has no font of the shape's `font`, `text` is NULL with a
    /// `text_bytes` above 0, `resolution` is not a `BWR_RESOLUTION_*` value, an out pointer is NULL or a call in the
    /// game's fonts is made on another thread; with `BWR_FAILED` for the game's fonts in `BWR_RESOLUTION_RENDER` before
    /// the game's first screen update has told the size it renders at (`Viewport.render_width`); with
    /// `BWR_UNSUPPORTED` for a `bwr_open` session in the game's fonts and for a `bwr_open_self` session in a process
    /// that runs no frame hook; and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `shape` is NULL or holds `shape_size` bytes; `text` is NULL or holds
    /// `text_bytes` bytes; `out_width` and `out_height` are valid for one write each.
    pub unsafe extern "C" fn bwr_text_size(
        session: *mut BwrSession,
        shape: *const BwrShape,
        shape_size: u32,
        text: *const c_char,
        text_bytes: u32,
        resolution: u32,
        out_width: *mut i32,
        out_height: *mut i32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if shape.is_null() {
                return invalid(session, "shape is NULL");
            }
            let Some(shape) = read_prefix::<BwrShape>(shape.cast(), shape_size as usize) else {
                return invalid(session, "shape_size is below the BwrShape of ABI 1.0: set it to sizeof(BwrShape)");
            };
            if let Some(reason) = refused_column(&shape, false) {
                return invalid(session, &format!("shape.{reason}"));
            }
            if text.is_null() && text_bytes != 0 {
                return invalid(session, "text is NULL with a text_bytes above 0");
            }
            if !DRAW_RESOLUTIONS.entries.iter().any(|(_, value)| *value == resolution) {
                return invalid(session, "resolution is not a BWR_RESOLUTION_* value");
            }
            if out_width.is_null() || out_height.is_null() {
                return invalid(session, "out_width and out_height must not be NULL");
            }
            match platform::text_size(session, &shape, slice(text.cast::<u8>(), text_bytes as usize), resolution) {
                Ok((width, height)) => {
                    *out_width = width;
                    *out_height = height;
                    BwrStatus::Ok
                }
                Err(status) => status,
            }
        })
    }
}

/// The widest and tallest texture every Direct3D 11 device makes.
const IMAGE_SIDE_LIMIT: u32 = 16384;

export! {
    /// Hides the game's own `parts` (`BWR_PART_*`, OR them or 0 to show all) on the screen of the session's game,
    /// from the game thread's next frame on, by dropping the game's own draw commands for them before the game draws them. The
    /// overlay of [`bwr_draw`] stays; a hidden world shows black. Several sessions can hide parts; a part shows again once no
    /// session hides it, which closing the session, or the end of its process, also does.
    /// Fails with `BWR_INVALID` when `parts` has a bit no `BWR_PART_*` sets, with `BWR_UNSUPPORTED` for a
    /// `bwr_open_self` session in a process that runs no frame hook and for a bit past `HUD` while
    /// `BWR_CAP_SCREEN_PARTS` is 0, and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_hide_ui(session: *mut BwrSession, parts: u32) -> BwrStatus {
        guarded(session, |session| {
            let known = PART_BITS.entries.iter().fold(0, |mask, (_, bit)| mask | bit);
            if parts & !known != 0 {
                return invalid(session, "parts has a bit no BWR_PART_ sets");
            }
            platform::hide_ui(session, parts)
        })
    }
}

abi_struct! {
    /// The game cursor of the last screen update, from `bwr_cursor_read`: the quad the game drew, after
    /// `bwr_cursor_scale`, in render pixels (the pixels `BWR_RESOLUTION_RENDER` lists count) and in game screen
    /// pixels (the pixels `BWR_RESOLUTION_GAME` lists and `BwrViewport.mouse_x` count), each from the top left. The
    /// right and bottom edges are past the quad.
    #[repr(C)]
    pub struct BwrCursor {
        /// The caller's `sizeof(BwrCursor)`, set before the call; the call sets it
        /// to the bytes it wrote (see `bwr_abi_version`).
        pub size: u32,
        /// 1 when the game queued its cursor in that update; 0 when it queued none
        /// (a loading screen), and then every edge is 0.
        pub drawn: u32,
        /// 1 when a session's `BWR_PART_CURSOR` kept that cursor off the screen;
        /// its edges are still where the game would have drawn it.
        pub hidden: u32,
        /// The left edge in render pixels.
        pub render_left: f32,
        /// The top edge in render pixels.
        pub render_top: f32,
        /// The right edge in render pixels.
        pub render_right: f32,
        /// The bottom edge in render pixels.
        pub render_bottom: f32,
        /// The left edge in game screen pixels.
        pub game_left: f32,
        /// The top edge in game screen pixels.
        pub game_top: f32,
        /// The right edge in game screen pixels.
        pub game_right: f32,
        /// The bottom edge in game screen pixels.
        pub game_bottom: f32,
    }
}

extensible!(BwrCursor, game_bottom);

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(offset_of!(BwrCursor, render_left) == 12 && offset_of!(BwrCursor, game_left) == 28 && size_of::<BwrCursor>() == 44);
};

/// Four factors of 0 or more, or `None` for a NULL `values`; `Err` names the first that is not.
unsafe fn rgba(values: *const f32) -> Result<Option<[f32; 4]>, &'static str> {
    if values.is_null() {
        return Ok(None);
    }
    let rgba: [f32; 4] = std::array::from_fn(|i| values.add(i).read_unaligned());
    if !rgba.iter().all(|value| value.is_finite() && *value >= 0.0) {
        return Err("a color factor is negative or not a finite number");
    }
    Ok(Some(rgba))
}

export! {
    /// Multiplies the color of the game's own `parts` (`BWR_PART_*` bits) by `red`, `green`, `blue` and `alpha` on
    /// the screen of the session's game, from the next screen update on: an alpha below 1 makes a part
    /// translucent, factors below 1 darken it and above 1 brighten it. 1, 1, 1, 1 takes this session's tint off those
    /// parts. The tints of several sessions on one part multiply; closing the session takes its tints off. `WORLD`
    /// tints the world as it is laid on the screen; `SHADOWS` and `SELECTION_CIRCLES` tint those shapes' own color;
    /// the console dialogs tint what the game draws inside their rectangles. A health bar's color is its picture's,
    /// which no factor reaches.
    /// Fails with `BWR_INVALID` when `parts` has a bit no `BWR_PART_*` sets or `HEALTH_BARS`, or a factor is
    /// negative or not a finite number, with `BWR_UNSUPPORTED` while `BWR_CAP_SCREEN_PARTS` is 0, and as `bwr_draw`
    /// does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_tint_ui(session: *mut BwrSession, parts: u32, red: f32, green: f32, blue: f32, alpha: f32) -> BwrStatus {
        guarded(session, |session| {
            if parts & !bwrapi_protocol::scene::TINTABLE != 0 {
                return invalid(session, "parts has a bit no BWR_PART_ sets or BWR_PART_HEALTH_BARS");
            }
            let factors = [red, green, blue, alpha];
            match rgba(factors.as_ptr()) {
                Ok(Some(factors)) => platform::tint_ui(session, parts, factors),
                Ok(None) => unreachable!(),
                Err(text) => invalid(session, text),
            }
        })
    }
}

export! {
    /// Tints the pictures of the `count` units at `units` (unit ids as `BwrUnits.id`) on the screen of the session's
    /// game, every image of each unit's sprite, from the next screen update on: `multiply` (4 floats, red,
    /// green, blue, alpha, each 0 or more) multiplies their color, and `player_color` (4 floats, each 0 or more, 1 the full
    /// channel) replaces the color the game draws the owner's parts of the pictures in. A NULL one leaves that as it is; both NULL take this
    /// session's tint off those units, and off every unit it tints when `count` is 0. A unit of several sessions takes the
    /// product of their `multiply` and the `player_color` set last. A unit the game does not draw for the player (dead,
    /// carried, inside a building, out of the player's sight) is passed over; its tint stays for its id. A unit's turret is
    /// tinted with it. Shadows, selection circles and health bars stay as the game draws them
    /// (`bwr_tint_ui`).
    /// Fails with `BWR_INVALID` when `units` is NULL with a `count` above 0 or a factor is negative or not a finite
    /// number, with `BWR_UNSUPPORTED` while `BWR_CAP_SCREEN_PARTS` is 0, and as `bwr_draw` does when the game cannot be
    /// reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `units` holds `count` ids; `multiply` and `player_color` are NULL or hold 4
    /// floats each.
    pub unsafe extern "C" fn bwr_tint_units(session: *mut BwrSession, units: *const u64, count: u32, multiply: *const f32, player_color: *const f32) -> BwrStatus {
        guarded(session, |session| {
            if units.is_null() && count != 0 {
                return invalid(session, "units is NULL with a count above 0");
            }
            let (multiply, player_color) = match (rgba(multiply), rgba(player_color)) {
                (Ok(multiply), Ok(player_color)) => (multiply, player_color),
                (Err(text), _) | (_, Err(text)) => return invalid(session, text),
            };
            let tint = (multiply.is_some() || player_color.is_some()).then_some(platform::UnitTint { multiply, player_color });
            platform::tint_units(session, slice(units, count as usize), tint)
        })
    }
}

export! {
    /// Draws the game's cursor `scale` times its size on the screen of the session's game, from the next screen
    /// update on, keeping the point `anchor_x`, `anchor_y` of the cursor's quad (0 to 1 from its left and top) where
    /// it is. The game's arrow clicks at its quad's top left (0, 0); its other cursors (a unit under the pointer,
    /// a target to pick) click at their middle (0.5, 0.5); `bwr_cursor_read` gives the quad. A `scale` of 1 gives the
    /// cursor back its size. Of several sessions the one that set last counts; closing the session takes its scale off.
    /// Fails with `BWR_INVALID` when `scale` is not above 0 or it or an anchor is not a finite number, with
    /// `BWR_UNSUPPORTED` while `BWR_CAP_SCREEN_PARTS` is 0, and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_cursor_scale(session: *mut BwrSession, scale: f32, anchor_x: f32, anchor_y: f32) -> BwrStatus {
        guarded(session, |session| {
            if !(scale.is_finite() && scale > 0.0 && anchor_x.is_finite() && anchor_y.is_finite()) {
                return invalid(session, "scale is not above 0, or it or an anchor is not a finite number");
            }
            let scale = (scale != 1.0).then_some(platform::CursorScale { scale, anchor: [anchor_x, anchor_y] });
            platform::cursor_scale(session, scale)
        })
    }
}

export! {
    /// Draws the game's world on the top `share` (0.5 to 1) of the game screen's height of the session's game: 1 draws
    /// it to the screen's bottom, behind the console, as the game does under its observer interface. The game lays out
    /// the world's height, the map view, the scroll limits and the mouse's world area again, at its next pass through a
    /// match (in a match the session joins later too), and again after it sets its own share (a match's start, a
    /// change of interface); `BwrViewport.height` and `screen_max_y` follow. The console stays drawn over the world;
    /// `bwr_hide_ui` hides it (`CONSOLE_FRAME` with the dialog parts), but the game keeps taking the clicks in the
    /// console's place as its own, also while hidden: there the world takes no click. 0 takes
    /// the session's share off. Of several sessions the one that set last counts; once none sets one, closing the
    /// session or the end of its process too, the game gets back the share it had before, unless it set another since.
    /// Fails with `BWR_INVALID` when `share` is neither 0 nor 0.5 to 1, with `BWR_UNSUPPORTED` while
    /// `BWR_CAP_SCREEN_PARTS` is 0, and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_world_height(session: *mut BwrSession, share: f32) -> BwrStatus {
        guarded(session, |session| {
            if share != 0.0 && !(0.5..=1.0).contains(&share) {
                return invalid(session, "share is neither 0 nor 0.5 to 1");
            }
            platform::world_share(session, (share != 0.0).then_some(share))
        })
    }
}

export! {
    /// Writes the game cursor of the last screen update to `*out_cursor` (`BwrCursor`), also while a session hides it. The
    /// session's first call starts its watch, which closing the session ends, and fails with `BWR_FAILED` until the game
    /// draws its next screen; from then on each call gives the last update's cursor. A program that hides the game
    /// cursor and draws its own keeps the point the game clicks at by drawing `BWR_COORDINATES_MOUSE` shapes, which the
    /// same screen update places at the mouse. Any thread may call. For a `bwr_open` session of another process the in-game
    /// DLL copies the cursor into shared memory at each screen update while such a session watches it.
    /// Fails with `BWR_INVALID` when `out_cursor` is NULL or `out_cursor->size` is below the `BwrCursor` of ABI 1.0, with
    /// `BWR_FAILED` as above, with `BWR_UNSUPPORTED` while `BWR_CAP_SCREEN_PARTS` is 0, and as `bwr_draw` does when the
    /// game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `out_cursor` is valid for `out_cursor->size` bytes, `size` set.
    pub unsafe extern "C" fn bwr_cursor_read(session: *mut BwrSession, out_cursor: *mut BwrCursor) -> BwrStatus {
        guarded(session, |session| {
            if out_cursor.is_null() {
                return invalid(session, "out_cursor is NULL");
            }
            if (out_cursor.cast::<u32>().read_unaligned() as usize) < <BwrCursor as Extensible>::MIN_SIZE {
                return invalid(session, "BwrCursor.size is below the BwrCursor of ABI 1.0: set it to sizeof(BwrCursor)");
            }
            let cursor = match platform::cursor_place(session) {
                Ok(cursor) => cursor,
                Err(status) => return status,
            };
            let [render_left, render_top, render_right, render_bottom] = cursor.map_or([0.0; 4], |cursor| cursor.place.render);
            let [game_left, game_top, game_right, game_bottom] = cursor.map_or([0.0; 4], |cursor| cursor.place.game);
            let cursor = BwrCursor {
                size: 0,
                drawn: u32::from(cursor.is_some()),
                hidden: u32::from(cursor.is_some_and(|cursor| cursor.hidden)),
                render_left,
                render_top,
                render_right,
                render_bottom,
                game_left,
                game_top,
                game_right,
                game_bottom,
            };
            if write_sized(out_cursor, cursor) {
                BwrStatus::Ok
            } else {
                invalid(session, "BwrCursor.size is below the BwrCursor of ABI 1.0: set it to sizeof(BwrCursor)")
            }
        })
    }
}
abi_struct! {
    /// The rectangle of a target shapes are placed on at the last screen update, from `bwr_target_read`: in render
    /// pixels (the pixels `BWR_RESOLUTION_RENDER` lists count) and in game screen pixels (the pixels
    /// `BWR_RESOLUTION_GAME` lists count), each from the top left. The right and bottom edges are past the rectangle.
    #[repr(C)]
    pub struct BwrTargetRect {
        /// The caller's `sizeof(BwrTargetRect)`, set before the call; the call sets it
        /// to the bytes it wrote (see `bwr_abi_version`).
        pub size: u32,
        /// 1 when the target showed in that update; 0 when it did not (a unit dead, carried, out
        /// of sight; a part or a screen not shown), and then every edge is 0. A unit off the
        /// screen shows, with edges past the screen.
        pub shown: u32,
        /// The left edge in render pixels.
        pub render_left: f32,
        /// The top edge in render pixels.
        pub render_top: f32,
        /// The right edge in render pixels.
        pub render_right: f32,
        /// The bottom edge in render pixels.
        pub render_bottom: f32,
        /// The left edge in game screen pixels.
        pub game_left: f32,
        /// The top edge in game screen pixels.
        pub game_top: f32,
        /// The right edge in game screen pixels.
        pub game_right: f32,
        /// The bottom edge in game screen pixels.
        pub game_bottom: f32,
    }
}

extensible!(BwrTargetRect, game_bottom);

const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(offset_of!(BwrTargetRect, render_left) == 8 && offset_of!(BwrTargetRect, game_left) == 24 && size_of::<BwrTargetRect>() == 40);
};

export! {
    /// Writes to `*out_rect` (`BwrTargetRect`) the rectangle at the last screen update of the target `target`
    /// (`BWR_TARGET_*` but `NONE`) as a shape placed on it finds it: of a unit as `target_box` (`BWR_TARGET_BOX_*`) says,
    /// `id` its `target_id`, and `screen` the name of a control's menu screen (UTF-8, NUL-terminated; NULL for the other
    /// targets). A program that lays out its own interface around a target reads it here. The session's first call for a
    /// target starts its watch, which closing the session ends, and fails with `BWR_FAILED` until the game draws its next
    /// screen; from then on each call gives the last update's rectangle. A session watches up to 32 targets: one more
    /// ends the watch of the one it asked for first. Any thread may call. For a `bwr_open` session of another process
    /// the in-game DLL copies the rectangles into shared memory at each screen update.
    /// Fails with `BWR_INVALID` when `out_rect` is NULL, `out_rect->size` is below the `BwrTargetRect` of ABI 1.0, `target`
    /// or `target_box` is not one of their values or `NONE`, `id` of a `PART` is not one bit of a part shapes are placed
    /// on or of a `CONTROL` not -32768 to 32767, or `screen` is NULL for a `CONTROL` or not UTF-8; with `BWR_FAILED` as above; with `BWR_UNSUPPORTED` while
    /// `BWR_CAP_SCREEN_PARTS` is 0; and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `screen` is NULL or a NUL-terminated string; `out_rect` is valid for
    /// `out_rect->size` bytes, `size` set.
    pub unsafe extern "C" fn bwr_target_read(
        session: *mut BwrSession,
        #[csharp = "BwrShapeTarget target"] target: u32,
        #[csharp = "BwrTargetBox targetBox"] target_box: u32,
        id: u64,
        #[csharp = "string? screen"] screen: *const c_char,
        out_rect: *mut BwrTargetRect,
    ) -> BwrStatus {
        guarded(session, |session| {
            if out_rect.is_null() {
                return invalid(session, "out_rect is NULL");
            }
            if (out_rect.cast::<u32>().read_unaligned() as usize) < <BwrTargetRect as Extensible>::MIN_SIZE {
                return invalid(session, "BwrTargetRect.size is below the BwrTargetRect of ABI 1.0: set it to sizeof(BwrTargetRect)");
            }
            let kind = u8::try_from(target).ok().filter(|kind| *kind != named!(SHAPE_TARGETS, "NONE") && SHAPE_TARGETS.entries.iter().any(|(_, known)| known == kind));
            let Some(kind) = kind else {
                return invalid(session, "target is not a BWR_TARGET_* value but NONE");
            };
            let Some(unit_box) = u8::try_from(target_box).ok().filter(|known| TARGET_BOXES.entries.iter().any(|(_, value)| value == known)) else {
                return invalid(session, "target_box is not a BWR_TARGET_BOX_* value");
            };
            if kind == named!(SHAPE_TARGETS, "PART") && !placeable_part(id) {
                return invalid(session, "id of a target PART is not one BWR_PART_* bit of a part shapes are placed on");
            }
            if kind == named!(SHAPE_TARGETS, "CONTROL") && !control_id(id) {
                return invalid(session, "id of a target CONTROL is not a control id, -32768 to 32767 as a signed 64-bit value");
            }
            let name = match (kind == named!(SHAPE_TARGETS, "CONTROL"), screen.is_null()) {
                (true, true) => return invalid(session, "screen is NULL for a target CONTROL"),
                (true, false) => match CStr::from_ptr(screen).to_str() {
                    Ok(name) => name.to_owned(),
                    Err(_) => return invalid(session, "screen must be UTF-8"),
                },
                (false, _) => String::new(),
            };
            let key = bwrapi_protocol::overlay::TargetKey { kind, target_box: unit_box, id, name };
            let place = match platform::target_read(session, &key) {
                Ok(place) => place,
                Err(status) => return status,
            };
            let [render_left, render_top, render_right, render_bottom] = place.map_or([0.0; 4], |place| place.render);
            let [game_left, game_top, game_right, game_bottom] = place.map_or([0.0; 4], |place| place.game);
            let rect = BwrTargetRect {
                size: 0,
                shown: u32::from(place.is_some()),
                render_left,
                render_top,
                render_right,
                render_bottom,
                game_left,
                game_top,
                game_right,
                game_bottom,
            };
            if write_sized(out_rect, rect) {
                BwrStatus::Ok
            } else {
                invalid(session, "BwrTargetRect.size is below the BwrTargetRect of ABI 1.0: set it to sizeof(BwrTargetRect)")
            }
        })
    }
}

export! {
    /// Sets image `image` of `session` to the game's own picture `id` of the kind `kind` (`BWR_GAME_IMAGE_*`), read from
    /// the game's data in the art the game draws in, as `bwr_image_set` sets pixels: the sprites of the session's lists
    /// (`BWR_SHAPE_SPRITE`) draw it, `bwr_image_state` tells when it is ready, and `flags` are the `BWR_IMAGE_FLAG_*`
    /// bits. A game that draws SD gives the SD pictures (a command icon of 32 pixels at most), as `BWR_IMAGE_FLAG_SD`
    /// does in any game. One that draws HD gives the command icons and the group and transport wireframes at full size
    /// (an icon of 128 pixels at most), and the wireframes of `WIREFRAME` and the `UNIT` pictures at half size (a
    /// wireframe frame of 128 pixels), as their full-size files are a hundred megabytes and tens of megabytes per
    /// picture. A sprite of another size scales the picture smoothly, and with `BWR_CAP_COMPOSER` one drawn smaller than
    /// the picture does not shimmer (see `BWR_IMAGE_FLAG_NEAREST`); `bwr_picture_read` hands out the same pictures'
    /// pixels at a size of the caller's. A thread of the in-game DLL reads the game's files and
    /// decodes the picture after the call returns, and reads it again when the game changes between SD and HD; the image
    /// the number had shows until then. `bwr_image_state` is `BWR_IMAGE_STATE_PENDING` until the picture shows, and
    /// `BWR_IMAGE_STATE_FAILED` when the game's data cannot be opened, has no picture of `id` (past the frames of its file) or
    /// holds it in a format this build does not read. A `bwr_open` session of another process hands the kind and the
    /// id to the in-game DLL.
    ///
    /// Fails with `BWR_INVALID` when `image` is 0, `kind` is not a `BWR_GAME_IMAGE_*` value or `flags` has a bit no
    /// `BWR_IMAGE_FLAG_*` sets; with `BWR_FAILED` when the session already holds 4096 other images; with `BWR_UNSUPPORTED`
    /// for a `bwr_open_self` session in a process that runs no frame hook; and as `bwr_draw` does when the game cannot be
    /// reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`.
    pub unsafe extern "C" fn bwr_image_game(
        session: *mut BwrSession,
        image: u32,
        #[csharp = "BwrGameImage kind"] kind: u32,
        id: u32,
        #[csharp = "BwrImageFlags flags"] flags: u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if image == 0 {
                return invalid(session, IMAGE_ZERO);
            }
            if !GAME_IMAGES.entries.iter().any(|(_, known)| *known == kind) {
                return invalid(session, "kind is not a BWR_GAME_IMAGE_* value");
            }
            if flags & !GAME_IMAGE_FLAG_BITS != 0 {
                return invalid(session, "flags has a bit no BWR_IMAGE_FLAG_ sets");
            }
            platform::image_game(session, image, kind, id, flags)
        })
    }
}

abi_struct! {
    /// One picture of `bwr_picture_read`, in the order of the ids asked for.
    #[repr(C)]
    pub struct BwrPicture {
        /// The id asked for.
        pub id: u32,
        /// `BWR_OK`, `BWR_INVALID` when the game's data has no picture of the id (past the frames of its file), or
        /// `BWR_FAILED` when the data could not give it (a file missing or damaged, a format this build does not read,
        /// not enough memory).
        #[csharp = "BwrStatus"]
        pub status: u32,
        /// Width in pixels; 0 when `status` is not `BWR_OK`.
        pub width: u32,
        /// Height in pixels; 0 when `status` is not `BWR_OK`.
        pub height: u32,
        /// `width * height` pixels of 4 bytes R, G, B, A, the top row first, straight alpha; NULL when `status` is not
        /// `BWR_OK`.
        pub rgba: *const u8,
    }
}

abi_struct! {
    /// The pictures of one `bwr_picture_read`, held until `bwr_picture_release`.
    #[repr(C)]
    pub struct BwrPictures {
        /// The bytes of this header `bwrapi.dll` wrote.
        pub size: u32,
        /// The pictures at `pictures`, one per id asked for.
        pub count: u32,
        /// The bytes of each `BwrPicture` at `pictures`: step by it, as a later minor version may add fields at the end.
        pub picture_size: u32,
        /// Always 0.
        pub reserved: u32,
        /// `count` pictures of `picture_size` bytes each.
        pub pictures: *const BwrPicture,
    }
}

const _: () = {
    use std::mem::{offset_of, size_of};
    let pointer = size_of::<usize>();
    assert!(offset_of!(BwrPicture, rgba) == 16 && size_of::<BwrPicture>() == 16 + pointer);
    assert!(offset_of!(BwrPictures, pictures) == 16 && size_of::<BwrPictures>() == 16 + pointer);
};

/// A picture `bwr_picture_read` read, or why it could not.
pub(crate) type ReadPicture = Result<(u32, u32, Vec<u8>), BwrStatus>;

/// What `bwr_picture_read` hands out; `view` comes first so the pictures pointer is the lease pointer.
#[repr(C)]
struct PicturesLease {
    view: BwrPictures,
    _rows: Vec<BwrPicture>,
    _pixels: Vec<Vec<u8>>,
}

export! {
    /// Reads the game's own pictures `ids` (`count` of them) of the kind `kind` (`BWR_GAME_IMAGE_*`, `id` as
    /// `bwr_image_game` takes it) from the data of the game install `game`, and hands out their pixels in
    /// `*out_pictures` (NULL on failure), held until `bwr_picture_release`. `game` is the game's executable, as
    /// `BwrStartOptions.executable` or the image path of a running game's process names it, or the install folder
    /// (the one that holds `.build.info`), UTF-8; NULL is the executable of the calling process, for a module inside
    /// the game.
    ///
    /// These are the pictures `bwr_image_game` draws, from the same files: the HD art, read in the size that holds at
    /// least `max_side` pixels on the picture's longer side where the data has one (the command icons are 128 pixels at
    /// most, their half-size files 64), or with `BWR_IMAGE_FLAG_SD` the SD art; each picture larger than `max_side` is
    /// scaled down so its longer side is `max_side`, each pixel the average of the area it covers, and a smaller one
    /// stays as it is. `max_side` 0 gives the pictures as the data holds them. `flags` takes `BWR_IMAGE_FLAG_TINT` and
    /// `BWR_IMAGE_FLAG_SD`, which turn the pictures as they turn those of `bwr_image_game`. A picture the data cannot
    /// give has its own status in its `BwrPicture`; the others are read.
    ///
    /// It needs no session, no running game and no in-game DLL: it reads the install's data files in the calling
    /// thread and returns once they are read and decoded, which a command icon file takes some milliseconds for and a
    /// unit picture file tens of milliseconds (a full-size one is tens of megabytes). Keep it off a frame callback; a
    /// program reads many pictures of one kind in one call, which reads each of their files once. Any thread may call;
    /// `bwr_last_error(NULL)` on that thread gives the reason of a failure.
    ///
    /// Fails with `BWR_INVALID` when `out_pictures` is NULL, `game` is not UTF-8, `kind` is not a `BWR_GAME_IMAGE_*`
    /// value, `flags` has a bit other than `BWR_IMAGE_FLAG_TINT` and `SD`, or `ids` is NULL with a `count` above 0;
    /// with `BWR_FAILED` when no install holds `game` or its data cannot be opened; and with `BWR_UNSUPPORTED` on a
    /// system other than Windows.
    ///
    /// # Safety
    /// `game` is NULL or NUL-terminated; `ids` is NULL or holds `count` ids; `out_pictures` is NULL or valid for a
    /// write.
    pub unsafe extern "C" fn bwr_picture_read(
        #[csharp = "string? game"] game: *const c_char,
        #[csharp = "BwrGameImage kind"] kind: u32,
        ids: *const u32,
        count: u32,
        max_side: u32,
        #[csharp = "BwrImageFlags flags"] flags: u32,
        #[csharp = "out BwrPictures* pictures"] out_pictures: *mut *const BwrPictures,
    ) -> BwrStatus {
        if !out_pictures.is_null() {
            *out_pictures = std::ptr::null();
        }
        guarded_global(|| {
            if out_pictures.is_null() {
                return global_failure(BwrStatus::Invalid, "out_pictures is NULL");
            }
            let game = match (!game.is_null()).then(|| CStr::from_ptr(game).to_str()).transpose() {
                Ok(Some(game)) => std::path::PathBuf::from(game),
                Ok(None) => match std::env::current_exe() {
                    Ok(exe) => exe,
                    Err(error) => return global_failure(BwrStatus::Failed, format!("the path of this process is unknown: {error}")),
                },
                Err(_) => return global_failure(BwrStatus::Invalid, "game is not UTF-8"),
            };
            if !GAME_IMAGES.entries.iter().any(|(_, known)| *known == kind) {
                return global_failure(BwrStatus::Invalid, "kind is not a BWR_GAME_IMAGE_* value");
            }
            if flags & !PICTURE_FLAG_BITS != 0 {
                return global_failure(BwrStatus::Invalid, "flags has a bit other than BWR_IMAGE_FLAG_TINT and SD");
            }
            if ids.is_null() && count > 0 {
                return global_failure(BwrStatus::Invalid, "ids is NULL with a count above 0");
            }
            let ids = if count == 0 { &[][..] } else { std::slice::from_raw_parts(ids, count as usize) };
            let read = match platform::picture_read(&game, kind, ids, max_side, flags) {
                Ok(read) => read,
                Err((status, why)) => return global_failure(status, why),
            };
            let mut rows = Vec::with_capacity(read.len());
            let mut pixels = Vec::with_capacity(read.len());
            for (&id, picture) in ids.iter().zip(read) {
                match picture {
                    Ok((width, height, rgba)) => {
                        rows.push(BwrPicture { id, status: BwrStatus::Ok as u32, width, height, rgba: rgba.as_ptr() });
                        pixels.push(rgba);
                    }
                    Err(status) => {
                        rows.push(BwrPicture { id, status: status as u32, width: 0, height: 0, rgba: std::ptr::null() });
                    }
                }
            }
            let view = BwrPictures {
                size: std::mem::size_of::<BwrPictures>() as u32,
                count: rows.len() as u32,
                picture_size: std::mem::size_of::<BwrPicture>() as u32,
                reserved: 0,
                pictures: rows.as_ptr(),
            };
            *out_pictures = Box::into_raw(Box::new(PicturesLease { view, _rows: rows, _pixels: pixels })).cast::<BwrPictures>();
            BwrStatus::Ok
        })
    }
}

export! {
    /// Releases the pictures of `bwr_picture_read`; NULL does nothing. Any thread may call.
    ///
    /// # Safety
    /// `pictures` is NULL or from `bwr_picture_read` and not released before.
    pub unsafe extern "C" fn bwr_picture_release(pictures: *const BwrPictures) {
        if !pictures.is_null() {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(pictures.cast_mut().cast::<PicturesLease>()))));
        }
    }
}

export! {
    /// Shows a filter (`BWR_FILTER_*`) over the whole screen of the session's game: a translucent
    /// layer above everything the game and `bwr_draw` drew, with `strength` 0 to 1 of its darkness or opacity and
    /// the `param_count` floats at `values` the kind reads (`TINT` reads up to 4, the other kinds none). It shows from the
    /// next screen update on, until the session sets `BWR_FILTER_NONE` or strength 0, or closes. A session's filter
    /// replaces its own earlier one; of several sessions the one that set last shows. It adds light or shade over the finished
    /// screen and cannot blur or bend it.
    /// Fails with `BWR_INVALID` when `kind` is not a `BWR_FILTER_*` value, `strength` is not a number from 0 to 1,
    /// `param_count` is above the values the kind reads, a value is not a number from 0 to 1, or `values` is NULL with a
    /// `param_count` above 0; with `BWR_UNSUPPORTED` for a `bwr_open_self` session in a process that runs no frame hook;
    /// and as `bwr_draw` does when the game cannot be reached.
    ///
    /// # Safety
    /// `session` is from `bwr_open` or `bwr_open_self`; `values` is NULL or holds `param_count` floats.
    pub unsafe extern "C" fn bwr_set_filter(
        session: *mut BwrSession,
        kind: u32,
        strength: f32,
        values: *const f32,
        param_count: u32,
    ) -> BwrStatus {
        guarded(session, |session| {
            if !FILTER_KINDS.entries.iter().any(|(_, value)| *value == kind) {
                return invalid(session, "kind is not a BWR_FILTER_* value");
            }
            if !(0.0..=1.0).contains(&strength) {
                return invalid(session, "strength is not a number from 0 to 1");
            }
            let read = if kind == named!(FILTER_KINDS, "TINT") { FILTER_PARAMS } else { 0 };
            if param_count as usize > read {
                return invalid(session, "param_count is above the values the kind reads: 4 for BWR_FILTER_TINT, none for the others");
            }
            if values.is_null() && param_count != 0 {
                return invalid(session, "values is NULL with a param_count above 0");
            }
            let values = slice(values, param_count as usize);
            if !values.iter().all(|value| (0.0..=1.0).contains(value)) {
                return invalid(session, "a value is not a number from 0 to 1");
            }
            platform::set_filter(session, kind, strength, values)
        })
    }
}

extensible!(BwrDrawList, reserved);
extensible!(BwrShape, backdrop_desaturate);
extensible!(BwrInput, render_y);

/// `count` elements of `size` bytes each: borrowed when the caller's element is this DLL's own and lies on its
/// alignment, else copied element by element.
///
/// # Safety
/// `data` is NULL or holds `count` elements of `size` bytes.
unsafe fn elements<'a, T: Extensible + Clone>(data: *const u8, count: u32, size: u32) -> Option<std::borrow::Cow<'a, [T]>> {
    let (count, size) = (count as usize, size as usize);
    if data.is_null() || count == 0 {
        return Some(std::borrow::Cow::Borrowed(&[]));
    }
    if size == std::mem::size_of::<T>() && data.cast::<T>().is_aligned() {
        return Some(std::borrow::Cow::Borrowed(std::slice::from_raw_parts(data.cast::<T>(), count)));
    }
    (0..count).map(|index| read_prefix::<T>(data.add(index * size), size)).collect::<Option<Vec<T>>>().map(std::borrow::Cow::Owned)
}

unsafe fn slice<'a, T>(data: *const T, count: usize) -> &'a [T] {
    if data.is_null() || count == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(data, count)
    }
}

/// The DLL's entry points for the system and the injection below, which a program does not call.
pub(crate) const INTERNAL_EXPORTS: [&str; 3] = ["bwr_callwndproc", "bwr_early_hook", "bwr_boot"];

/// Window-hook entry the injector loads this DLL through; the frame hook
/// installs from the game thread on the first call. Not part of the
/// generated header: only [`bwrapi_client::inject`] looks it up.
///
/// # Safety
/// Called only by the Windows hook machinery.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn bwr_callwndproc(code: i32, wparam: usize, lparam: isize) -> isize {
    platform::serve_outside();
    bwrapi_game::callwndproc(code, wparam, lparam)
}

/// Thread entry `bwrapi_client::start` runs in a game it resumed, with the id of the
/// game's main thread: hooks it with [`bwr_callwndproc`] until the hook has
/// installed. Not part of the generated header.
///
/// # Safety
/// Called only as a thread's start routine.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn bwr_early_hook(thread_id: usize) -> u32 {
    platform::serve_outside();
    bwrapi_game::hook_main_thread(thread_id as u32)
}

/// Entry the early injection calls on the game thread from the game's first TLS callback, before
/// the game's own initialization; records the early boot, and the hook install path stays with
/// [`bwr_early_hook`]. Not part of the generated header: only the injection shellcode looks it up.
///
/// # Safety
/// Called only by the injection shellcode.
#[cfg(windows)]
#[no_mangle]
pub unsafe extern "system" fn bwr_boot() -> u32 {
    bwrapi_game::boot::boot()
}

const _: () = {
    use std::mem::{align_of, offset_of, size_of};

    const POINTER: usize = size_of::<usize>();

    assert!(offset_of!(BwrFrame, size) == 0 && offset_of!(BwrFrame, flags) == 4);
    assert!(offset_of!(BwrFrame, sequence) == 8 && offset_of!(BwrFrame, sources) == 16);
    assert!(offset_of!(BwrFrame, match_id) == 24 && offset_of!(BwrFrame, game_frame) == 28);
    assert!(offset_of!(BwrFrame, map_width) == 32 && offset_of!(BwrFrame, map_height) == 34);
    assert!(offset_of!(BwrFrame, local_player) == 36 && offset_of!(BwrFrame, reserved) == 37);
    assert!(offset_of!(BwrFrame, tables) == 40);
    assert!(size_of::<BwrFrame>() == (40 + TABLE_COUNT * POINTER).next_multiple_of(align_of::<BwrFrame>()));

    assert!(offset_of!(BwrChat, kind) == 4 && offset_of!(BwrChat, player) == 8 && size_of::<BwrChat>() == 12);

    assert!(offset_of!(BwrInput, size) == 0 && offset_of!(BwrInput, kind) == 4 && offset_of!(BwrInput, button) == 5);
    assert!(offset_of!(BwrInput, repeat) == 6 && offset_of!(BwrInput, reserved) == 7 && offset_of!(BwrInput, modifiers) == 8);
    assert!(offset_of!(BwrInput, key) == 12 && offset_of!(BwrInput, x) == 16 && offset_of!(BwrInput, y) == 20);
    assert!(offset_of!(BwrInput, wheel) == 24 && offset_of!(BwrInput, render_x) == 28 && offset_of!(BwrInput, render_y) == 32);
    assert!(size_of::<BwrInput>() == 36);

    assert!(offset_of!(BwrDrawList, size) == 0 && offset_of!(BwrDrawList, count) == 4);
    assert!(offset_of!(BwrDrawList, shapes) == 8 && offset_of!(BwrDrawList, text) == 8 + POINTER);
    assert!(offset_of!(BwrDrawList, pixels) == 8 + 2 * POINTER && offset_of!(BwrDrawList, shape_size) == 8 + 3 * POINTER);
    assert!(offset_of!(BwrDrawList, text_bytes) == 12 + 3 * POINTER && offset_of!(BwrDrawList, pixel_bytes) == 16 + 3 * POINTER);
    assert!(offset_of!(BwrDrawList, colors) == 20 + 3 * POINTER && offset_of!(BwrDrawList, text_colors) == 24 + 3 * POINTER);
    assert!(offset_of!(BwrDrawList, resolution) == 152 + 3 * POINTER && offset_of!(BwrDrawList, reserved) == 156 + 3 * POINTER);
    assert!(size_of::<BwrDrawList>() == 160 + 3 * POINTER && align_of::<BwrDrawList>() == POINTER);

    assert!(offset_of!(BwrStartOptions, executable) == 8 && offset_of!(BwrStartOptions, environment) == 8 + 4 * POINTER);
    assert!(size_of::<BwrStartOptions>() == 8 + 5 * POINTER);

    assert!(offset_of!(BwrStage, stage) == 4 && offset_of!(BwrStage, flags) == 8);
    assert!(offset_of!(BwrStage, match_id) == 12 && offset_of!(BwrStage, game_mode) == 16);
    assert!(size_of::<BwrStage>() == 20);

    assert!(offset_of!(BwrRunningGame, bits) == 4 && offset_of!(BwrRunningGame, in_game_dll) == 8);
    assert!(offset_of!(BwrRunningGame, reserved) == 12 && offset_of!(BwrRunningGame, window) == 16 && size_of::<BwrRunningGame>() == 24);

    assert!(offset_of!(BwrLobbyConfig, mode) == 4 && offset_of!(BwrLobbyConfig, game_type) == 8);
    assert!(offset_of!(BwrLobbyConfig, race) == 12 && offset_of!(BwrLobbyConfig, map) == 16);
    assert!(offset_of!(BwrLobbyConfig, game) == 16 + POINTER && offset_of!(BwrLobbyConfig, password) == 16 + 2 * POINTER);
    assert!(offset_of!(BwrLobbyConfig, visibility) == 16 + 3 * POINTER && offset_of!(BwrLobbyConfig, turn_rate) == 20 + 3 * POINTER);
    assert!(size_of::<BwrLobbyConfig>() == 24 + 3 * POINTER);

    assert!(offset_of!(BwrLobbySlot, kind) == 4 && offset_of!(BwrLobbySlot, race) == 8);
    assert!(size_of::<BwrLobbySlot>() == 12);

    assert!(offset_of!(BwrLobby, state) == 4 && offset_of!(BwrLobby, kind) == 8 && offset_of!(BwrLobby, race) == 20);
    assert!(offset_of!(BwrLobby, local_slot) == 28 && offset_of!(BwrLobby, reserved) == 29 && size_of::<BwrLobby>() == 32);

    assert!(offset_of!(BwrMenuControl, id) == 4 && offset_of!(BwrMenuControl, entries) == 8);
    assert!(offset_of!(BwrMenuControl, selected) == 12 && offset_of!(BwrMenuControl, screen) == 16);
    assert!(offset_of!(BwrMenuControl, text) == 16 + 64 && offset_of!(BwrMenuControl, left) == 16 + 64 + 256);
    assert!(offset_of!(BwrMenuControl, bottom) == 16 + 64 + 256 + 12 && size_of::<BwrMenuControl>() == 16 + 64 + 256 + 20);

    // The in-game DLL takes these as its own draw shapes and input events.
    use bwrapi_protocol::draw::DrawShape;
    use bwrapi_protocol::input::InputEvent;
    assert!(size_of::<BwrShape>() == size_of::<DrawShape>() && align_of::<BwrShape>() == align_of::<DrawShape>());
    assert!(offset_of!(BwrShape, color) == offset_of!(DrawShape, color) && offset_of!(BwrShape, data_len) == 36);
    assert!(offset_of!(BwrShape, anchor_x) == 40 && offset_of!(DrawShape, anchor_x) == 40 && offset_of!(DrawShape, anchor_y) == 44);
    assert!(offset_of!(BwrShape, image) == 48 && offset_of!(DrawShape, image) == 48 && offset_of!(DrawShape, source_height) == 64);
    assert!(offset_of!(BwrShape, source_height) == 64 && offset_of!(BwrShape, slice) == 68 && offset_of!(DrawShape, slice) == 68);
    assert!(offset_of!(BwrShape, rotation) == 72 && offset_of!(DrawShape, rotation) == 72 && offset_of!(DrawShape, stroke) == 76);
    assert!(offset_of!(BwrShape, stroke) == 76 && offset_of!(BwrShape, feather) == 84 && offset_of!(DrawShape, feather) == 84);
    assert!(offset_of!(BwrShape, color2) == 88 && offset_of!(DrawShape, color2) == 88 && offset_of!(DrawShape, angle) == 92);
    assert!(offset_of!(BwrShape, dash) == 96 && offset_of!(DrawShape, dash) == 96 && offset_of!(DrawShape, gap) == 100);
    assert!(offset_of!(BwrShape, arc_start) == 104 && offset_of!(DrawShape, arc_start) == 104 && offset_of!(DrawShape, arc_sweep) == 108);
    assert!(offset_of!(BwrShape, arc_sweep) == 108 && offset_of!(BwrShape, font) == 112 && offset_of!(DrawShape, font) == 112);
    assert!(offset_of!(BwrShape, outline_color) == 120 && offset_of!(DrawShape, shadow_x) == 124 && offset_of!(BwrShape, shadow_blur) == 132);
    assert!(offset_of!(BwrShape, shadow_color) == 136 && offset_of!(DrawShape, wrap_width) == 140 && offset_of!(BwrShape, letter_gap) == 148);
    assert!(offset_of!(BwrShape, align) == 152 && offset_of!(DrawShape, valign) == 153 && offset_of!(BwrShape, max_lines) == 154);
    assert!(offset_of!(BwrShape, target) == 156 && offset_of!(DrawShape, layer) == 158 && offset_of!(BwrShape, target_edge) == 159);
    assert!(offset_of!(BwrShape, target_id) == 160 && offset_of!(DrawShape, target_id) == 160 && offset_of!(BwrShape, target_x) == 168);
    assert!(offset_of!(DrawShape, span_y) == 180 && offset_of!(BwrShape, target_name_len) == 188 && offset_of!(DrawShape, key) == 192);
    assert!(offset_of!(BwrShape, key) == 192 && offset_of!(BwrShape, duration) == 196 && offset_of!(DrawShape, delay) == 198);
    assert!(offset_of!(BwrShape, ease) == 200 && offset_of!(DrawShape, enter_alpha) == 201 && offset_of!(BwrShape, enter_scale) == 202);
    assert!(offset_of!(DrawShape, wave) == 203 && offset_of!(BwrShape, enter_x) == 204 && offset_of!(DrawShape, enter_y) == 206);
    assert!(offset_of!(BwrShape, pulse_period) == 208 && offset_of!(DrawShape, pulse_phase) == 210 && offset_of!(BwrShape, pulse_count) == 212);
    assert!(offset_of!(DrawShape, pulse_x) == 214 && offset_of!(BwrShape, pulse_y) == 216 && offset_of!(DrawShape, pulse_scale) == 218);
    assert!(offset_of!(BwrShape, pulse_fade) == 219 && offset_of!(DrawShape, pulse_color) == 220 && offset_of!(BwrShape, spin) == 224);
    assert!(offset_of!(DrawShape, backdrop_blur) == 228 && offset_of!(BwrShape, backdrop_darken) == 230);
    assert!(offset_of!(DrawShape, backdrop_desaturate) == 231 && size_of::<BwrShape>() == 232);
    assert!(offset_of!(DrawShape, max_lines) == 154);
    assert!(size_of::<BwrInput>() == size_of::<InputEvent>() && align_of::<BwrInput>() == align_of::<InputEvent>());
    assert!(offset_of!(BwrInput, modifiers) == offset_of!(InputEvent, modifiers) && offset_of!(BwrInput, key) == offset_of!(InputEvent, key));
    assert!(offset_of!(BwrInput, x) == offset_of!(InputEvent, x) && offset_of!(BwrInput, wheel) == offset_of!(InputEvent, wheel));
    assert!(offset_of!(BwrInput, render_x) == offset_of!(InputEvent, render_x) && offset_of!(BwrInput, render_y) == offset_of!(InputEvent, render_y));
};

#[cfg(test)]
mod tests;
