# BWRAPI

BWRAPI reads the game state of StarCraft: Remastered as tables and sends commands through a C ABI, for HUDs, launchers, ladders and analysis tools, on the x64 and x86 builds of StarCraft: Remastered 1.23.10.

This is the Python package of the C ABI. Project home and full documentation: [github.com/moccohello/bwrapi](https://github.com/moccohello/bwrapi). BWAPI 4.4 bots run with the separate package `bwrapi-bwapi`, which installs this one.

BWRAPI is an unofficial project, not made or endorsed by Blizzard Entertainment. It puts a DLL into the game and reads its memory, which can go against Blizzard's terms; using it is your responsibility. Read the [notice](https://github.com/moccohello/bwrapi#bwrapi) in the project README first.

## What is in the package

- `bwrapi.native`: bindings for the C ABI 1.0 of `bwrapi.dll`.
- Native files for x64 and x86 games: `bwrapi.dll` and the injector `bwrapi-inject.exe`.

Requirements: Windows 10/11 64-bit, StarCraft: Remastered 1.23.10.13515 (other builds are refused), 64-bit Python 3.11 or later. What BWRAPI does not cover: [Known limitations](https://github.com/moccohello/bwrapi#known-limitations).

## Reading the game through the C ABI

This needs nothing injected into the game. `native.games()` lists the running games with their PIDs.

```python
from bwrapi import native

pid = 1234  # the game's process id
with native.Session.open(pid) as session:
    session.subscribe(native.abi.SOURCE_UNITS)
    lease = session.acquire()                 # None when no match is running
    if lease is not None:
        with lease as frame:                  # read tables only inside this block
            if frame.units is not None:       # None when the frame does not carry this source
                print(frame.units.rows, "units")
```

A failed call raises `bwrapi.errors.NativeCallError`. A fuller example: [examples/python/abi_read_units.py](https://github.com/moccohello/bwrapi/blob/main/examples/python/abi_read_units.py).

To send commands, the game must run the in-game DLL. `native.Session.attach(pid)` puts it in and waits until commands are taken; `native.Session.start_game(executable)` starts a game that has it from the first moment. Drawing, images, fonts and the player's input work from your own program too when the game runs the in-game DLL (`session.capabilities() & abi.CAP_SCREEN`), as `examples/python/abi_panel.py` shows (shapes placed on units, `events_poll` and sounds too: `examples/python/abi_events.py`); chat capture and the callbacks work only in a module running inside the game (`help(bwrapi.native)` lists which C function has which Python name).

`session.acquire_last()` reads the result of the match that just ended ([abi_match_result.py](https://github.com/moccohello/bwrapi/blob/main/examples/python/abi_match_result.py)), and `start_game(..., environment=..., other_instances=True)` starts several games with settings of their own ([abi_start_instances.py](https://github.com/moccohello/bwrapi/blob/main/examples/python/abi_start_instances.py)).

`native.dll_path(arch)` and `native.injector_path(arch)` give the package's `bwrapi.dll` and `bwrapi-inject.exe` of each bit width.

The wheel is `py3-none-win_amd64` because it carries Windows native files. Connecting to a game works only on Windows.

## Building from a clone

The wheel carries files that `cargo xtask package` builds (`bwrapi.dll`, the injector) and the generated `bwrapi/_native.py`, so `pip install ./python` from a clean clone does not work. Run `cargo xtask test` (it generates `_native.py` and runs these tests) or `cargo xtask package` (it also builds the wheel in `<out>/dist`) from the repository root.

## Documentation

- [README](https://github.com/moccohello/bwrapi#readme): overview, quick start and packages
- [Python guide](https://github.com/moccohello/bwrapi/blob/main/docs/PYTHON.md)
- [Troubleshooting](https://github.com/moccohello/bwrapi/blob/main/docs/TROUBLESHOOTING.md)
- [C ABI reference](https://github.com/moccohello/bwrapi/blob/main/docs/C-ABI.md): functions, sources, columns and commands
