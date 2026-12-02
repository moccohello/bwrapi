---
name: bwrapi
description: >-
  Build programs for StarCraft: Remastered with BWRAPI: launchers and matchmaking clients, overlays and
  stats tools, spectator and replay tools, training environments, and BWAPI 4.4 bots in Python or C++.
  Use this skill whenever the user wants to read StarCraft: Remastered game state, send it commands, start
  the game or drive its menus and lobby, draw on its screen, or run or port a BWAPI bot on Remastered, and
  whenever bwrapi, a `bwr_` call, `bwrapi.native`, `bwrapi_bwapi`, `BwrApi.Client`, `bwrapi-launcher` or
  `bwrapi-run` appears, even if the user only says "a StarCraft tool" or "a Brood War bot on Remastered".
---

# BWRAPI

BWRAPI gives a program the StarCraft: Remastered game: start it, drive its menus and lobby, start a match, read every unit each frame, send commands, draw on the screen. The core is one C ABI (`bwrapi.dll`) with a Python binding (`bwrapi.native`, package `bwrapi`) and a .NET binding (`BwrApi.Client`). A separate package, `bwrapi-bwapi`, is a BWAPI 4.4 server built on that ABI with a launcher, so existing BWAPI bots run. Windows only, and one supported build of the game, x64 and x86.

Take every name from the documents and examples linked here, not from memory: the calls are many and regular, and a name that looks right but does not exist costs the user a run with a real game to find out. `llms.txt` at the repository root is the index of all of them: <https://github.com/moccohello/bwrapi/blob/main/llms.txt>

## Before writing code

1. Ask what the user is building, then pick the interface from the table below. The interface decides everything else.
2. Install the package of the user's language and interface. A program on the C ABI: Python `pip install bwrapi` (64-bit Python 3.11 or later, import `bwrapi.native`), .NET `dotnet add package BwrApi.Client`, C and C++ `bwrapi-windows.zip` from the repository's releases. A BWAPI 4.4 bot: `pip install bwrapi-bwapi` (import `bwrapi_bwapi`, the commands `bwrapi-run` and `bwrapi-launcher`; it installs `bwrapi` of the same version with it), or `bwrapi-bwapi-windows.zip` without Python. `native.games()` (C `bwr_games`, .NET `BwrSession.Games()`) lists the running games with their process ids and bit widths; with `bwrapi-bwapi`, `bwrapi-launcher doctor` also checks a bot's files.
3. Attach only to a game the user asked you to use. A reader or a bot acts on the StarCraft they may be playing.

## Pick the interface

| The user wants | Interface | Must be in the game | Start from |
|---|---|---|---|
| Read the game (stats, analysis), or show information over or beside it from one program of the user's own | C ABI: `bwr_open`, Python `native.Session.open`, .NET `BwrSession`. An overlay of this kind is the program's own window (always on top, placed over the game window), drawn with the program's own toolkit | Nothing | `examples/python/abi_read_units.py`, `examples/c/read_units.c`, `examples/dotnet/ObserverQuickstart` |
| Send commands, select, post keys and mouse | The same session | The in-game DLL | `examples/python/abi_groups.py`, `examples/python/abi_input.py`, `examples/c/submit_move.c`, `examples/dotnet/CommandQuickstart` |
| Start the game, drive menus and lobby, run matches and read results (launcher, tournament runner, training loop) | `bwr_start`, `bwr_stage`, `bwr_lobby_*`, `bwr_menu_*` (a `bwr_menu_read` row has the control's rectangle `left`, `top`, `right`, `bottom` and its `kind`, `BWR_MENU_KIND_*`), `bwr_acquire_last` | The in-game DLL (`bwr_start` puts it in) | `examples/python/abi_lobby.py`, `examples/python/abi_start_instances.py`, `examples/python/abi_match_result.py`, `examples/dotnet/LobbyAutomation`, `examples/dotnet/MatchResult` |
| Start a match a server decided, with no lobby screen (matchmaking, ladder) | `bwr_match_start` | The in-game DLL; a relay for more than one person | `examples/python/abi_direct_match.py` |
| Draw on the game's own screen, hide or tint its interface, take the player's mouse and keyboard, from one program of the user's own (`bwr_open`, no module of its own in the game) | C ABI: `bwr_open`, `bwr_draw`, `bwr_render_wait`, `bwr_input_capture`, `bwr_input_poll`, `bwr_hide_ui`, `bwr_tint_ui`, `bwr_tint_units`, `bwr_cursor_scale`, `bwr_cursor_read`, `bwr_world_height`, `bwr_input_text`; Python `Session.open`, `draw`, `render_wait`, `input_capture`, `input_poll`, `input_text`, `hide_ui`, `tint_ui`, `world_height`; .NET `BwrSession` of the same names. To take the console off the screen, hide it (`BWR_PART_HUD`) and ask `bwr_world_height(session, 1)` so the world fills the screen; the place of a hidden console stays dark without it, and its clicks stay the game's own, so capture them with `bwr_input_capture`. A user who asks for "one exe" wants this or the first row: say which one you chose and why (this one draws on the game's own screen, the first row in a window of its own) | The in-game DLL (`CAP_SCREEN`) | `examples/c/outside_panel.c`, `examples/python/abi_panel.py` |
| Capture chat, or run code on the game's thread (`bwr_set_frame_callback`, `bwr_set_loop_callback`, `bwr_set_input_callback`, `bwr_set_render_callback`), or measure text in the game's own font | An in-game module: the user's own DLL opening `bwr_open_self` | The module itself | `examples/c/in_game_module.c`, `examples/c/hide_interface.c`, `examples/c/overlay_pan.c`, `examples/dotnet/InGameOverlay` |
| Draw sharp, at the resolution the game renders in: rounded or soft-edged shapes, images, text in an installed font, a badge on a map point, a box that fits its text | A draw list of `BWR_RESOLUTION_RENDER` from either kind of session, with `bwr_image_set` (or `bwr_image_share` for another process's Direct3D 11 texture; `bwr_image_state` says when it is ready), `BWR_SHAPE_SPRITE`, `bwr_font_set` with the `font` column of a text shape, `BWR_COORDINATES_MAP_ANCHOR` and `bwr_text_size`; the `BwrShape` columns are listed in the C ABI reference | The in-game DLL (`CAP_SCREEN`; `CAP_COMPOSER` for the smoothed shapes) | `examples/c/sharp_overlay.c`, `examples/c/outside_panel.c`, `examples/python/abi_panel.py` |
| Put shapes on units, buildings, console parts or the minimap that follow them, animate them, show glass, or draw the game's own icons and wireframes | A draw list from either kind of session: `BwrShape` `target` (`BWR_TARGET_UNIT`, `PART`, `CONTROL`, `MINIMAP`, `SCREEN`), `layer`, `key` with `duration`, `ease` and `enter_*`, `backdrop_blur`; `bwr_target_read` for a target's rectangle; `bwr_image_game` for the game's pictures (gray masks the sprite's `color` multiplies; with `BWR_IMAGE_FLAG_TINT` the sprite draws them wholly in its `color`; `bwr_image_state` says when one is ready). The minimap's unit dots are one picture: hide them with `BWR_PART_MINIMAP_UNITS` and draw your own on `BWR_TARGET_MINIMAP`; the slots of a selection of several units are `BWR_TARGET_CONTROL` with the screen `StatData` and the control id | The in-game DLL (`CAP_SCREEN`, and `CAP_SCREEN_PARTS` for targets and `bwr_target_read`; `CAP_COMPOSER` for glass); the world layers are under the fog of war, `BWR_LAYER_WORLD` over it and under the game menus; `Viewport.menu_open` says a game menu is open | `examples/c/unit_alerts.c`, `examples/python/abi_events.py` |
| React to what happens in the match (units made, lost or attacked, units a building trains, research, pings; `BWR_EVENT_TRAIN_*` leave out a worker's building and an addon, and a hatching egg is `TRAIN_COMPLETE`), play sounds, mute or replace the game's own | `bwr_events_subscribe`, `bwr_events_poll`; `bwr_sound_set`, `bwr_sound_play`, `bwr_sound_stop`; `bwr_sound_rule` and `BWR_EVENT_GAME_SOUND` for the game's own sounds. Python `Session.events_subscribe`, `events_poll`, `sound_set`, `sound_play`, `sound_stop`, `sound_rule`; .NET `EventsSubscribe`, `EventsPoll`, `SoundSet`, `SoundPlay`, `SoundStop`, `SoundRule` | The in-game DLL (`CAP_EVENTS`, `CAP_SOUND`); a game rule and the game-sound event need `CAP_GAME_SOUNDS`, set only in a game started with `bwr_start`, not in one attached to later | `examples/c/unit_alerts.c`, `examples/python/abi_events.py` |
| Put the tool's own settings on the game's settings screen (a tab), or other HTML into a web panel's page | `bwr_panel_html_set(session, "OptionsPanel", html)` with a `<script async src>` from the tool's own server on 127.0.0.1; the script builds the tab in the game's page and talks back to that server (which answers with `Access-Control-Allow-Origin`). Python `Session.panel_html_set`; .NET `BwrSession.PanelHtmlSet`. A page already open takes the HTML the next time it opens; closing the session takes it off | The in-game DLL (`CAP_PANEL_HTML`), early or late | `examples/python/abi_settings_tab.py` |
| Show the game's own icons, wireframes or unit pictures in the tool's own window or page | `bwr_picture_read` (the game's executable or install folder, many ids of one `BWR_GAME_IMAGE_*` kind in one call, `max_side` the longer side wanted, `BWR_IMAGE_FLAG_TINT` and `BWR_IMAGE_FLAG_SD` the flags), `bwr_picture_release`. Python `native.picture_read`; .NET the static `BwrSession.PictureRead`. It reads the install's data files in the calling thread: keep it off a frame callback | Nothing (no session, no running game, no in-game DLL) | `examples/python/abi_game_pictures.py` |
| Watch or analyze a replay | The same session; `bwr_replay_commands` | Nothing to read, the in-game DLL to seek or control | `examples/python/abi_replay_commands.py` |
| A bot with BWAPI's unit objects, events and latency compensation | A BWAPI 4.4 bot on the package `bwrapi-bwapi`: Python `bwrapi_bwapi`, or a C++ AIModule DLL | The BWAPI server, which `bwrapi-run --inject` or `bwrapi-launcher run` puts in | `bwapi/examples/bot.py`, `bwapi/examples/observe.py` (watching without a bot class) |

The examples are in the repository, not in the installed packages: <https://github.com/moccohello/bwrapi/tree/main/examples> for the C ABI (`python`, `c`, `dotnet`) and <https://github.com/moccohello/bwrapi/tree/main/bwapi/examples> for BWAPI bots. Read the one for the task before writing, and keep its waits and failure handling: the snippets below leave them out.

## What decides whether a call works

Most failed first attempts come from one of these, so settle them before writing the body of the program.

- **What is in the game.** Reading needs nothing in the game. Commands, lobby and menu requests and results need the in-game DLL (`bwr_start` loads it as the game starts; `bwr_inject`, `Session.attach(pid)` or `bwrapi-inject` put it into a running game). Drawing, images, fonts, hiding or tinting the interface, the screen filter, events, sounds and the player's input capture need the in-game DLL (`CAP_SCREEN`) and work from a program outside the game (`bwr_open`) as from a module inside it (`bwr_open_self`); without the DLL a call from outside gets `BWR_NO_DLL`. Chat capture and the callbacks work only in a module running inside the game, and a program outside gets `BWR_UNSUPPORTED`.
- **Who started the game.** A game BWRAPI started takes a few code patches that an attached game does not. They matter for a relay that carries a match's turns, for `bwr_match_start` with more than one person, and for callbacks while a match is paused.
- **Ask first.** `bwr_capabilities` (Python `session.capabilities() & abi.CAP_COMMANDS`) says what this session can do now. Check the bit instead of learning from a failed call: `CAP_SCREEN_PARTS` for shapes on targets and `bwr_world_height`, `CAP_EVENTS`, `CAP_SOUND`, and `CAP_GAME_SOUNDS` for the game's own sounds, which a game started with `bwr_start` has and an attached one does not.

## The tables most programs read

A frame carries one table per subscribed source, each a set of columns with one value per row. The C ABI reference lists every source and column; these cover most tools.

| Source | Rows | Columns to start with |
|---|---|---|
| `PLAYERS` | One per active player | `id`, `race` (0 Zerg, 1 Terran, 2 Protoss), `name`, `minerals`, `gas`, `supply_used_<race>` and `supply_total_<race>` (half units), `victory` |
| `UNITS` | One per unit | `id`, `unit_type`, `owner`, `x`, `y`, `completed` |
| `UNIT_COUNTS` | One per player and unit type | `player`, `unit_type`, `all`, `completed`, `killed`, `dead`. Counting units by type is already done here |
| `GAME` | One | `local_result` (1 victory, 2 defeat, 0 until decided) |
| `VIEWPORT` | One | `x`, `y` (the map pixel at the screen's top left), `zoom`, `screen_width`, `screen_height` (the game screen in its own pixels, 480 high; the window's client area shows it stretched), `render_width`, `render_height` (the pixels the game renders in, which a `BWR_RESOLUTION_RENDER` draw list counts; unknown before the in-game DLL has seen the game draw) and `hd` (1 for HD graphics). `width` and `height` are the part of the map in view, not the screen |

- The frame itself has `local_player` (255 in a replay or an observer slot: there is no "my" player then), `game_frame` and `match_id`.
- A table is the frame's member named as its source in lower case (`frame.players`, `frame.unit_counts`, `frame.game`), missing (`None`, `NULL`) when it was not subscribed or could not be read. Reading a column: Python `native.column(table, "minerals")[row]`; .NET the column name in PascalCase on the table, `players.Minerals[row]`, with the table a nullable struct on the frame (`frame.Players!.Value`); C as in `read_units.c`.
- The numbers in `unit_type`, `order`, `weapon`, `upgrade_type`, `tech_type` and `player_type` have names in every language: a `unit_type` of 7 is `BWR_UNIT_TYPE_TERRAN_SCV` in C, `abi.UNIT_TYPE_TERRAN_SCV` in Python and `UnitType.TerranScv` in .NET (the "Type numbers" section of the C ABI reference lists them all). With `bwrapi-bwapi` installed, `bwrapi_bwapi.UnitType(number)` also gives the name and the rules (`getName()`, `isWorker()`, `isBuilding()`), with no game running.
- `acquire` alone reads the frame the game is at, which suits a program that looks once a second. `step` waits for a frame newer than the last one acquired, which suits a program that handles every frame.

## Recipes

Read the game from another process, nothing injected (Python):

```python
from bwrapi import native

abi = native.abi
running = native.games()                         # RunningGame(pid, bits, in_game_dll, window) each; empty when no game runs
with native.Session.open(running[0].pid) as session:
    session.subscribe(abi.SOURCE_UNITS)          # only the tables you read: fewer sources, faster read
    lease = session.acquire()                    # None: no match is running
    with lease as frame:
        units = frame.units
        ids, types, xs, ys = (native.column(units, name) for name in ("id", "unit_type", "x", "y"))
```

Start a game, run one match, read its result (Python; `abi_lobby.py` and `abi_match_result.py` are the complete programs):

```python
pid = native.Session.start_game(game_exe)
with native.Session.open_with_commands(pid, 120) as session:
    # wait until session.stage() is STAGE_MENU with STAGE_FLAG_IMAGES_READY in its flags
    session.lobby_create(abi.LOBBY_SINGLE_PLAYER, "maps/(2)Boxer.scm", race=abi.RACE_TERRAN).wait(60_000)
    session.lobby_set_slot(1, abi.SLOT_COMPUTER, abi.RACE_PROTOSS).wait(60_000)
    session.lobby_start().wait(60_000)
    session.subscribe(abi.SOURCE_PLAYERS | abi.SOURCE_GAME)   # before the match ends, or the result is not kept
    ...                                                       # step, acquire, read, submit until the match is over
    with session.acquire_last() as last:                      # the last frame of the match that ended
        victory = native.column(last.players, "victory")
```

A match that is decided does not end by itself: the game puts its result dialog over the running match and waits for the player, the stage stays `STAGE_MATCH`, and a lobby request made then fails with "a match is running". A program that runs matches unattended reads `local_result` (or a player's `victory`) in the frames of the running match, and once it is decided leaves with `session.submit(abi.command_leave())`, then waits for the menu stage before the next lobby request. The local player's id is not always 0, also in a single player match: take it from the frame's `local_player`.

`bwr_games` (Python `native.games()`, .NET `BwrSession.Games()`) lists the running games with each one's process id, bit width, whether the in-game DLL runs in it and its window handle, and needs no session: a program that attaches finds its game there instead of asking the user for a process id, and an overlay places its window by the handle. No call closes the game: a program that started one has its process id from the start call and ends that process itself when it is done.

A BWAPI bot in Python (package `bwrapi-bwapi`), run with `bwrapi-run bot.py --inject` against a game that is in a match or about to be:

```python
from bwrapi_bwapi import AIModule, Broodwar

class Bot(AIModule):
    def onFrame(self):
        me = Broodwar.self()
        if me is None or Broodwar.isReplay():
            return
        Broodwar.drawTextScreen(10, 10, "frame %d", Broodwar.getFrameCount())
```

An existing C++ BWAPI 4.4 bot (an x86 AIModule DLL) runs unchanged with `bwrapi-bwapi`: `bwrapi-launcher doctor <bot>.dll`, then `bwrapi-launcher run <bot>.dll`. Moving a whole BWAPI setup over (its `bwapi.ini`, `bwapi-data`, client programs, tournament modules) is in the porting guide below.

## Names across languages

Look a task up in the C ABI reference's "Find a call by task" table, which names C functions. The Python method is the function without `bwr_` (`bwr_lobby_create` is `session.lobby_create`), the .NET method the same in PascalCase (`BwrSession.LobbyCreate`). The one exception is `bwr_start`: `Session.start_game`, `BwrSession.StartGame`. Constants drop the prefix the same way: `BWR_SOURCE_UNITS` is `abi.SOURCE_UNITS` and `BwrSource.Units`. Struct fields keep their C names in Python and take PascalCase in .NET: the `pid`, `bits`, `in_game_dll` and `window` of a `bwr_games` row are `game.pid` in Python and `game.Pid`, `game.Bits`, `game.InGameDll`, `game.Window` in .NET. The calls the tables above do not name, with their Python methods: `bwr_subscribe`, `bwr_step`, `bwr_acquire`, `bwr_release` (the frame loop), `bwr_close`, `bwr_abi_version` and `bwr_last_error` (the library and its messages), `bwr_submit` and `bwr_result_poll` (commands), `bwr_key` and `bwr_mouse` (`key`, `mouse`), `bwr_set_filter`, `bwr_chat_capture` and `bwr_chat_next` (an in-game module), `bwr_panel_open`, `bwr_panel_send`, `bwr_panel_next` and `bwr_panel_close` (the Battle.net panels), `bwr_game_save`, `bwr_file_copy`, `bwr_config_apply`, `bwr_config_string`, `bwr_config_int` and `bwr_instance_number`. Commands are built with `bwr_command_<kind>(...)`, Python `abi.command_<kind>(...)`, .NET `BwrCommandBatch`.

## Mistakes worth avoiding

- **Treating a status as generic.** `BWR_GONE` means only that the game exited, so a retry loop stops on it and on nothing else. `BWR_NO_DLL` means wait for the in-game DLL or load it. `BWR_UNSUPPORTED` means calling again changes nothing. `BWR_FAILED` has its reason in the message. Python raises a subclass of `NativeCallError` for each.
- **Reading raw cells as display values.** C ABI cells are the game's own values: hit points, shields and energy are in 1/256 units, supply in half units. A cell that could not be read holds the type's sentinel (the maximum for unsigned, the minimum for signed), and a table that was not read is `NULL` or `None`.
- **Holding a frame or sharing a session.** A frame is valid until it is released; use a session from one thread. The loop is step (wait), acquire, read, release.
- **Drawing in the wrong pixels.** A draw list counts the 480-row game screen by default (`BWR_RESOLUTION_GAME`); a `BWR_RESOLUTION_RENDER` list counts the `Viewport` `render_width` by `render_height`, which are unknown until the game has drawn a screen, so size its shapes from them and measure text with `bwr_text_size` instead of guessing a font's width (a text in a font of `bwr_font_set` is measured on any thread, the game's own font on the game's thread only). Text in the game's own font is drawn in the TrueType font above the sprites and shapes of every list; text in a font of `bwr_font_set` is drawn in its list's order.
- **Leaving `size` unset in C.** A struct with a `size` field takes the caller's `sizeof` before the call, for input and output alike: `BwrStage stage = { sizeof stage };`. The Python and .NET session methods fill it.
- **Expecting a BWAPI command to return its result.** It does not, as in BWAPI: check later frames. The C ABI does return results (`bwr_result_wait`, `bwr_result_message`).
- **Blocking the game.** A Python bot in sync mode (the default) freezes the game while `onFrame` runs; keep it short or use `--mode async`. A minimized game window stops the game and the bot.
- **Running the game and the program at different privilege levels.** Both as administrator, or both not; otherwise opening the game fails with Windows error 5.
- **Starting `StarCraft.exe` bare.** A game a program starts needs `-launch` (`bwr_start` and the launcher pass it), and a second game beside a running one needs the other-instances flag.

## Checking the result

Without a running game you can check only that the code imports, that names resolve (the `.pyi` stubs, a type checker, compiling against `bwrapi.h`) and that errors are handled (a process id that does not exist gives `BWR_GONE`). Say so to the user instead of claiming the program works. With a game: `native.games()` (`bwr_games`, `BwrSession.Games()`) lists it, and so does `bwrapi-launcher doctor` with `bwrapi-bwapi`; the log `%LOCALAPPDATA%\BWRAPI\<game PID>\bwrapi.log` has what the in-game DLL reports, and `bwrapi_bwapi.log` in the same folder shows a bot connecting to the BWAPI server; and a bot that draws in `onFrame`, or a program or module that calls `bwr_draw`, shows its text on the game screen.

## Where to look

All under <https://github.com/moccohello/bwrapi/blob/main/>.

- `docs/BUILDING-TOOLS.md`: which interface, what the C ABI covers, one program from starting the game to the result of the match, relay and match start without the lobby. Read this first for any tool that is not a bot.
- `docs/C-ABI.md`: every function, status code, table column and command, with a task-to-call table. It is large: search it for the call, do not read it whole.
- `docs/PYTHON.md`: the `bwrapi.native` binding.
- `docs/BWAPI-INI.md`: the `bwapi.ini` keys the core reads, the relay's frames, the LAN tunnel, several games.
- `bwapi/README.md`: BWAPI 4.4 bots on the package `bwrapi-bwapi`: install, a first bot, running a bot.
- `bwapi/docs/PYTHON.md`: the BWAPI API in Python and `bwrapi-run`.
- `bwapi/docs/PORTING.md`: moving a BWAPI 4.4 bot or setup over.
- `bwapi/docs/BWAPI-COMPATIBILITY.md`: what differs from BWAPI 4.4, the `bwapi.ini` keys that only the server and the launcher read.
- `bwapi/docs/LAUNCHER.md`: launcher commands and where a bot runs.
- `dotnet/BwrApi.Client/README.md`: the .NET binding.
- `docs/TROUBLESHOOTING.md`: an error message to its cause and fix. Go here as soon as a run fails.
