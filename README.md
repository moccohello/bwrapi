# BWRAPI

[한국어](README.ko.md)

BWRAPI lets your own program work with StarCraft: Remastered, the x64 and x86 games of 1.23.10: read the game state as tables every frame, send commands and get their results, start the game and drive its menus and lobby, start a match without the lobby, read replays, and draw on the game screen. It is one C ABI, `bwrapi.dll`, for C and C++, with bindings for Python (`bwrapi.native`) and .NET (`BwrApi.Client`). Launchers and matchmaking clients, ladders, overlays and stats tools, spectator and replay tools and training environments build on it.

As BWAPI did for Brood War 1.16.1, a DLL inside the game reads the state every frame and runs commands at the frame boundary. Reading needs nothing in the game: a program can read the game's memory from its own process.

BWAPI 4.4 bots run on BWRAPI too, through a BWAPI server built on the same C ABI: [Built with BWRAPI](#built-with-bwrapi).

**Notice.** BWRAPI is an independent, unofficial project. It is not made, endorsed or supported by Blizzard Entertainment, and StarCraft is a trademark of Blizzard Entertainment. BWRAPI loads a DLL into the StarCraft process and reads and writes its memory, which can go against Blizzard's terms; what follows from using it, an account ban included, is your responsibility. Its tables come from the game's memory and also hold units the local player cannot see, so do not use it in online games against other people to learn what they do not know. The DLL and the injector are not code-signed, and antivirus software may block them ([Troubleshooting](docs/TROUBLESHOOTING.md#antivirus-software-removes-or-blocks-the-dll-or-the-injector)).

## What works where

- **Game**: StarCraft: Remastered **1.23.10.13515**, the x64 game (`StarCraft\x86_64`) and the x86 game (`StarCraft\x86`). BWRAPI recognizes the build by the image size and the build time of the game's main module and refuses any other (`BWR_UNSUPPORTED_BUILD`). Brood War 1.16.1 is not supported.
- **System**: Windows 10 or 11, 64-bit. Connecting to a game works on Windows only.
- **Matches**: single player against computers, local network (LAN), and Battle.net (hosting and joining through the lobby calls of the C ABI or `auto_menu` of `bwapi.ini`; your program runs in those matches). Replays and observer slots work too. A program that decides the match (a matchmaking server) starts it without the lobby screens, through `bwr_match_start`: a person and computers in any game with the in-game DLL, more than one person in the games BWRAPI started, which play through your relay ([details](docs/BUILDING-TOOLS.md#starting-a-match-without-the-lobby)). With a relay of your own, players on different networks can join each other's LAN games ([LAN tunnel](docs/BUILDING-TOOLS.md#joining-lan-games-across-networks)). What Battle.net and the other modes do not cover: [Known limitations](#known-limitations).

| | x64 game | x86 game |
|---|---|---|
| A program that reads the game or starts it (`bwr_open`, `bwr_start`) | An x64 program | An x64 or an x86 program |
| An in-game module (your own DLL inside the game) | An x64 DLL, from C, C++ or .NET NativeAOT | An x86 DLL, from C or C++ (.NET NativeAOT does not support x86 Windows) |

`bwrapi.native` needs 64-bit Python, which reads and starts x86 and x64 games alike; `BwrApi.Client` runs in an x64 or an x86 process.

How the game was started decides the rest, for both widths:

| | BWRAPI started the game | BWRAPI attached to a running game |
|---|---|---|
| How | `bwr_start` (Python `Session.start_game`, .NET `BwrSession.StartGame`) | A game you started yourself (Battle.net or directly): `bwr_inject`, `bwrapi-inject`, Python `Session.attach`, .NET `BwrSession.Attach`. Reading with `bwr_open` needs no injection |
| When `bwrapi.dll` loads | Before the game's own code runs (early) | While the game runs (late) |
| Code patches | In the game | None |
| What calls the loop callback of an in-game module while a match or replay is paused, or a replay has ended | The steps of the game's match loop | The in-game DLL's watch thread, once per frame time of the game's speed |
| `[relay]` keys that carry a match's turns (`server`, `depth`) | Works | No effect |
| `bwr_match_start` with more than one person (their turns go through the relay) | Works | `BWR_UNSUPPORTED` |
| `bwr_match_start` with one person and computers | Works | Works |
| `[relay] room` (the [LAN tunnel](docs/BUILDING-TOOLS.md#joining-lan-games-across-networks)) | Works | Works |

**Code patches** are changes BWRAPI makes in memory to a few instructions of the game's own code, so that it is called on every step of the match loop, before the match is left, and at every repair and refund. Only a game that loaded `bwrapi.dll` before its own code ran takes them, an x64 or an x86 game. A program can ask a game whether it has them: `BWR_CAP_EVERY_FRAME` of `bwr_capabilities` is set, and `BWR_CAP_RELAY` when the relay is in use. Everything else works the same either way. Why an attached game has none: [Known limitations](#known-limitations) and [Architecture, Code patches](docs/ARCHITECTURE.md#code-patches).

## Start here

| I want to | Go to |
|---|---|
| Read the game from my program in five minutes | [Quick start](#quick-start) |
| Send commands, start games, drive the menus and lobby, run matches and collect their results | [Building tools](docs/BUILDING-TOOLS.md) |
| Draw on the game screen, hide or tint its interface, take the player's mouse and keyboard, capture chat | [Drawing and input](docs/BUILDING-TOOLS.md#drawing-and-input), [In-game modules](docs/C-ABI.md#in-game-modules) and the [examples](#examples) |
| Run a BWAPI 4.4 bot, or write one in Python or C++ | [bwapi/README.md](bwapi/README.md) |
| Change BWRAPI | [Build from source](#build-from-source) and [CONTRIBUTING.md](CONTRIBUTING.md) |

## Quick start

You need StarCraft: Remastered installed, and your program must run at the same privilege level as the game (usually neither as administrator). Start the game and open a custom game against the computer. Battle.net starts the game as usual. To start `StarCraft.exe` yourself, run `StarCraft.exe -launch`: a game that Battle.net did not start ends within seconds without `-launch`, and so does a second game started beside a running one ([Troubleshooting](docs/TROUBLESHOOTING.md#the-game-closes-as-soon-as-it-starts)). Then read the local player's units, in one of three languages. Nothing is injected into the game.

### Python

1. Install 64-bit Python 3.11 or later, then BWRAPI:
   ```powershell
   pip install bwrapi
   ```
2. Find the game's process ID (PID): `python -c "from bwrapi import native; print(native.games())"` lists the running games, each with its `pid` and bit width.
3. Save [examples/python/abi_read_units.py](examples/python/abi_read_units.py) and run `python abi_read_units.py <PID>`:
   ```python
   import sys

   from bwrapi import native

   abi = native.abi

   with native.Session.open(int(sys.argv[1])) as session:
       session.subscribe(abi.SOURCE_UNITS)
       lease = session.acquire()
       if lease is None:
           sys.exit("no match is running")
       with lease as frame:
           units = frame.units
           if units is None:
               sys.exit(f"frame {frame.game_frame} carries no units")
           print(f"frame {frame.game_frame}: {units.rows} units")
           ids, types, owners, xs, ys = (native.column(units, name) for name in ("id", "unit_type", "owner", "x", "y"))
           for row in range(units.rows):
               if owners[row] == frame.local_player:
                   print(f"  {ids[row]} type {types[row]} at {xs[row]},{ys[row]}")
   ```

To send a command, the in-game DLL must be in the game. `Session.attach` puts it in and waits until it takes commands; this moves the units the player has selected and reads the command's result:

```python
with native.Session.attach(pid) as session:
    (command_id,) = session.submit(abi.command_move([], 1024, 768))   # no unit ids: the selected units
    outcome = session.result_wait(command_id, 1000)
    print(outcome.state == abi.RESULT_OK, outcome.message)
```

Next: the [Python guide](docs/PYTHON.md).

### C and C++

1. Download `bwrapi-windows.zip` from [GitHub Releases](https://github.com/moccohello/bwrapi/releases) and unzip it.
2. Open *x64 Native Tools Command Prompt for VS* in the unzipped folder and build the example:
   ```bat
   cl /I include examples\read_units.c x64\bwrapi.lib
   copy x64\bwrapi.dll .
   ```
3. Run `read_units <PID>`, with the game's PID from the Details tab of Task Manager. It prints the local player's units.

The zip's `README.txt` goes on to commands and in-game modules; [examples/c/submit_move.c](examples/c/submit_move.c) sends a command.

### .NET

`dotnet add package BwrApi.Client`, then [ObserverQuickstart](examples/dotnet/ObserverQuickstart/Program.cs) prints the local player's units on every new frame. The package's [README](dotnet/BwrApi.Client/README.md) starts a game and reads it in one program.

Next, for every language: [Building tools](docs/BUILDING-TOOLS.md), which chooses the interface, lists what the C ABI covers, and follows one program from starting the game to the result of the match. Every function, status code and column is in the [C ABI reference](docs/C-ABI.md).

## What the C ABI does

| You need | Use |
|---|---|
| Read the game from another process, without injecting anything | `bwr_open` from C or C++, `bwrapi.native` (Python), `BwrApi.Client` (.NET) |
| Send commands, start the game, drive the menus and lobby | The same calls, with the in-game DLL in the game: `bwr_start` puts it in, `bwr_inject` or `bwrapi-inject` does for a running game |
| Draw on the screen, hide or tint the game's interface (the console too, with the world drawn behind it), take the player's mouse and keyboard | A program of your own, with the in-game DLL in the game (`bwr_open`: [outside_panel.c](examples/c/outside_panel.c), [abi_panel.py](examples/python/abi_panel.py), [unit_alerts.c](examples/c/unit_alerts.c)); shapes can be placed on units, console parts and the minimap, moved and blurred like glass, and an event queue and sounds are there too ([Building tools](docs/BUILDING-TOOLS.md#drawing-and-input)), or an in-game module: your own DLL in the game, from C or C++, or a .NET NativeAOT library ([examples](#examples)). Capturing chat and registering callbacks work only on a session a module opens inside the game (`bwr_open_self`); `bwr_capabilities` says beforehand |
| The BWAPI API (unit objects, `can*` checks, latency compensation) | A BWAPI 4.4 bot on `bwrapi-bwapi` ([Built with BWRAPI](#built-with-bwrapi)) |

The full list, task by task: [Building tools, What the C ABI covers](docs/BUILDING-TOOLS.md#what-the-c-abi-covers).

## Requirements

- Windows 10 or 11, 64-bit.
- StarCraft: Remastered **1.23.10.13515**, the x64 or the x86 game.
  - Any other build is refused with `BWR_UNSUPPORTED_BUILD`. The message names the build it found and the builds it supports.
  - When Blizzard patches the game, BWRAPI refuses it until a BWRAPI release adds the new build ([FAQ](docs/FAQ.md#what-happens-when-the-game-is-patched)).
- Python: 64-bit Python 3.11 or later. The package is built for 64-bit Windows Python only: a 32-bit Python is refused with an error that says so, and the 64-bit one reads and starts x86 and x64 games alike.
- .NET: .NET 10 or later.
- Run StarCraft and your program at the same privilege level: both as administrator, or both not. Otherwise Windows refuses the connection ([Troubleshooting](docs/TROUBLESHOOTING.md#access-is-denied)).

`bwrapi.dll` and `bwrapi-inject.exe` link the C runtime statically and need no Visual C++ Redistributable.

## Install

| Package | For | How | Start with |
|---|---|---|---|
| Python `bwrapi` | Python programs | `pip install bwrapi` | [Quick start, Python](#python) |
| `bwrapi-windows.zip` | C and C++ programs, in-game modules | [GitHub Releases](https://github.com/moccohello/bwrapi/releases) | [Quick start, C and C++](#c-and-c); `README.txt` in the zip |
| NuGet `BwrApi.Client` | .NET programs | `dotnet add package BwrApi.Client` | [`BwrApi.Client`](dotnet/BwrApi.Client/README.md) |

What each package holds:

- **Python package `bwrapi`**: the C ABI binding (`bwrapi.native`), and for each game bit width `bwrapi.dll` and the injector, in `bwrapi\bin\x64` and `bwrapi\bin\x86` inside the installed package (`native.dll_path("x64")` and `native.injector_path("x64")` give them). `bwrapi-inject.exe` there is on no `PATH` and is no console command: run it by its path, or call `native.inject(pid)` or `Session.attach(pid)`. The examples are not in the package; they are in [examples/python](examples/python).
- **`bwrapi-windows.zip`**: `x64\` and `x86\` (`bwrapi.dll`, `bwrapi.lib`, `bwrapi-inject.exe`), `include\bwrapi.h`, `examples\` (the C examples), `README.txt`, `C-ABI.md`, `LICENSE` and `THIRD_PARTY_NOTICES.md`.
- **NuGet package `BwrApi.Client`**: the .NET binding with `bwrapi.dll` and `bwrapi-inject.exe` for x64 and x86 processes.

The packages of BWAPI 4.4 bots, `bwrapi-bwapi` and `bwrapi-bwapi-windows.zip`, are in [bwapi/README.md](bwapi/README.md#install).

## Terms

These documents use these words:

- **in-game DLL**: `bwrapi.dll` once it is loaded into the game. The same file is the C ABI library your own program links.
- **in-game module**: your own DLL that uses the C ABI from inside the game, loaded with `bwr_inject` or `bwrapi-inject`.
- **session**: what `bwr_open` (or `bwr_open_self` in a module) returns, through which a program reads one game and sends it commands.
- **C/C++ zip**: `bwrapi-windows.zip`.
- **started by BWRAPI** and **attached**: see [What works where](#what-works-where). The first is early injection, the second late injection.

## Examples

| Example | Language | Shows |
|---|---|---|
| [examples/python/abi_read_units.py](examples/python/abi_read_units.py) | Python | Read the local player's units (no injection) |
| [examples/python/abi_direct_match.py](examples/python/abi_direct_match.py) | Python | Start one match in two games through a relay without the lobby screens (`bwr_match_start`) |
| [examples/python/abi_lobby.py](examples/python/abi_lobby.py) | Python | Start a game and a single player match against a computer opponent through the lobby calls, read frames, leave the match |
| [examples/python/abi_groups.py](examples/python/abi_groups.py) | Python | Select units, put them in a group, recall it and order the selection |
| [examples/python/abi_input.py](examples/python/abi_input.py) | Python | Drag a selection box, set a control group and give an order with keys and the mouse, then save the game and copy a file out of the game |
| [examples/python/abi_menu.py](examples/python/abi_menu.py) | Python | List the game's open menu screens and controls, or press one |
| [examples/python/abi_replay_commands.py](examples/python/abi_replay_commands.py) | Python | Print the commands of a running match or replay as the game records them |
| [examples/python/abi_match_result.py](examples/python/abi_match_result.py) | Python | Wait for the running match to end and print its result from the last frame the game published (`acquire_last`) |
| [examples/python/abi_net_depth.py](examples/python/abi_net_depth.py) | Python | Print the relay measurements of a running match (`BWR_SOURCE_NET`: round trip, waits for steps, slack, depth) and set the game's depth from an argument |
| [examples/python/abi_start_instances.py](examples/python/abi_start_instances.py) | Python | Start several games from one executable, each with its own `bwapi.ini` settings through `BWAPI_CONFIG_*` variables, and wait until each takes commands |
| [examples/c/read_units.c](examples/c/read_units.c) | C | Read the local player's units (no injection) |
| [examples/c/submit_move.c](examples/c/submit_move.c) | C | Send a move command and read its result |
| [examples/c/in_game_module.c](examples/c/in_game_module.c) | C | An in-game module: draw text, a box and an image, send a chat line, and take a click |
| [examples/c/overlay_pan.c](examples/c/overlay_pan.c) | C | An in-game module: drag the screen with the middle button and keep a key from the game, through the input callback |
| [examples/c/hide_interface.c](examples/c/hide_interface.c) | C | An in-game module: hide the game's own world or interface with `bwr_hide_ui`, toggled by a key, for a custom overlay |
| [examples/c/screen_filter.c](examples/c/screen_filter.c) | C | An in-game module: chat lines such as `/tint` put a filter over the game screen with `bwr_set_filter`, taken with the chat capture |
| [examples/c/outside_panel.c](examples/c/outside_panel.c) | C | A program outside the game: draws a translucent rounded panel with text in an installed font and counts the clicks inside it, which the game does not see (`bwr_open`, `bwr_render_wait`, `bwr_font_set`, `bwr_input_capture`, `bwr_input_poll`) |
| [examples/python/abi_panel.py](examples/python/abi_panel.py) | Python | The same from Python: a panel with text and a click count over a running game |
| [examples/c/unit_alerts.c](examples/c/unit_alerts.c) | C | A program outside the game: health bars on damaged units that shrink with their hit points, the minimap's dots drawn by the program, and a glass alert panel with a beep for each unit lost and attack (shapes placed on units and the minimap, `bwr_events_poll`, `bwr_sound_play`) |
| [examples/python/abi_events.py](examples/python/abi_events.py) | Python | The event queue from Python: a ring that follows each attacked unit for a second |
| [examples/python/abi_settings_tab.py](examples/python/abi_settings_tab.py) | Python | A tab of the program's own on the game's settings screen, whose checkbox the program reads through a server on 127.0.0.1 (`bwr_panel_html_set`) |
| [examples/python/abi_game_pictures.py](examples/python/abi_game_pictures.py) | Python | The game's own command icons written to TGA files, read from the game's data without the in-game DLL (`bwr_picture_read`) |
| [examples/c/sharp_overlay.c](examples/c/sharp_overlay.c) | C | An in-game module: draws at the resolution the game renders in a rounded panel with a shadow, an image sprite, a badge on a map point and a box that fits its text (`BWR_RESOLUTION_RENDER`, `bwr_image_set`, `bwr_text_size`) |
| [examples/dotnet/ObserverQuickstart](examples/dotnet/ObserverQuickstart/Program.cs) | C# | Read units on every new frame |
| [examples/dotnet/StartAndRead](examples/dotnet/StartAndRead/Program.cs) | C# | Start a game with the in-game DLL, wait for a match and print the local player's units |
| [examples/dotnet/CommandQuickstart](examples/dotnet/CommandQuickstart/Program.cs) | C# | Wait for the in-game DLL, send the local player's units a Move and read the command's result |
| [examples/dotnet/LobbyAutomation](examples/dotnet/LobbyAutomation/Program.cs) | C# | Start one or more games, list the menu screens and drive a single player lobby to its start |
| [examples/dotnet/MatchResult](examples/dotnet/MatchResult/Program.cs) | C# | Attach to a running game, follow a match and read who won from its last frame |
| [examples/dotnet/InGameOverlay](examples/dotnet/InGameOverlay/Module.cs) | C# | An in-game module as a NativeAOT library: a frame callback that draws text and tints the screen |

The C examples are also in the zip's `examples\`. The file header of each one says how to build and run it. Which example fits which step of a tool: [Building tools](docs/BUILDING-TOOLS.md#examples-by-step). The examples of BWAPI 4.4 bots are in [bwapi/README.md](bwapi/README.md#examples).

## Built with BWRAPI

### BWAPI 4.4 bots

`bwrapi-bwapi` runs BWAPI 4.4 bots on StarCraft: Remastered: AIModule DLLs, client programs and TournamentModules built with the BWAPI 4.4 headers, with no rebuild, and bots written in Python with the BWAPI 4.4 API. Its in-game BWAPI server, `bwrapi_bwapi.dll`, reads the game only through the public C ABI (`bwrapi.h` and the `bwrapi.dll` in the game) and fills BWAPI's `GameData`, so bots connect to it with the official protocol. Its launcher, `bwrapi-launcher`, takes the place of Chaoslauncher.

```powershell
pip install bwrapi-bwapi                 # installs bwrapi of the same version with it
bwrapi-run bot.py --inject               # a Python bot, in the running game
bwrapi-launcher run C:\Bots\MyBot.dll    # an AIModule DLL
```

Installing it, a first bot, the launcher, moving from BWAPI 4.4 and what differs from BWAPI 4.4: [bwapi/README.md](bwapi/README.md). Its packages also carry binaries built from BWAPI 4.4, under the LGPL-3.0 ([License](bwapi/README.md#license)).

## When something goes wrong

- `bwr_games` (Python `native.games()`, .NET `BwrSession.Games()`) lists the running games with their PID, bit width and whether the in-game DLL runs in them.
- Every failed call says why: `bwr_last_error` in C, the message of the exception in Python and .NET.
- The in-game DLL writes its log to `%LOCALAPPDATA%\BWRAPI\<game PID>\bwrapi.log`: code patches it could not place, `auto_menu`, the relay and the LAN tunnel.
- Symptoms, causes and fixes: [Troubleshooting](docs/TROUBLESHOOTING.md). Common questions: [FAQ](docs/FAQ.md).

## Known limitations

This section lists what BWRAPI does not do or does differently; the other documents link here. Each entry gives the condition and the reason. What a BWAPI 4.4 bot sees differently is in [bwapi/README.md, Known limitations](bwapi/README.md#known-limitations).

- **Game and system**: StarCraft: Remastered 1.23.10.13515 only, the x64 and the x86 game, on 64-bit Windows 10 or 11. Any other build is refused (`BWR_UNSUPPORTED_BUILD`), because BWRAPI reads a game only through the `Layout` of a build it knows; after a Blizzard patch the new build stays refused until a BWRAPI release adds it ([FAQ](docs/FAQ.md#what-happens-when-the-game-is-patched)). Connecting to a game works on Windows only.
- **Battle.net**: BWRAPI hosts a game (a map of the Maps folder, a game type, computer slots) and joins a listed public game by name, or a private one when the request carries its password, through the C ABI lobby calls or `auto_menu = BATTLE_NET`. Programs run in that match. No other Battle.net screen is driven ([details](bwapi/docs/BWAPI-COMPATIBILITY.md#battlenet)).
- **A game BWRAPI attached to**: a game that was already running when `bwrapi.dll` entered it has remapped its image, so BWRAPI cannot place code patches in it ([Architecture, Code patches](docs/ARCHITECTURE.md#code-patches)). There the loop callback while the match is paused comes from the in-game DLL's watch thread, and the `[relay]` keys that carry a match's turns have no effect. A game BWRAPI started has the patches ([What works where](#what-works-where)).
- **Match without the lobby**: `bwr_match_start` seats players, computers and observers of Melee and Use Map Settings, not the team game types (their lobby sets the teams up). More than one person needs a `[relay]` ([details](docs/BUILDING-TOOLS.md#starting-a-match-without-the-lobby)).
- **LAN tunnel**: it carries IPv4 only and needs the Bonjour service that comes with the game, and the games of one PC that join one room share the addresses of the other members, so only two games of one PC can be in a room together ([details](docs/BWAPI-INI.md#lan-tunnel)).
- **Relay**: this repository has no relay server; whoever uses `[relay]` writes one that follows [the frames of the relay protocol](docs/BWAPI-INI.md#frames). The keys that carry a match's turns work in a game with code patches; `room` works in any game. A relay that goes silent (a closed connection, or a network split the system does not report) is noticed after `[relay] timeout` seconds; if the game does not reconnect within eight seconds, the match waits for the relay and can only be left, and an observer that leaves is waited for as long as a player ([details](docs/BWAPI-INI.md#leaves-and-reconnection)).
- **Long matches in the x86 game**: the x86 game runs out of memory and ends when one match passes about 11 million frames, because the game's own record of the match grows with every frame. At speed 0 with the screen off that takes six to seven minutes. For long fast runs use the x64 game, or start a new match before that ([FAQ](docs/FAQ.md#why-does-the-x86-game-end-in-a-very-long-fast-match)).
- **`auto_menu`**: `game_type` takes the types the game's create dialog offers (three in single player, twelve in a network game). After more than 50 refused maps the menu stops driving ([`auto_menu` keys](docs/BWAPI-INI.md#auto_menu), [Troubleshooting](docs/TROUBLESHOOTING.md#the-auto_menu-stops-before-the-match)).
- **Writing the game**: commands go through the game's own command path and functions, and a few write the game's memory directly (a DAT rule table cell, a tile's explored flag, a player's color, the vision of a replay or an observer slot); nothing writes hit points, resources, positions or an arbitrary address ([Architecture, What a command writes](docs/ARCHITECTURE.md#what-a-command-writes)).

## Versions

The package version and the C ABI version are separate. The C ABI has a `major.minor` number (`bwr_abi_version`, `BWR_ABI_MAJOR`):

- A program works with any `bwrapi.dll` of the same ABI major number.
- A minor version only adds: new functions, sources and constants, columns at the end of a table, and fields at the end of a struct that has `size`.
- `bwrapi.native` refuses a `bwrapi.dll` of another major number when it loads it.

Package 1.0.0 carries C ABI 1.0. The Python packages `bwrapi` and `bwrapi-bwapi` share one version, and `bwrapi-bwapi` requires `bwrapi` of its own version. Changes are listed in [CHANGELOG.md](CHANGELOG.md).

## Build from source

Clone the repository and run `cargo xtask build`, `test` or `package`. `cargo xtask build core` (and `test core`, `package core`) builds only the C ABI, its bindings and the core packages, without the BWAPI sources; without a scope the commands build both products. Windows needs Rust, Visual Studio with the C++ desktop workload, the .NET 10 SDK and Python 3.11 or later, and for the BWAPI part also git. The build uses the installed Visual Studio and pins no toolset; it has been built and tested with Visual Studio 18 (2026). Requirements, options and what each command makes: [CONTRIBUTING.md](CONTRIBUTING.md#build-and-test).

## Documentation

- [docs/BUILDING-TOOLS.md](docs/BUILDING-TOOLS.md): choosing the interface, what the C ABI covers, one program from starting the game to the result of the match, the relay and matches without the lobby
- [docs/C-ABI.md](docs/C-ABI.md): C ABI reference (a task-to-call table, functions, status codes, sources and columns, commands)
- [docs/PYTHON.md](docs/PYTHON.md): Python guide to `bwrapi.native`
- [docs/BWAPI-INI.md](docs/BWAPI-INI.md): the `bwapi.ini` keys the core reads, the relay's frames, the LAN tunnel and several games
- [dotnet/BwrApi.Client/README.md](dotnet/BwrApi.Client/README.md): .NET binding
- [docs/FAQ.md](docs/FAQ.md): common questions
- [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md): symptoms, causes and fixes
- [bwapi/README.md](bwapi/README.md): BWAPI 4.4 bots on BWRAPI, with their own guides in [bwapi/docs](bwapi/docs) (Python bots, the launcher, moving from BWAPI 4.4, compatibility)
- [CHANGELOG.md](CHANGELOG.md): changes by version
- [CONTRIBUTING.md](CONTRIBUTING.md): building, testing, changing and releasing BWRAPI
- [llms.txt](llms.txt): a short guide for AI coding agents
- [skills/bwrapi](skills/bwrapi/SKILL.md): the same as a skill for AI coding agents. Copy the `skills/bwrapi` folder into your agent's skills folder (Claude Code: `.claude/skills/` of your project or of your home folder)
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): internal structure and how to add a game build, for contributors ([Korean](docs/ARCHITECTURE.ko.md))

## Issues and contributing

Open an issue on the [project repository](https://github.com/moccohello/bwrapi/issues). Please include:

- The game version (1.23.10), x64 or x86, and how the game was started (Battle.net, directly, `bwr_start`). For an unsupported build, the full `BWR_UNSUPPORTED_BUILD` message.
- The kind of program (C or C++, an in-game module, Python `bwrapi.native`, .NET), the call that failed with its status and message, and, if you can, a short program that shows the problem.
- The in-game DLL's log, `%LOCALAPPDATA%\BWRAPI\<game PID>\bwrapi.log`, and with a bot the BWAPI server's `bwrapi_bwapi.log` in the same folder.
- What you expected and what happened.

For a BWAPI 4.4 bot, include what [bwapi/README.md](bwapi/README.md#reporting-a-problem) lists. See [CONTRIBUTING.md](CONTRIBUTING.md) for building and changing BWRAPI. Report a security problem privately, with **Report a vulnerability** on the repository's Security tab, not in a public issue.

## License

[MIT](LICENSE). The core packages, the Python package `bwrapi`, `bwrapi-windows.zip` and the NuGet package `BwrApi.Client`, hold no BWAPI code. The components built into `bwrapi.dll` and `bwrapi-inject.exe` are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), which every package that carries them holds. The BWAPI packages also carry binaries built from BWAPI 4.4 (LGPL-3.0): [bwapi/README.md, License](bwapi/README.md#license).
