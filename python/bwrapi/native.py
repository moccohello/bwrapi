"""ABI 1.0 of `bwrapi.dll` for Python: `load()` applies the generated signatures; `Session`, `FrameLease` and `Request` wrap its calls.

Every C function has a Python name here except the ones only native code inside the game can use:

- `bwr_abi_version`, `bwr_last_error`, `bwr_release`: `load()`, the `NativeCallError` messages, `FrameLease.release`.
- `bwr_games`: `games`.
- `bwr_open`, `bwr_open_self`, `bwr_close`, `bwr_start`, `bwr_inject`: `Session.open`, `Session.open_self`, `Session.close`, `Session.start_game`, `inject`; `Session.attach` injects and waits for commands.
- `bwr_subscribe`, `bwr_step`, `bwr_acquire`, `bwr_acquire_last`, `bwr_stage`, `bwr_capabilities`: the `Session` methods of the same names.
- `bwr_submit`: `Session.submit`; `abi.command_<kind>(...)` builds each `abi.Command`.
- `bwr_result_poll`, `bwr_result_wait`, `bwr_result_message`: `Session.result_poll`, `result_wait`, `result_message`; a command id and a request id read the same way.
- `bwr_lobby_*`, `bwr_match_start`, `bwr_menu_*`, `bwr_panel_*`, `bwr_game_save`, `bwr_file_copy`, `bwr_config_apply`: the `Session` methods of the same names; a request returns a `Request`.
- `bwr_key`, `bwr_mouse`, `bwr_replay_commands`, `bwr_config_string`, `bwr_config_int`, `bwr_instance_number`: the `Session` methods of the same names.
- `bwr_draw`, `bwr_image_set`, `bwr_image_share`, `bwr_image_state`, `bwr_font_set`, `bwr_text_size`, `bwr_render_wait`, `bwr_hide_ui`, `bwr_tint_ui`, `bwr_tint_units`, `bwr_cursor_scale`, `bwr_cursor_read`, `bwr_world_height`, `bwr_target_read`, `bwr_image_game`, `bwr_set_filter`: `Session.draw`, `image_set`, `image_share`, `image_state`, `font_set`, `text_size`, `render_wait`, `hide_ui`, `tint_ui`, `tint_units`, `cursor_scale`, `cursor_read`, `world_height`, `target_read`, `image_game`, `set_filter`. A session from `Session.open` draws too, from outside the game, when the game runs the in-game DLL (`CAP_SCREEN`; `CAP_SCREEN_PARTS` for `tint_ui`, `tint_units`, `cursor_scale`, `cursor_read`, `world_height`, `target_read` and the `hide_ui` parts past `PART_HUD`; `CAP_COMPOSER` for rounded, faded and smoothed shapes); a session from `Session.open_self` needs the frame hook. `Session.text_size` of the game's own font (`Shape.font` 0) needs the game's thread, so only `open_self` can make it, from a callback of a native in-game module.
- `bwr_picture_read`, `bwr_picture_release`: `picture_read`, which copies the pixels out and releases them; it needs no session, no running game and no in-game DLL.
- `bwr_events_subscribe`, `bwr_events_poll`: `Session.events_subscribe`, `events_poll` (`CAP_EVENTS`).
- `bwr_sound_set`, `bwr_sound_play`, `bwr_sound_stop`, `bwr_sound_rule`: `Session.sound_set`, `sound_play`, `sound_stop`, `sound_rule` (`CAP_SOUND`; `sound_rule` and the `EVENT_GAME_SOUND` event need `CAP_GAME_SOUNDS`).
- `bwr_input_capture`, `bwr_input_poll`, `bwr_input_text`: `Session.input_capture`, `input_poll`, `input_text`, which take the player's input for any session of `CAP_SCREEN`.
- `bwr_chat_capture`, `bwr_chat_next`: `Session.chat_capture`, `chat_next`. They need a session from `Session.open_self` in a module running inside the game (`CAP_CHAT` says so beforehand); any other session raises `UnsupportedError`.
- `bwr_set_frame_callback`, `bwr_set_loop_callback`, `bwr_set_input_callback`, `bwr_set_render_callback`: no wrapper. They register C function pointers that the game thread calls (`CAP_CALLBACKS`), so they belong to a native in-game module; `abi.SIGNATURES` has their prototypes for ctypes callbacks.

A failed call raises `NativeCallError`, as one of its subclasses where the status says what to do: `GameExitedError` (the game ended), `CallFailedError` (failed for a reason outside the caller; trying again may work), `UnsupportedError` (this session, game or system cannot do it), `NoInGameDllError` (the game runs no in-game DLL of this build) and `OtherGameError` (`Session.start_game` found another StarCraft running).
The other statuses (`STATUS_BUSY`, `STATUS_INVALID`, `STATUS_TIMEOUT`, `STATUS_INSTALL_FAILED`, `STATUS_UNSUPPORTED_BUILD`) raise `NativeCallError` itself: read its `status`.
"""

from __future__ import annotations

import ctypes
import sys
import time
from collections.abc import Callable, Iterable, Mapping, Sequence
from pathlib import Path
from typing import Any, NamedTuple

from . import _win32
from ._arch import NATIVE_ARCH, PYTHON_IS_64BIT, checkout_abi_directory, executable_arch, process_arch
from .errors import (CallFailedError, GameExitedError, LaunchError, NativeCallError, NativeLibraryError, NoInGameDllError, OtherGameError,
                     UnsupportedError)

try:
    from . import _native as abi
except ImportError as error:
    raise ImportError("bwrapi._native is missing: run `cargo xtask build` in the repository to generate the ABI 1.0 binding "
                          "(`cargo xtask test` and `package` generate it too)") from error


_BAD_IMAGE_FORMAT = 193


def _package_file(arch: str, name: str) -> Path:
    packaged = Path(__file__).resolve().parent / "bin" / arch / name
    checkout = checkout_abi_directory(arch)
    if not packaged.is_file() and checkout is not None and (checkout / name).is_file():
        return checkout / name
    return packaged


def dll_path(arch: str = NATIVE_ARCH) -> Path:
    """The `bwrapi.dll` of bit width `arch` ("x64" or "x86") this package ships, or in a source checkout the one `cargo xtask build` built."""
    return _package_file(arch, "bwrapi.dll")


def injector_path(arch: str = NATIVE_ARCH) -> Path:
    """The `bwrapi-inject.exe` of bit width `arch` that ships with `dll_path(arch)`: `bwrapi-inject <pid> <dll> [export]` loads a DLL of that width into a game of that width, as `inject` does."""
    return _package_file(arch, "bwrapi-inject.exe")


def load(path: str | Path | None = None) -> ctypes.CDLL:
    """Loads `bwrapi.dll` (by default `dll_path()`) and applies the ABI signatures; raises `NativeLibraryError` when it cannot load or its ABI major differs from this binding's."""
    if sys.platform != "win32":
        raise NativeLibraryError("bwrapi.native works only on Windows: bwrapi.dll is a Windows library")
    if not PYTHON_IS_64BIT:
        raise NativeLibraryError("bwrapi.native needs 64-bit Python: this Python is 32-bit. Install the 64-bit Python 3.11 or later; "
                                 "it reads and starts x86 and x64 games alike")
    target = path or dll_path()
    try:
        with _win32.no_error_dialogs():
            library = ctypes.CDLL(str(target))
    except OSError as error:
        hint = ": it must be an x64 DLL like this 64-bit Python" if error.winerror == _BAD_IMAGE_FORMAT else ""
        raise NativeLibraryError(f"cannot load {target}: {error}{hint}") from error
    try:
        version = library.bwr_abi_version
        version.restype, version.argtypes = abi.SIGNATURES["bwr_abi_version"]
        major, minor = divmod(int(version()), 1 << 16)
    except AttributeError as error:
        raise NativeLibraryError(f"{target} has no bwr_abi_version: it is not a bwrapi.dll") from error
    if major != abi.ABI_MAJOR:
        raise NativeLibraryError(f"{target} implements C ABI {major}.{minor} but this package is built for "
                                 f"C ABI {abi.ABI_MAJOR}.x: use the bwrapi.dll that ships with this package version")
    for name, (restype, argtypes) in abi.SIGNATURES.items():
        try:
            function = getattr(library, name)
        except AttributeError as error:
            raise NativeLibraryError(f"{target} lacks the C ABI {abi.ABI_MAJOR}.x function {name}") from error
        function.restype = restype
        function.argtypes = argtypes
    return library


_WAIT_SLICE_MS = 200
_TABLES = frozenset(name for name, kind in abi.Frame._fields_ if hasattr(kind, "contents"))


def _bytes(value: str | bytes | None, capacity: int | None = None) -> bytes | None:
    if value is None:
        return None
    data = value.encode() if isinstance(value, str) else value
    if capacity is not None and len(data) >= capacity:
        raise ValueError(f"text of {len(data)} bytes does not fit the {capacity - 1} bytes of its field")
    return data


def inject(pid: int, module: str | Path | None = None, export_name: str | None = None, lib: ctypes.CDLL | None = None) -> None:
    """Puts a DLL into the running game `pid` through a window hook, loading `bwrapi.dll` with `load()` unless `lib` is given.

    Without `export_name` it loads the in-game `bwrapi.dll` alone (`module`: the file to load, None for the one `lib` is) and returns once its frame hook is installed. With `export_name` it loads the DLL `module`, whose hook procedure of that name runs on the game thread; the `bwrapi.dll` beside it is loaded first.
    Raises `CallFailedError` when the load fails; the game window may not exist yet, so a caller may retry.
    """
    lib = lib or load()
    status = lib.bwr_inject(pid, _bytes(None if module is None else str(module)), _bytes(export_name))
    if status != abi.STATUS_OK:
        raise _failure(lib, status, None)


class RunningGame(NamedTuple):
    """A StarCraft process from `games`: `bits` is 64 or 32 (0 when the system does not let this process query the game), `in_game_dll` whether the in-game DLL of this build runs in it and `window` the game window's handle (0 while it has none)."""

    pid: int
    bits: int
    in_game_dll: bool
    window: int


def games(lib: ctypes.CDLL | None = None) -> list[RunningGame]:
    """Returns the running StarCraft processes (`StarCraft.exe`, either width, a build `Session.open` refuses included), loading `bwrapi.dll` with `load()` unless `lib` is given.

    It needs no session. A program done with a game ends the process by its `pid` with the system's own call; the ABI has none.
    """
    lib = lib or load()
    capacity = 8
    while True:
        rows = (abi.RunningGame * capacity)()
        count = ctypes.c_uint32()
        status = lib.bwr_games(rows, capacity, ctypes.sizeof(abi.RunningGame), ctypes.byref(count))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        if count.value <= capacity:
            return [RunningGame(row.pid, row.bits, bool(row.in_game_dll), row.window) for row in rows[: count.value]]
        capacity = count.value


def picture_read(game: str | Path | None, kind: int, ids: Iterable[int], max_side: int = 0, flags: int = 0, lib: ctypes.CDLL | None = None) -> list[GamePicture]:
    """Returns the game's own pictures `ids` of the `GAME_IMAGE_*` `kind` (an id as `Session.image_game` takes it) as `GamePicture`s, in the order of `ids`, read from the data of the game install `game` (the game's executable or its install folder; None: this process's executable), loading `bwrapi.dll` with `load()` unless `lib` is given.

    The pictures are the HD art `image_game` draws, at least `max_side` pixels on the longer side where the data has it, or with `IMAGE_FLAG_SD` the SD art, scaled down to `max_side` (0: as the data holds them); `flags` takes `IMAGE_FLAG_TINT` and `IMAGE_FLAG_SD`. It needs no session, no running game and no in-game DLL, and reads the data in this thread: some milliseconds for the command icons, tens for unit pictures, so read many of one kind in one call. A picture the data cannot give comes with its own `status`; `CallFailedError` when the data cannot be opened.
    """
    lib = lib or load()
    wanted = [int(id) for id in ids]
    id_array = (ctypes.c_uint32 * len(wanted))(*wanted)
    pictures = ctypes.POINTER(abi.Pictures)()
    status = lib.bwr_picture_read(_bytes(None if game is None else str(game)), kind, id_array, len(wanted), max_side, flags, ctypes.byref(pictures))
    if status != abi.STATUS_OK:
        raise _failure(lib, status, None)
    try:
        read = pictures.contents
        base = ctypes.cast(read.pictures, ctypes.c_void_p).value or 0
        out = []
        for index in range(read.count):
            picture = abi.Picture.from_address(base + index * read.picture_size)
            rgba = ctypes.string_at(picture.rgba, picture.width * picture.height * 4) if picture.rgba else b""
            out.append(GamePicture(picture.id, picture.status, picture.width, picture.height, rgba))
        return out
    finally:
        lib.bwr_picture_release(pictures)


def column(table: ctypes.Structure, name: str) -> ctypes.Array | None:
    """Returns column `name` of a frame table as a ctypes array of `table.rows` elements over the frame's memory (no copy), or None when the column is NULL.

    `memoryview(column)` and `numpy.frombuffer` read it too. It is valid only while the frame lease is held.
    """
    pointer = getattr(table, name)
    if not pointer:
        return None
    return (pointer._type_ * table.rows).from_address(ctypes.addressof(pointer.contents))


class ChatLine(NamedTuple):
    """A chat line from `Session.chat_next`: `kind` is `CHAT_SENT` or `CHAT_RECEIVED`, `player` the game player number of a received line (`UINT32_MAX` for a sent one)."""

    kind: int
    player: int
    text: str


class Outcome(NamedTuple):
    """How a command or request stands: `state` is a `RESULT_*` value, `frame_hint` the game frame the game gave and `message` the reason when it is neither pending nor `RESULT_OK` (empty otherwise)."""

    state: int
    frame_hint: int
    message: str


class MatchPlayer(NamedTuple):
    """A player of `Session.match_start`: `kind` is `SLOT_HUMAN`, `SLOT_COMPUTER` or `SLOT_OBSERVER`, `slot` the player slot (0 to 7) or the observer slot (0 to 3), `network_id` a person's network id, its relay slot (0 to 7 for a player, 8 plus the observer slot for an observer), `race` the `RACE_*` and `name` a person's name (1 to 24 UTF-8 bytes)."""

    kind: int
    slot: int
    network_id: int = 0
    race: int = abi.RACE_RANDOM
    name: str = ""


class GamePicture(NamedTuple):
    """A picture of `picture_read`:`id` as asked for, `status` `STATUS_OK` or why the game's data could not give it (`STATUS_INVALID`: it holds no picture of the id; `STATUS_FAILED`: it could not give it), and for `STATUS_OK` its `width` and `height` and `rgba`, `width * height` pixels of R, G, B, A bytes, the top row first, straight alpha (`b""` otherwise)."""

    id: int
    status: int
    width: int
    height: int
    rgba: bytes


class Request:
    """A request the game thread runs (a lobby, menu, file, save or config call); one runs at a time per game. A command id of `Session.submit` reads the same way through `Session.result_poll`."""

    __slots__ = ("session", "id")

    def __init__(self, session: Session, id: int) -> None:
        self.session = session
        self.id = id

    def poll(self) -> Outcome:
        """Returns the request's outcome now, without waiting; `state` is `RESULT_PENDING` while it runs."""
        return self.session.result_poll(self.id)

    def wait(self, timeout_ms: int | None = None) -> Outcome:
        """Waits up to `timeout_ms` milliseconds (None: no limit) and returns the outcome, still `RESULT_PENDING` when the request has not ended; see `Session.result_wait`."""
        return self.session.result_wait(self.id, timeout_ms)


class _ReleasedFrame:
    __slots__ = ()

    def __getattr__(self, name: str) -> Any:
        raise ValueError("the frame lease is released: read its tables only while the lease is held")


_RELEASED = _ReleasedFrame()


class FrameLease:
    """One frame, held until `release()` or the end of a `with` block.

    A table reads by its `abi.Frame` field name (`lease.units`, `lease.players`) and is None when the frame does not carry its source; header fields (`game_frame`, `local_player`, `sources`) read as plain values. `lease.frame` is the raw `abi.Frame`.
    After the release every field read raises `ValueError`. Tables and the columns already read from them point into the game's frame memory and cannot be told: do not use them after the lease is released.
    """

    __slots__ = ("_lib", "_pointer", "frame")

    def __init__(self, lib: ctypes.CDLL, pointer: ctypes._Pointer) -> None:
        self._lib = lib
        self._pointer = None
        self.frame = pointer.contents
        self._pointer = pointer

    def __getattr__(self, name: str) -> Any:
        value = getattr(self.frame, name)
        if name in _TABLES:
            return value.contents if value else None
        return value

    def release(self) -> None:
        """Releases the frame; calling it again does nothing."""
        pointer, self._pointer = self._pointer, None
        if pointer is not None:
            self.frame = _RELEASED
            self._lib.bwr_release(pointer)

    def __enter__(self) -> FrameLease:
        return self

    def __exit__(self, *_exception: object) -> None:
        self.release()

    def __del__(self) -> None:
        self.release()


class Session:
    """A connection to one running game, used from one thread at a time; without the in-game DLL, reads go straight to the game's memory.

    A failed call raises `NativeCallError` (or a subclass) with its status and message. `handle` and `lib` give the raw session pointer and library for the calls this class does not wrap.
    """

    __slots__ = ("lib", "_handle")

    def __init__(self, lib: ctypes.CDLL, handle: ctypes.c_void_p) -> None:
        self.lib = lib
        self._handle: ctypes.c_void_p | None = handle

    @classmethod
    def open(cls, pid: int, lib: ctypes.CDLL | None = None) -> Session:
        """Opens a session on the running game with process id `pid`, loading `bwrapi.dll` with `load()` unless `lib` is given.

        Raises `GameExitedError` when no process has the id, `CallFailedError` when the process cannot be opened and `NativeCallError` (`STATUS_UNSUPPORTED_BUILD`) when it is not a supported game build.
        """
        lib = lib or load()
        handle = ctypes.c_void_p()
        status = lib.bwr_open(pid, ctypes.byref(handle))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        return cls(lib, handle)

    @classmethod
    def open_self(cls, lib: ctypes.CDLL | None = None) -> Session:
        """Opens a session on the game this process runs inside, for the calls that only a module inside the game can make: `chat_capture` and `chat_next`, the game's own font in `text_size`, and the frame, loop, input and render callbacks of the native library.

        Call it from a module injected into the game. Raises `NativeCallError` (`STATUS_UNSUPPORTED_BUILD`) when this process is not a supported game build; in a game without the frame hook it opens, and the calls that need it raise `UnsupportedError` (`capabilities` says which work).
        """
        lib = lib or load()
        handle = ctypes.c_void_p()
        status = lib.bwr_open_self(ctypes.byref(handle))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        return cls(lib, handle)

    @classmethod
    def open_with_commands(cls, pid: int, timeout: float, lib: ctypes.CDLL | None = None, interval: float = 0.1,
                           between: Callable[[], None] | None = None) -> Session:
        """Opens a session on game `pid` once its in-game DLL takes commands, polling every `interval` seconds for up to `timeout` seconds.

        `between` runs after each try that did not succeed and may raise to stop waiting. Only `CallFailedError` of the open is tried again. Raises at once `GameExitedError` when the game ended, `UnsupportedError` or `NativeCallError` (`STATUS_UNSUPPORTED_BUILD`) when the process cannot be a supported game, `NativeCallError` (`STATUS_INSTALL_FAILED`) when the DLL's install failed and `NoInGameDllError` when the DLL is of another build than this program, with the reason; `TimeoutError` at the deadline.
        """
        lib = lib or load()
        deadline = time.monotonic() + timeout
        last_error = ""
        while True:
            try:
                session = cls.open(pid, lib)
            except CallFailedError as error:
                last_error = str(error)
            else:
                ready = False
                try:
                    ready = bool(session.capabilities() & abi.CAP_COMMANDS)
                finally:
                    if not ready:
                        session.close()
                if ready:
                    return session
            if between is not None:
                between()
            if time.monotonic() >= deadline:
                detail = f": {last_error}" if last_error else ""
                raise TimeoutError(f"the in-game DLL took no commands in StarCraft process {pid} within {timeout:.0f} seconds{detail}")
            time.sleep(interval)

    @classmethod
    def attach(cls, pid: int, timeout: float = 30.0, lib: ctypes.CDLL | None = None, interval: float = 0.1) -> Session:
        """Opens a session on the running game `pid` that takes commands: puts the package's `bwrapi.dll` of the game's bit width into the game when it is not there, and waits up to `timeout` seconds for it to install.

        The game window must exist, so the injection is retried every `interval` seconds while it fails with `CallFailedError`; the last one is raised at the deadline. Raises any other `NativeCallError` at once, and `TimeoutError` when the DLL does not come up in time.
        """
        lib = lib or load()
        deadline = time.monotonic() + timeout
        try:
            arch = process_arch(pid)
        except LaunchError:
            arch = NATIVE_ARCH  # a process that cannot be opened is out of reach for the injection too, which says why
        module = None if arch == NATIVE_ARCH else dll_path(arch)
        while True:
            try:
                inject(pid, module, None, lib)
                break
            except CallFailedError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(interval)
        return cls.open_with_commands(pid, max(deadline - time.monotonic(), 0.0), lib, interval)

    @staticmethod
    def start_game(executable: str, arguments: str | None = None, directory: str | None = None, bwrapi: str | None = None, *,
                   environment: Mapping[str, str] | None = None, other_instances: bool = False,
                   lib: ctypes.CDLL | None = None) -> int:
        """Starts the game at `executable` with `bwrapi` loaded before the game's code runs, and returns its process id.

        `arguments` is the command line after the executable: None gives the game `-launch`, which a game that Battle.net did not start needs (it ends within seconds without), and a string, the empty one among them, is used as it is.
        `bwrapi` is the `bwrapi.dll` of the game's pointer width (None: the one `load()` loads for a game of this process's width, the package's file of the game's width for the other).
        `environment` adds variables to the game's environment (a variable of this process with the same name, in any case, is replaced): `BWAPI_CONFIG_<SECTION>__<KEY>` gives each game its own settings. `other_instances` closes the single-instance event of the games already running this executable, so another can start; without it a start beside a running StarCraft is refused.
        Raises `OtherGameError` without starting anything when another StarCraft is running and `other_instances` is False, and `CallFailedError` when the game cannot be started or loaded, with the Windows error as the message.
        """
        lib = lib or load()
        if bwrapi is None and (arch := executable_arch(Path(executable))) != NATIVE_ARCH:
            bwrapi = str(dll_path(arch))
        block = b"".join(f"{name}={value}".encode() + b"\0" for name, value in environment.items()) + b"\0" if environment else None
        options = abi.StartOptions(size=ctypes.sizeof(abi.StartOptions), flags=abi.START_FLAG_OTHER_INSTANCES if other_instances else 0,
                                   executable=_bytes(executable), arguments=_bytes(arguments), directory=_bytes(directory),
                                   bwrapi=_bytes(bwrapi), environment=block)
        pid = ctypes.c_uint32()
        status = lib.bwr_start(ctypes.byref(options), ctypes.byref(pid))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        return pid.value

    @property
    def handle(self) -> ctypes.c_void_p:
        """The native session pointer for `lib` calls this class does not wrap; raises `ValueError` once the session is closed."""
        if self._handle is None:
            raise ValueError("the session is closed")
        return self._handle

    def close(self) -> None:
        """Closes the session; calling it again does nothing."""
        handle, self._handle = self._handle, None
        if handle is not None:
            self.lib.bwr_close(handle)

    def __enter__(self) -> Session:
        return self

    def __exit__(self, *_exception: object) -> None:
        self.close()

    def __del__(self) -> None:
        if getattr(self, "_handle", None) is not None:
            self.close()

    def _check(self, status: int) -> None:
        if status != abi.STATUS_OK:
            raise _failure(self.lib, status, self._handle)

    def _request(self, call: Callable[..., int], *arguments: Any) -> Request:
        request = ctypes.c_uint64()
        self._check(call(self.handle, *arguments, ctypes.byref(request)))
        return Request(self, request.value)

    def subscribe(self, sources: int) -> None:
        """Selects the `SOURCE_*` bits that `acquire` reads."""
        self._check(self.lib.bwr_subscribe(self.handle, sources))

    def step(self, timeout_ms: int) -> bool:
        """Waits up to `timeout_ms` milliseconds for a game frame newer than the last acquired one.

        Returns False on timeout and when no match runs; raises `GameExitedError` when the game process is gone and `ValueError` for a negative `timeout_ms`. The wait runs in short slices, so Ctrl+C ends it.
        """
        if timeout_ms < 0:
            raise ValueError("timeout_ms must not be negative")
        remaining = timeout_ms
        while True:
            slice_ms = min(remaining, _WAIT_SLICE_MS)
            status = self.lib.bwr_step(self.handle, slice_ms)
            if status == abi.STATUS_OK:
                return True
            if status == abi.STATUS_NOT_IN_GAME:
                return False
            if status != abi.STATUS_TIMEOUT:
                raise _failure(self.lib, status, self._handle)
            remaining -= slice_ms
            if remaining <= 0:
                return False

    def acquire(self) -> FrameLease | None:
        """Reads the subscribed sources into a `FrameLease`, or returns None when no match runs.

        Raises `GameExitedError` when the game process is gone; `STATUS_TIMEOUT` means the frame could not be read just now, so call again.
        """
        return self._lease(self.lib.bwr_acquire)

    def acquire_last(self) -> FrameLease | None:
        """Reads the last frame of the match that ended last into a `FrameLease` (held and released as `acquire`'s), or returns None before any match ended.

        `players.victory`, `players.left_game` and the scores and `game.local_result` stay readable there, `game_frame` is the match's length and `match_id` names it. It carries the tables of the sources the game published then, which are those readers had subscribed to: `subscribe` them before the match ends. The tables read once per match (terrain to triggers) are not kept.
        Needs a session from `open`; `NoInGameDllError` without the in-game DLL, `UnsupportedError` for an `open_self` session.
        """
        return self._lease(self.lib.bwr_acquire_last)

    def _lease(self, call: Callable[..., int]) -> FrameLease | None:
        pointer = ctypes.POINTER(abi.Frame)()
        status = call(self.handle, ctypes.byref(pointer))
        if status == abi.STATUS_OK:
            return FrameLease(self.lib, pointer)
        if status == abi.STATUS_NOT_IN_GAME:
            return None
        raise _failure(self.lib, status, self._handle)

    def submit(self, commands: abi.Command | Sequence[abi.Command]) -> list[int]:
        """Queues one `abi.Command` (build it with `abi.command_<kind>(...)`) or a sequence of them and returns their ids in order, for `result_poll`.

        Needs the in-game DLL in the game (`NoInGameDllError` without it). No commands is refused (`NativeCallError` with `STATUS_INVALID`).
        """
        if isinstance(commands, abi.Command):
            commands = [commands]
        count = len(commands)
        queued = (abi.Command * count)(*commands)
        ids = (ctypes.c_uint64 * count)()
        self._check(self.lib.bwr_submit(self.handle, queued, count, ctypes.sizeof(abi.Command), ids))
        return list(ids)

    def result_poll(self, id: int) -> Outcome:
        """Returns the outcome of a command id from `submit` or a request id now, without waiting: `state` is a `RESULT_*` value (`RESULT_EXPIRED` once the game dropped the id from its history) and `message` says why it is not `RESULT_OK`."""
        result = abi.Result(size=ctypes.sizeof(abi.Result))
        self._check(self.lib.bwr_result_poll(self.handle, id, ctypes.byref(result)))
        return self._outcome(id, result)

    def result_wait(self, id: int, timeout_ms: int | None = None) -> Outcome:
        """Waits up to `timeout_ms` milliseconds (None: no limit) for the id to end and returns its outcome, still `RESULT_PENDING` when it has not. The wait runs in short slices, so Ctrl+C ends it.

        `RESULT_OK` of a request means its effect shows in the game; of a command, that the game's command functions ran. A negative `timeout_ms` raises `ValueError`.
        """
        if timeout_ms is not None and timeout_ms < 0:
            raise ValueError("timeout_ms must not be negative")
        remaining = timeout_ms
        while True:
            result = abi.Result(size=ctypes.sizeof(abi.Result))
            slice_ms = _WAIT_SLICE_MS if remaining is None else min(remaining, _WAIT_SLICE_MS)
            status = self.lib.bwr_result_wait(self.handle, id, slice_ms, ctypes.byref(result))
            if status not in (abi.STATUS_OK, abi.STATUS_TIMEOUT):
                self._check(status)
            if remaining is not None:
                remaining -= slice_ms
            if result.state != abi.RESULT_PENDING or remaining == 0:
                return self._outcome(id, result)

    def result_message(self, id: int) -> str:
        """Returns why the command or request `id` did not end `RESULT_OK`; empty while it runs or when it succeeded."""
        length = ctypes.c_uint32()
        self._check(self.lib.bwr_result_message(self.handle, id, None, 0, ctypes.byref(length)))
        text = ctypes.create_string_buffer(length.value + 1)
        self._check(self.lib.bwr_result_message(self.handle, id, text, len(text), ctypes.byref(length)))
        return text.value.decode(errors="replace")

    def _outcome(self, id: int, result: abi.Result) -> Outcome:
        failed = result.state not in (abi.RESULT_PENDING, abi.RESULT_OK, abi.RESULT_EXPIRED)
        return Outcome(result.state, result.frame_hint, self.result_message(id) if failed else "")

    def stage(self) -> abi.Stage:
        """Returns the `abi.Stage` the game is in (starting up, in its menus, loading, in a match)."""
        stage = abi.Stage(size=ctypes.sizeof(abi.Stage))
        self._check(self.lib.bwr_stage(self.handle, ctypes.byref(stage)))
        return stage

    def capabilities(self) -> int:
        """Returns the `CAP_*` bits of what this session can do now: `CAP_COMMANDS` (the game runs the in-game DLL of this build: commands, requests, results), `CAP_CALLBACKS` and `CAP_CHAT` (`chat_capture`, `chat_next`) for a session from `open_self` in a process that runs the frame hook, `CAP_SCREEN` (drawing and input capture: the game runs the in-game DLL), `CAP_SCREEN_PARTS` (`tint_ui`, `tint_units`, `cursor_scale`, `cursor_read`, `world_height`, `target_read` and the `hide_ui` parts past `PART_HUD`), `CAP_COMPOSER` (rounded, faded and smoothed shapes), `CAP_EVENTS` (`events_subscribe`, `events_poll`), `CAP_SOUND` (`sound_set`, `sound_play`), `CAP_GAME_SOUNDS` (`sound_rule`, `EVENT_GAME_SOUND`), `CAP_EVERY_FRAME`, `CAP_RELAY` and `CAP_LAN_TUNNEL`. A game still loading the DLL gains bits later.

        Raises `NativeCallError` with `STATUS_INSTALL_FAILED` when the DLL could not install and `NoInGameDllError` when it is of another build than this program.
        """
        capabilities = ctypes.c_uint64()
        self._check(self.lib.bwr_capabilities(self.handle, ctypes.byref(capabilities)))
        return capabilities.value

    def lobby_create(self, mode: int, map: str | None = None, game_type: int = abi.GAME_TYPE_MELEE, race: int = abi.RACE_RANDOM, game: str | None = None,
                     password: str | None = None, visibility: int = abi.VISIBILITY_PUBLIC, turn_rate: int = 0) -> Request:
        """Opens a lobby of `mode` (a `LOBBY_*` value), waits there, and returns the `Request` that ends once the lobby shows.

        `map` is the path as `bwapi.ini` writes it (None when joining); `race` is a `RACE_*` value (`RACE_ZERG`, `RACE_TERRAN`, `RACE_PROTOSS` or `RACE_RANDOM`, BWAPI's numbers); `game` is the game to join or the name a Battle.net host gives its game; `password`, `visibility` and `turn_rate` (0 takes the screen's) are a Battle.net host's.
        """
        config = abi.LobbyConfig(size=ctypes.sizeof(abi.LobbyConfig), mode=mode, game_type=game_type, race=race,
                                 map=_bytes(map or "", 512), game=_bytes(game or "", 128), password=_bytes(password or "", 128),
                                 visibility=visibility, turn_rate=turn_rate)
        return self._request(self.lib.bwr_lobby_create, ctypes.byref(config))

    def lobby_set_slot(self, slot: int, kind: int, race: int) -> Request:
        """Changes slot `slot` (0 to 7 the player slots, 8 to 11 the observer slots) of the open lobby to `kind` (`SLOT_HUMAN` for the local player's slot, `lobby_read().local_slot` or slot 0 in a single player game; `SLOT_COMPUTER`, `SLOT_CLOSED`, or for a network lobby's host `SLOT_OPEN`, for the other player slots; for a network lobby's host `SLOT_OPEN` or `SLOT_CLOSED` for an observer slot) with `race`, and returns its `Request`. A player who sits in a slot the host changes leaves the lobby."""
        config = abi.LobbySlot(size=ctypes.sizeof(abi.LobbySlot), kind=kind, race=race)
        return self._request(self.lib.bwr_lobby_set_slot, slot, ctypes.byref(config))

    def lobby_move(self, from_slot: int, to_slot: int) -> Request:
        """Moves the player in slot `from_slot` to slot `to_slot` of the open network lobby and returns its `Request`: the host swaps any two slots; a joined player moves itself between a player slot and an observer slot, to the slot the host gives it."""
        return self._request(self.lib.bwr_lobby_move, from_slot, to_slot)

    def lobby_start(self) -> Request:
        """Starts the game of the open lobby and returns its `Request`."""
        return self._request(self.lib.bwr_lobby_start)

    def lobby_cancel(self) -> Request:
        """Backs out of the open lobby; unlike the other requests it is taken while another runs and ends that one."""
        return self._request(self.lib.bwr_lobby_cancel)

    def lobby_read(self) -> abi.Lobby:
        """Returns the `abi.Lobby`: the open lobby's state, the kind of each of the 12 slots (8 player, then 4 observer slots), the race of each player slot, and the local player's slot."""
        lobby = abi.Lobby(size=ctypes.sizeof(abi.Lobby))
        self._check(self.lib.bwr_lobby_read(self.handle, ctypes.byref(lobby)))
        return lobby

    def match_start(self, map: str, players: Sequence[MatchPlayer], local_network_id: int, *, game_type: int = abi.GAME_TYPE_MELEE,
                    game_subtype: int = 1, seed: int = 0, turn_rate: int = 0, latency: int = 0, game: str | None = None) -> Request:
        """Starts a network match from the menus without the lobby and returns the `Request` that ends once the match runs.

        Every game of the match takes the same arguments but its own `local_network_id`, the network id of its person among `players`; a match of more than one person needs `CAP_RELAY`. `map` is the path as `bwapi.ini` writes it, `seed` the match's seed, `turn_rate` 1 to 24 (0 takes 24), `latency` 0 low, 1 high, 2 extra high, `game` the game's name (less than 24 bytes).
        """
        names = [_bytes(player.name, 25) for player in players]
        rows = (abi.MatchPlayer * max(len(players), 1))()
        for row, player, name in zip(rows, players, names):
            row.kind, row.slot, row.network_id, row.race, row.name = player.kind, player.slot, player.network_id, player.race, name
        config = abi.MatchConfig(size=ctypes.sizeof(abi.MatchConfig), game_type=game_type, game_subtype=game_subtype, seed=seed & 0xFFFFFFFF,
                                 turn_rate=turn_rate, latency=latency, local_network_id=local_network_id, player_count=len(players),
                                 map=_bytes(map, 512), game=_bytes(game or "", 24), players=rows, player_size=ctypes.sizeof(abi.MatchPlayer))
        return self._request(self.lib.bwr_match_start, ctypes.byref(config))

    def menu_read(self) -> list[abi.MenuControl]:
        """Returns the game's open menu screens as a sequence of `abi.MenuControl`, each screen's row (`MENU_FLAG_SCREEN` in `flags`) followed by its controls; read from the game's memory."""
        row_size = ctypes.sizeof(abi.MenuControl)
        while True:
            count = ctypes.c_uint32()
            self._check(self.lib.bwr_menu_read(self.handle, None, 0, row_size, ctypes.byref(count)))
            rows = (abi.MenuControl * count.value)()
            total = ctypes.c_uint32()
            self._check(self.lib.bwr_menu_read(self.handle, rows, count.value, row_size, ctypes.byref(total)))
            if total.value <= count.value:
                return rows[: total.value]

    def menu_entry(self, screen: str, id: int, index: int) -> str:
        """Returns the text of entry `index` of the list or combo box `id` of the open screen `screen`; raises `CallFailedError` when the screen is closed, has no such control or the control has no such entry."""
        length = ctypes.c_uint32(0)
        self._check(self.lib.bwr_menu_entry(self.handle, _bytes(screen), id, index, None, 0, ctypes.byref(length)))
        text = ctypes.create_string_buffer(length.value + 1)
        self._check(self.lib.bwr_menu_entry(self.handle, _bytes(screen), id, index, text, len(text), ctypes.byref(length)))
        return text.value.decode(errors="replace")

    def menu_press(self, screen: str, id: int) -> Request:
        """Presses control `id` of the open screen `screen`; the request ends `RESULT_OK` once the press was sent."""
        return self._request(self.lib.bwr_menu_press, _bytes(screen), id)

    def menu_select(self, screen: str, id: int, index: int) -> Request:
        """Picks entry `index` of the list or combo box `id` of the open screen `screen`; the request ends `RESULT_OK` once the choice was sent."""
        return self._request(self.lib.bwr_menu_select, _bytes(screen), id, index)

    def key(self, key: int, action: int = abi.KEY_PRESS) -> None:
        """Posts keyboard input to the game window: `key` is a virtual-key code (the UTF-16 code unit for `KEY_CHAR`) and `action` a `KEY_*` value, with `KEY_SHIFT`, `KEY_CONTROL` or `KEY_ALT` or-ed in for a modifier. Works from any process on any game; only a modifier needs the in-game DLL (without it the call raises `NoInGameDllError`). Raises `CallFailedError` while the game has no window yet."""
        self._check(self.lib.bwr_key(self.handle, key, action))

    def mouse(self, x: int, y: int, action: int) -> None:
        """Puts the mouse event `action` (a `MOUSE_*` value, with `MOUSE_SHIFT`, `MOUSE_CONTROL` or `MOUSE_ALT` or-ed in) at game screen pixel (`x`, `y`); needs the in-game DLL."""
        self._check(self.lib.bwr_mouse(self.handle, x, y, action))

    def draw(self, shapes: Sequence[abi.Shape] = (), *, text: str | bytes = b"", pixels: bytes = b"", colors: int = abi.COLORS_RGBA,
             text_colors: Sequence[int] = (), resolution: int = abi.RESOLUTION_GAME) -> None:
        """Shows `shapes` (`abi.Shape`, drawn in order) over the game screen until the next `draw`, which replaces them; no shapes clears the session's drawing.

        A text shape names its UTF-8 bytes in `text` by `data_offset` and `data_len`, an image shape its RGBA bytes in `pixels`. `colors` says what `Shape.color` holds (`COLORS_RGBA` or `COLORS_PALETTE`); `text_colors` (up to 32) are the RGBA of the text color codes for `COLORS_RGBA`. `resolution` is `RESOLUTION_GAME` (the 480-row game screen, BWAPI's pixels) or `RESOLUTION_RENDER` (the pixels the game renders in, where the shape columns beyond BWAPI's apply; see `abi.Shape`). A list with a kind, coordinates or column value the DLL does not accept is refused whole (`NativeCallError`, `STATUS_INVALID`; the message names the shape and column).
        Needs the in-game DLL in the game (`CAP_SCREEN`): a session from `open` draws from outside the game, one from `open_self` needs the frame hook; otherwise the call raises `NoInGameDllError` or `UnsupportedError`.
        """
        text_data, pixel_data = _bytes(text), bytes(pixels)
        drawing = abi.DrawList(size=ctypes.sizeof(abi.DrawList), count=len(shapes), shapes=(abi.Shape * len(shapes))(*shapes),
                               shape_size=ctypes.sizeof(abi.Shape), text=text_data, text_bytes=len(text_data), colors=colors,
                               pixel_bytes=len(pixel_data), resolution=resolution)
        drawing.text_colors[: len(text_colors)] = list(text_colors)
        if pixel_data:
            drawing.pixels = (ctypes.c_uint8 * len(pixel_data)).from_buffer_copy(pixel_data)
        self._check(self.lib.bwr_draw(self.handle, ctypes.byref(drawing)))

    def render_wait(self, timeout_ms: int) -> int | None:
        """Waits up to `timeout_ms` milliseconds for the game to draw a screen update this call has not returned for and returns the game's count of screen updates, or None when none came: a session from `open` draws in step with the screen by calling it, then `draw`.

        Raises `ValueError` for a negative `timeout_ms`; the game's own thread cannot call it (`STATUS_INVALID`).
        """
        if timeout_ms < 0:
            raise ValueError("timeout_ms must not be negative")
        count = ctypes.c_uint64()
        status = self.lib.bwr_render_wait(self.handle, timeout_ms, ctypes.byref(count))
        if status == abi.STATUS_TIMEOUT:
            return None
        self._check(status)
        return count.value

    def image_set(self, image: int, width: int = 0, height: int = 0, pixels: bytes | None = None, flags: int = 0) -> None:
        """Sets image number `image` of this session to `width` by `height` RGBA pixels (4 bytes each, top row first), for the `SHAPE_SPRITE` shapes of its lists; the sprites draw it once it is ready (`image_state`). The alpha is not multiplied into the colors unless `flags` has `IMAGE_FLAG_PREMULTIPLIED`; `IMAGE_FLAG_NEAREST` is the other `IMAGE_*` bit. The pixels are copied before the call returns.

        Setting a number again replaces the image; no or empty `pixels` removes it, and closing the session removes all of its images. Raises `ValueError` when `pixels` is not `width * height * 4` bytes. Same sessions as `draw`.
        """
        data = bytes(pixels) if pixels else None
        if data is not None and len(data) != width * height * 4:
            raise ValueError(f"{len(data)} bytes are not the {width} by {height} pixels of 4 bytes that were named")
        self._check(self.lib.bwr_image_set(self.handle, image, width, height, data, flags))

    def image_share(self, image: int, handle: int, flags: int = 0) -> None:
        """Makes image number `image` the Direct3D 11 texture another process shares by `handle`, an NT handle of `IDXGIResource1::CreateSharedHandle` valid in this process (a handle of `IDXGIResource::GetSharedHandle` is not taken). Sprites draw what the texture holds at each screen update, with no copy; `flags` are the `IMAGE_*` bits.

        The game's Direct3D 11 device is taken at the game's next screen update after the first call that needs it (this call, `image_set` with pixels, or `draw` with a sprite or a `RESOLUTION_RENDER` list): a call before that update from an `open_self` session raises `CallFailedError`, as does a device that cannot open a texture by `handle` (the message says which). `UnsupportedError` is raised when the game renders without Direct3D 11 or its device cannot draw the texture. A session from `open` hands the handle over and returns; `image_state` tells whether the game could open it. Same sessions as `draw`.
        """
        self._check(self.lib.bwr_image_share(self.handle, image, ctypes.c_void_p(handle), flags))

    def image_state(self, image: int) -> int:
        """Returns how image number `image` stands, an `IMAGE_STATE_*` value: `IMAGE_STATE_NONE` (not set), `IMAGE_STATE_PENDING` (its texture is being made), `IMAGE_STATE_READY` or `IMAGE_STATE_FAILED`."""
        state = ctypes.c_uint32()
        self._check(self.lib.bwr_image_state(self.handle, image, ctypes.byref(state)))
        return state.value

    def font_set(self, font: int, name: str | None = None, pixel_size: float = 0.0, weight: int = 0, italic: bool = False) -> None:
        """Sets font number `font` (1 or more; 0 is the game's own font) of this session to the font family `name` installed in Windows, `pixel_size` pixels high, in the face nearest `weight` (1 to 999: 400 regular, 700 bold; 0 is 400), italic when `italic`. The text shapes with that `Shape.font` draw in it from the next screen update on.

        Setting a number again replaces its font; no `name` removes it, and closing the session removes all of its fonts. A family that is not installed raises `CallFailedError`; no other family is taken in its place. Same sessions as `draw`.
        """
        self._check(self.lib.bwr_font_set(self.handle, font, _bytes(name), pixel_size, weight, int(italic)))

    def text_size(self, text: str | bytes, shape: abi.Shape | None = None, resolution: int = abi.RESOLUTION_GAME) -> tuple[int, int]:
        """Returns the (width, height) of `text` as the text shape `shape` (default: a `Shape` with every column 0, the game's smallest font) draws it in a list of `resolution`, in that resolution's pixels. Only the shape's text columns count (`text_size`, `font`, `wrap_width`, `max_lines`, the gaps); its place, kind and color are not read.

        A shape in a font of `font_set` (`Shape.font` above 0) is measured on any thread, by an `open` session too. A shape in the game's own fonts (`font` 0) is measured by the game's functions, so on the game's thread only: from a callback of an `open_self` session. Elsewhere it raises `UnsupportedError` (an `open` session) or `NativeCallError` with `STATUS_INVALID`; `RESOLUTION_RENDER` raises `CallFailedError` before the game's first screen update.
        """
        data = _bytes(text)
        shape = abi.Shape() if shape is None else shape
        width, height = ctypes.c_int32(), ctypes.c_int32()
        self._check(self.lib.bwr_text_size(self.handle, ctypes.byref(shape), ctypes.sizeof(abi.Shape), data, len(data), resolution,
                                           ctypes.byref(width), ctypes.byref(height)))
        return width.value, height.value

    def input_capture(self, flags: int = 0, rects: Iterable[tuple[int, int, int, int]] = (), resolution: int = abi.RESOLUTION_GAME) -> None:
        """Takes the player's input into this session's queue (`input_poll`) and keeps it from the game: the mouse events inside `rects` (`(left, top, right, bottom)` in the pixels of `resolution`, the right and bottom edges not inside), the keyboard with `CAPTURE_FLAG_KEYBOARD`, the whole mouse with `CAPTURE_FLAG_MOUSE`. With `CAPTURE_FLAG_WATCH` the events it does not take are queued too and go on to the game.

        A call replaces the capture; no flags and no rectangles end it. The place of a hidden part of the game's screen still takes clicks in the game, so a rectangle over it takes them instead. Raises `NoInGameDllError` in a game without the in-game DLL, `NativeCallError` with `STATUS_BUSY` when every place for the sessions of other processes is held, and `UnsupportedError` for an `open_self` session in a process without the frame hook.
        """
        values = [value for rect in rects for value in rect]
        array = (ctypes.c_int32 * len(values))(*values) if values else None
        self._check(self.lib.bwr_input_capture(self.handle, flags, resolution, array, len(values) // 4))

    def input_poll(self, capacity: int = 64) -> tuple[list[abi.Input], int]:
        """Takes up to `capacity` queued events of `input_capture`, oldest first, as `abi.Input`, and returns them with the count of events lost before them (the queue holds the last 512).

        An event with text (`INPUT_IME_UPDATE`, `INPUT_IME_RESULT`) is the last of a call: `input_text` right after reads its text.
        """
        events = (abi.Input * capacity)()
        count = ctypes.c_uint32()
        lost = ctypes.c_uint64()
        self._check(self.lib.bwr_input_poll(self.handle, events, ctypes.sizeof(abi.Input), capacity, ctypes.byref(count), ctypes.byref(lost)))
        return list(events[: count.value]), lost.value

    def input_text(self) -> str:
        """Returns the text of the last event `input_poll` handed out: the string being composed for `INPUT_IME_UPDATE`, the committed one for `INPUT_IME_RESULT`, empty for any other event. Raises `NativeCallError` with `STATUS_INVALID` before the session has polled."""
        capacity = 256
        while True:
            text = ctypes.create_string_buffer(capacity)
            length = ctypes.c_uint32()
            self._check(self.lib.bwr_input_text(self.handle, text, capacity, ctypes.byref(length)))
            if length.value < capacity:
                return text.raw[: length.value].decode(errors="replace")
            capacity = length.value + 1

    def chat_capture(self, enable: bool = True) -> None:
        """Keeps the lines the local player types, which are then not sent, and the lines the game receives, for `chat_next`; False stops and drops the lines not taken. Needs a session from `open_self` (`CAP_CHAT`); any other raises `UnsupportedError`."""
        self._check(self.lib.bwr_chat_capture(self.handle, int(enable)))

    def chat_next(self) -> ChatLine | None:
        """Takes the oldest kept chat line, or returns None when none waits or nothing is captured. Same session as `chat_capture`."""
        capacity = 256
        while True:
            line = abi.Chat(size=ctypes.sizeof(abi.Chat))
            text = ctypes.create_string_buffer(capacity)
            length = ctypes.c_uint32()
            self._check(self.lib.bwr_chat_next(self.handle, ctypes.byref(line), text, capacity, ctypes.byref(length)))
            if line.kind == 0:
                return None
            if length.value < capacity:
                return ChatLine(line.kind, line.player, text.raw[: length.value].decode(errors="replace"))
            capacity = length.value + 1

    def hide_ui(self, parts: int) -> None:
        """Hides the game's own interface parts (OR of `PART_*` bits; 0 shows all) on the screen of the session's game by dropping the game's own draw commands for them before the game draws them.

        The `draw` overlay stays; a hidden world shows black, and the place of a hidden console stays dark unless `world_height` draws the world behind it. Several sessions can hide parts; a part shows again once none hides it. A hidden control's place still takes the player's clicks: take them with `input_capture`. A bit past `PART_HUD` needs `CAP_SCREEN_PARTS` (`UnsupportedError` without it). Same sessions as `draw`.
        """
        self._check(self.lib.bwr_hide_ui(self.handle, parts))

    def tint_ui(self, parts: int, red: float = 1.0, green: float = 1.0, blue: float = 1.0, alpha: float = 1.0) -> None:
        """Multiplies the color of the game's own `PART_*` `parts` by the four factors (0 or more each): an alpha below 1 makes a part translucent. 1, 1, 1, 1 takes this session's tint off those parts; `PART_HEALTH_BARS` cannot be tinted. Needs `CAP_SCREEN_PARTS`."""
        self._check(self.lib.bwr_tint_ui(self.handle, parts, red, green, blue, alpha))

    def tint_units(self, units: Sequence[int], multiply: Sequence[float] | None = None, player_color: Sequence[float] | None = None) -> None:
        """Tints the pictures of the units with ids `units` (`Units.id` of a frame): `multiply` (red, green, blue, alpha, 0 or more each) multiplies their color and `player_color` (the same four) replaces the color of the owner's parts. Both None take this session's tint off those units, and off every unit it tints when `units` is empty. Needs `CAP_SCREEN_PARTS`."""
        ids = (ctypes.c_uint64 * len(units))(*units)
        factors = [None if values is None else (ctypes.c_float * 4)(*values) for values in (multiply, player_color)]
        self._check(self.lib.bwr_tint_units(self.handle, ids, len(units), *factors))

    def cursor_scale(self, scale: float, anchor_x: float = 0.0, anchor_y: float = 0.0) -> None:
        """Draws the game's cursor `scale` times its size, keeping the point (`anchor_x`, `anchor_y`; 0 to 1 from the left and top of the cursor's quad) where it is: the arrow clicks at (0, 0), the game's other cursors at (0.5, 0.5). 1 gives the cursor its size back. Needs `CAP_SCREEN_PARTS`."""
        self._check(self.lib.bwr_cursor_scale(self.handle, scale, anchor_x, anchor_y))

    def cursor_read(self) -> abi.Cursor:
        """Returns the game cursor of the last screen update as an `abi.Cursor` (its quad in render and in game screen pixels), also while `PART_CURSOR` hides it. The first call starts the session's watch and raises `CallFailedError` until the game draws its next screen. Needs `CAP_SCREEN_PARTS`."""
        cursor = abi.Cursor(size=ctypes.sizeof(abi.Cursor))
        self._check(self.lib.bwr_cursor_read(self.handle, ctypes.byref(cursor)))
        return cursor

    def world_height(self, share: float) -> None:
        """Asks the game to draw its world on the top `share` (0.5 to 1) of the screen's height: 1 draws it to the screen's bottom, behind the console. 0 takes this session's request off. Of several sessions the one that asked last counts. Needs `CAP_SCREEN_PARTS`; `NativeCallError` (`STATUS_INVALID`) for any other `share`. `C-ABI.md` has the rest (the console's place takes no click of the world)."""
        self._check(self.lib.bwr_world_height(self.handle, share))

    def target_read(self, target: int, target_box: int = abi.TARGET_BOX_COLLISION, id: int = 0, screen: str | None = None) -> abi.TargetRect:
        """Returns the `abi.TargetRect` of the `TARGET_*` `target` at the last screen update, as a shape placed on it finds it: `id` is a unit's `Units.id`, the one `PART_*` bit of a `TARGET_PART`, or the control id of a `TARGET_CONTROL` in the menu screen named `screen`; `target_box` is a `TARGET_BOX_*` for a unit.

        The first call for a target starts its watch and raises `CallFailedError` until the game draws its next screen; `shown` of the result says whether the target showed in that update. Needs `CAP_SCREEN_PARTS`.
        """
        rect = abi.TargetRect(size=ctypes.sizeof(abi.TargetRect))
        self._check(self.lib.bwr_target_read(self.handle, target, target_box, id, _bytes(screen), ctypes.byref(rect)))
        return rect

    def image_game(self, image: int, kind: int, id: int, flags: int = 0) -> None:
        """Sets image number `image` to the game's own picture `id` of the `GAME_IMAGE_*` `kind`, for the `SHAPE_SPRITE` shapes of this session's lists, with `flags` as `image_set` takes them.

        The game's data is decoded after the call returns: `image_state` is `IMAGE_STATE_PENDING` until the picture shows, then `IMAGE_STATE_READY`, or `IMAGE_STATE_FAILED` when the data has no such picture. Icons and wireframes are gray masks: color them with the sprite's `color`. Same sessions as `draw`.
        """
        self._check(self.lib.bwr_image_game(self.handle, image, kind, id, flags))

    def events_subscribe(self, kinds: int) -> None:
        """Follows the game events whose bit `1 << EVENT_*` is set in `kinds` (0 stops); `events_poll` takes them, in the order the game frames show them, from the next frame the game steps; `EVENT_GAME_SOUND` comes when the game plays the sound, before the other events of the frame boundary that follows it.

        A change of kinds keeps the events already queued. `UnsupportedError` for `EVENT_GAME_SOUND` without `CAP_GAME_SOUNDS`; a session from `open` needs the in-game DLL (`CAP_EVENTS`).
        """
        self._check(self.lib.bwr_events_subscribe(self.handle, kinds))

    def events_poll(self, capacity: int = 64) -> tuple[list[abi.Event], int]:
        """Takes up to `capacity` queued events of `events_subscribe`, oldest first, as `abi.Event`, and returns them with the count of events lost before them (the queue holds the last 1024)."""
        events = (abi.Event * capacity)()
        count = ctypes.c_uint32()
        lost = ctypes.c_uint64()
        self._check(self.lib.bwr_events_poll(self.handle, events, ctypes.sizeof(abi.Event), capacity, ctypes.byref(count), ctypes.byref(lost)))
        return list(events[: count.value]), lost.value

    def sound_set(self, sound: int, data: bytes | None = None) -> None:
        """Sets this session's sound number `sound` (1 or more) to the WAV file in `data` (integer PCM of 8 to 32 bits or 32-bit float, any rate), which is copied before the call returns; no or empty `data` drops the sound. Needs `CAP_SOUND`."""
        wav = bytes(data) if data else None
        self._check(self.lib.bwr_sound_set(self.handle, sound, wav, len(wav) if wav else 0))

    def sound_play(self, sound: int, volume: float = 1.0, pan: float = 0.0, flags: int = 0) -> int:
        """Plays this session's sound `sound` as a new voice at `volume` (1 the file's own level), panned by `pan` (-1 left to 1 right), with the `SOUND_*` `flags`; returns the voice's number for `sound_stop`. Needs `CAP_SOUND`."""
        voice = ctypes.c_uint32()
        self._check(self.lib.bwr_sound_play(self.handle, sound, volume, pan, flags, ctypes.byref(voice)))
        return voice.value

    def sound_stop(self, voice: int | None = None) -> None:
        """Stops this session's voice `voice` (a number of `sound_play`), or every voice of the session for None."""
        self._check(self.lib.bwr_sound_stop(self.handle, 0xFFFFFFFF if voice is None else voice))

    def sound_rule(self, game_sound: int, action: int, value: float = 1.0, sound: int = 0) -> None:
        """Sets this session's `SOUND_RULE_*` `action` on the game's own sound effect `game_sound` (a row of `Frame.sound_effects`): `value` is the volume factor of `SOUND_RULE_VOLUME` and `SOUND_RULE_REPLACE`, `sound` the session's sound of `SOUND_RULE_REPLACE`.

        Needs `CAP_GAME_SOUNDS`, which is set in a game started with `start_game`; `UnsupportedError` in a game this process attached to later.
        """
        self._check(self.lib.bwr_sound_rule(self.handle, game_sound, action, value, sound))

    def set_filter(self, kind: int, strength: float, params: Iterable[float] = ()) -> None:
        """Shows a `FILTER_*` kind over the whole game screen until the next call, `FILTER_NONE`, strength 0 or `close`: a translucent layer above the game and `draw`, `strength` 0 to 1 of its opacity, and `params` the values the kind reads (`FILTER_TINT` up to 4, red, green, blue and alpha, each 0 to 1; the other kinds none).

        It adds light or shade over the finished screen and cannot blur or bend it. Same sessions as `draw`.
        """
        values = list(params)
        array = (ctypes.c_float * len(values))(*values) if values else None
        self._check(self.lib.bwr_set_filter(self.handle, kind, strength, array, len(values)))

    def replay_commands(self, from_offset: int, capacity: int = 1 << 16) -> tuple[bytes, int]:
        """Returns the packed entries (`u32` frame, `u8` slot of the player that gave the command, `u8` length, command bytes) of the finished frames from stream offset `from_offset`, and the offset to ask from next (0 before the first call).

        A returned offset of 0 with no bytes after a nonzero `from_offset` means a new match began: read it from 0. `capacity` is at least 1024.
        """
        buffer = ctypes.create_string_buffer(capacity)
        written = ctypes.c_uint32()
        next_offset = ctypes.c_uint64()
        self._check(self.lib.bwr_replay_commands(self.handle, from_offset, buffer, capacity, ctypes.byref(written), ctypes.byref(next_offset)))
        return buffer.raw[: written.value], next_offset.value

    def game_save(self, name: str) -> Request:
        """Saves the running match as `name` and returns its `Request`; needs the in-game DLL."""
        return self._request(self.lib.bwr_game_save, _bytes(name))

    def file_copy(self, name: str, path: str) -> Request:
        """Copies the file `name` of the game's archives or data storage to `path` and returns its `Request`; needs the in-game DLL."""
        return self._request(self.lib.bwr_file_copy, _bytes(name), _bytes(path))

    @staticmethod
    def config_string(section: str, key: str, lib: ctypes.CDLL | None = None) -> str:
        """Returns the BWAPI configuration value of `key` in `section` (empty when not set), read for the executable of this process."""
        lib = lib or load()
        length = ctypes.c_uint32()
        status = lib.bwr_config_string(_bytes(section), _bytes(key), None, 0, ctypes.byref(length))
        if status == abi.STATUS_OK:
            text = ctypes.create_string_buffer(length.value + 1)
            status = lib.bwr_config_string(_bytes(section), _bytes(key), text, len(text), ctypes.byref(length))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        return text.value.decode(errors="replace")

    @staticmethod
    def config_int(section: str, key: str, default: int = 0, lib: ctypes.CDLL | None = None) -> int:
        """Returns the BWAPI configuration integer of `key` in `section`, or `default` when it is not set."""
        lib = lib or load()
        value = ctypes.c_int32()
        status = lib.bwr_config_int(_bytes(section), _bytes(key), default, ctypes.byref(value))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        return value.value

    def config_apply(self) -> Request:
        """Reads `bwapi.ini` again in the game and applies its auto menu, seed, lag and window settings; returns the `Request` that ends once they are applied. Works from any session of a game that runs the in-game DLL; `BUSY` while another request runs."""
        return self._request(self.lib.bwr_config_apply)

    @staticmethod
    def instance_number(lib: ctypes.CDLL | None = None) -> int:
        """Returns BWAPI's instance number of this process: the running processes of its executable, itself included."""
        lib = lib or load()
        value = ctypes.c_uint32()
        status = lib.bwr_instance_number(ctypes.byref(value))
        if status != abi.STATUS_OK:
            raise _failure(lib, status, None)
        return value.value

    def panel_open(self, panel: str) -> None:
        """Connects to the game's web panel `panel`, such as `GameCreatePanel`; a change sent holds only while the connection stays open."""
        self._check(self.lib.bwr_panel_open(self.handle, _bytes(panel)))

    def panel_send(self, panel: str, endpoint: str, data_json: str | None = None) -> None:
        """Sends `endpoint` with the JSON `data_json` (None: `{}`) to the panel, as its own page does; raises `CallFailedError` when the session has no connection to the panel (`panel_open` it first) or the connection closed."""
        self._check(self.lib.bwr_panel_send(self.handle, _bytes(panel), _bytes(endpoint), _bytes(data_json)))

    def panel_next(self, panel: str, timeout_ms: int) -> str | None:
        """Returns the next message the game sent to the panel as JSON `{"endpoint":...,"data":...}`, or None when none came within `timeout_ms` milliseconds; raises `CallFailedError` as `panel_send` does."""
        capacity = 4096
        wait = timeout_ms
        while True:
            text = ctypes.create_string_buffer(capacity)
            length = ctypes.c_uint32()
            status = self.lib.bwr_panel_next(self.handle, _bytes(panel), text, capacity, ctypes.byref(length), wait)
            if status == abi.STATUS_TIMEOUT:
                return None
            self._check(status)
            if length.value < capacity:
                return text.raw[: length.value].decode(errors="replace")
            capacity = length.value + 1
            wait = 0

    def panel_close(self, panel: str) -> None:
        """Closes the connection to the panel."""
        self._check(self.lib.bwr_panel_close(self.handle, _bytes(panel)))

    def panel_html_set(self, panel: str, html: str | bytes | None) -> None:
        """Puts `html` just before `</head>` of the page of the game's web panel `panel` (such as `OptionsPanel`, the settings screen) each time the game serves it while this session is open; None or an empty `html` takes it off.

        A page already showing keeps what it had: the HTML goes in the next time the game loads the panel. Several sessions' HTML for one panel goes in the order each first set it. Needs `CAP_PANEL_HTML`; raises `UnsupportedError` without it and `NoInGameDllError` when the game runs no in-game DLL.
        """
        self._check(self.lib.bwr_panel_html_set(self.handle, _bytes(panel), _bytes(html) or None))


_STATUS_ERRORS = {
    abi.STATUS_GONE: GameExitedError,
    abi.STATUS_FAILED: CallFailedError,
    abi.STATUS_UNSUPPORTED: UnsupportedError,
    abi.STATUS_NO_DLL: NoInGameDllError,
    abi.STATUS_OTHER_GAME: OtherGameError,
}


def _failure(lib: ctypes.CDLL, status: int, handle: ctypes.c_void_p | None) -> NativeCallError:
    message = lib.bwr_last_error(handle)
    text = message.decode(errors="replace") if message else f"bwrapi status {status}"
    return _STATUS_ERRORS.get(status, NativeCallError)(status, text)
