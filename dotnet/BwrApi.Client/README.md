# BwrApi.Client

.NET binding of the BWRAPI C ABI 1.0. BWRAPI lets a program read and drive StarCraft: Remastered 1.23.10 (x64 and x86 games). This package reads a running game as column tables, one table per source (units, players, bullets, terrain and more); reading injects nothing into the game. The package carries `bwrapi.dll` and `bwrapi-inject.exe` for x64 and x86 .NET processes (`runtimes/win-x64`, `runtimes/win-x86`); Windows only, .NET 10 or later. An x64 program reads x64 and x86 games; an x86 program reads only x86 games, and `bwr_open` of an x64 game from it throws `BwrException` with `BwrStatus.Unsupported`.

BWRAPI is an unofficial project, not made or endorsed by Blizzard Entertainment. It puts a DLL into the game and reads its memory, which can go against Blizzard's terms; using it is your responsibility. Read the [notice](https://github.com/moccohello/bwrapi#bwrapi) in the project README first.

## Install

From NuGet:

```
dotnet add package BwrApi.Client
```

## Quickstart

Start StarCraft: Remastered, read its units, print yours. In an empty folder:

```
dotnet new console -n Quickstart
cd Quickstart
dotnet add package BwrApi.Client
```

Replace `Program.cs` with this ([examples/StartAndRead](https://github.com/moccohello/bwrapi/blob/main/examples/dotnet/StartAndRead/Program.cs)), then run it with the path of `StarCraft.exe` (the default in the first line is the x64 game of a Battle.net install):

```csharp
using BwrApi.Client;
using BwrApi.Native;

string executable = args.Length > 0 ? args[0] : @"C:\Program Files (x86)\Battle.net\StarCraft\x86_64\StarCraft.exe";
try
{
    uint processId = BwrSession.StartGame(new BwrGameStartOptions(executable));
    using BwrSession session = BwrSession.OpenWithCommands(processId, TimeSpan.FromSeconds(60));
    session.Subscribe(BwrSource.Units | BwrSource.Players);
    Console.WriteLine("Start a match in the game (a single player game is enough); your units are printed here.");
    while (true)
    {
        if (!session.Step(TimeSpan.FromSeconds(1)) || !session.TryAcquire(out BwrFrameLease? lease))
        {
            Thread.Sleep(100); // no match is running yet, or no new frame
            continue;
        }
        using (lease)
        {
            ref readonly BwrFrame frame = ref lease.Frame;
            BwrUnits units = frame.Units!.Value;
            for (int row = 0; row < (int)units.Rows; row++)
            {
                if (units.Owner[row] == frame.LocalPlayer)
                    Console.WriteLine($"{frame.GameFrame}: unit {units.Id[row]} type {units.UnitType[row]} at {units.X[row]},{units.Y[row]}");
            }
        }
    }
}
catch (Exception error) when (error is BwrException or BwrLibraryException or TimeoutException)
{
    Console.Error.WriteLine($"stopped: {error.Message}"); // the game cannot be started, or it ended
    return 1;
}
```

```
dotnet run -- "C:\Program Files (x86)\Battle.net\StarCraft\x86_64\StarCraft.exe"
```

The game starts with the in-game DLL in it. Open a single player game against the computer, and the program prints your units on every new frame. `StartGame` gives the game the `-launch` argument a program that starts it needs; `BwrGameStartOptions.Arguments` replaces it.

If another StarCraft is already running, `StartGame` starts nothing and throws `BwrException` with `BwrStatus.OtherGame`: close that game, or start beside it with `new BwrGameStartOptions(executable) { Flags = BwrStartFlags.OtherInstances }` (set it on every start after the first).

## Examples

Each is a small program of its own in [examples/dotnet](https://github.com/moccohello/bwrapi/tree/main/examples/dotnet), built with the tests.

| Example | Shows |
|---|---|
| [ObserverQuickstart](https://github.com/moccohello/bwrapi/blob/main/examples/dotnet/ObserverQuickstart/Program.cs) | Reading only: prints the local player's units on every new game frame of the game whose process id is given. It subscribes to the sources, waits for each new frame with `Step`, reads it with `TryAcquire`, and ends when the game process is gone. |
| [CommandQuickstart](https://github.com/moccohello/bwrapi/blob/main/examples/dotnet/CommandQuickstart/Program.cs) | Waits for the in-game DLL with `OpenWithCommands`, reads the local player's units and sends them a Move with `Submit`, then reads the command's result with `ResultPoll`. |
| [LobbyAutomation](https://github.com/moccohello/bwrapi/blob/main/examples/dotnet/LobbyAutomation/Program.cs) | Starts one or more games with `StartGame` (`BwrStartFlags.OtherInstances` lets several run), lists the open menu screens with `MenuRead`, and drives the lobby of a single player game to its start with `LobbyCreate`, `LobbySetSlot` and `LobbyStart`. |
| [MatchResult](https://github.com/moccohello/bwrapi/blob/main/examples/dotnet/MatchResult/Program.cs) | Puts the in-game DLL into a running game with `Attach`, follows a match, and reads who won from the last frame of the finished match with `TryAcquireLast`. |
| [InGameOverlay](https://github.com/moccohello/bwrapi/blob/main/examples/dotnet/InGameOverlay/Module.cs) | A module that runs inside an x64 game (published with NativeAOT and loaded with `Inject`): a frame callback that draws text with `Draw`, and a screen tint with `SetFilter`. |

- **Building InGameOverlay outside this repository.** Inside the repository its `InGameOverlay.csproj` references the library project, so it builds with the tests. To build a copy of the folder against the NuGet package only, replace `<ProjectReference Include="..\..\..\dotnet\BwrApi.Client\BwrApi.Client.csproj" />` in the copy by `<PackageReference Include="BwrApi.Client" Version="1.0.0" />` (the package version you installed).
- **Publishing the InGameOverlay module** needs the C++ build tools of Visual Studio (the NativeAOT linker), and `vswhere.exe` (in `C:\Program Files (x86)\Microsoft Visual Studio\Installer`) on `PATH`; the build stops with `MSB3073` for `vswhere.exe` without it. Publish it and load the DLL into a running x64 game; .NET NativeAOT does not support x86 Windows, so a module for an x86 game is a C DLL ([in_game_module.c](https://github.com/moccohello/bwrapi/blob/main/examples/c/in_game_module.c)):

  ```
  dotnet publish examples\dotnet\InGameOverlay -c Release -r win-x64 -p:PublishAot=true -p:NativeLib=Shared -o overlay
  ```

  ```csharp
  BwrSession.Inject(processId, @"overlay\InGameOverlay.dll", "overlay_callwndproc");
  ```

- `Step` waits for a newer game frame; it returns false on timeout and at once when no match is running. `TryAcquire` returns false when no match is running. Both throw `BwrException` when the game process is gone, so catch it to end the loop cleanly.
- Tables and column spans stay valid until the lease is disposed. Use a session from one thread at a time.
- `frame.Flags` is the enum `BwrFrameFlags` (`Torn`, `Replay`, `Observer`). Text columns are `BwrText32` and `BwrText256`; all text is UTF-8 and `ToString()` decodes it. A text value converts implicitly to `ReadOnlySpan<byte>` (it is an inline array of bytes), the bytes up to the first NUL.
- A value that could not be read is the type's sentinel (the maximum for unsigned types, the minimum for signed ones); a value that is known to be nothing is 0 or BWAPI's None id (228 for a unit type). A unit id is `(slot + 1) | uniqueness << 16`; 0 is no unit.
- `BwrSession.Open` and `StartGame` check `bwrapi.dll` on first use and throw `BwrLibraryException` when it is not found, is of the other pointer width than the process (the message names the width and the `runtimes` folder of the package that holds the right one), or implements another C ABI major version. To load a particular file, call `BwrLibrary.Load(path)` before anything else; `Load()` checks the default one.
- A call that the game refuses throws `BwrException` with the native status in `Status` and the native message, which says what failed and what to do. `BwrStatus.Gone` means only that the game process exited. `BwrStatus.Failed` means the call was tried and failed for a reason the message names (the process cannot be opened, with a privilege difference between the game and the program named; a window or panel that is not there yet; a menu screen that closed): calling again may work once that changes. `BwrStatus.Unsupported` means this session, game or system cannot do it and calling again does not change that (an in-game call on a session from `Open`). `BwrStatus.NoDll` means the game runs no in-game DLL, or one of another build than this library: wait for `BwrCapabilities.Commands`, or put the DLL in with `Attach`.
- A session is closed by `Dispose` once the calls running on other threads have returned; later calls throw `ObjectDisposedException`.
- Starting a game: `BwrSession.StartGame(new BwrGameStartOptions(executable) { ... })` starts a game and loads `bwrapi.dll` (the in-game DLL) into it as it starts up; for a game of the other pointer width than this process it takes the other width's `bwrapi.dll` from the package's `runtimes` folder. `Environment` adds variables for that game (per-instance BWAPI settings as `BWAPI_CONFIG_<SECTION>__<KEY>`), and `Flags = BwrStartFlags.OtherInstances` lets a game start while others from the same executable run. The DLL installs after the call returns: `BwrSession.OpenWithCommands(processId, timeout)` returns the session once it takes commands. For a game that already runs, `BwrSession.Attach(processId, timeout)` puts the in-game DLL in (the package's `bwrapi.dll` of the game's pointer width) and returns the session once it takes commands; `InjectDll` only loads it. `Stage()` and `Capabilities()` tell where the game is and what the in-game DLL can do.
- Lobby: `LobbyCreate` (single player, local network or Battle.net host or join; any game type the create screen offers: all but `LADDER` in a network game, three in single player), `LobbySetSlot`, `LobbyMove`, `LobbyStart`, `LobbyCancel` and `MatchStart` (a match from a description of its players, without the lobby screens) return a `BwrRequest` (one runs at a time). `Poll`, `Wait` and `WaitAsync` return its `BwrOutcome` (the same type a command's `ResultPoll` returns; `Wait` is one native call that cannot be cancelled, so a long wait uses `WaitAsync`, which takes a `CancellationToken`): `State` is `Ok` only once its effect shows in the game, `Failed` (and `Unavailable`, `NotExecuted` for commands) comes with the reason in `Message`, and `Expired` when the game no longer keeps the outcome (it keeps the newest 64 requests). `LobbyRead` shows the lobby's slots: the 8 player slots, then the 4 observer slots (`None` in a lobby without them), and the local player's slot. A network lobby's host opens and closes an observer slot with `LobbySetSlot`; `LobbyMove` moves a player between slots (the host any player, a joined player only itself, between a player and an observer slot).
- Menu screens: `MenuRead` lists the game's open menu screens and their controls, `MenuEntry` reads an entry of a list or combo box, and `MenuPress` and `MenuSelect` press a control and pick an entry (each returns a `BwrRequest`).
- Panel pages: `PanelHtmlSet(panel, html)` puts HTML into the page of a web panel, such as a tab of the program's own on the settings screen (`OptionsPanel`), each time the game serves it while the session is open; null takes it off (`Capabilities()` has `PanelHtml`; [A tab on the settings screen](https://github.com/moccohello/bwrapi/blob/main/docs/BUILDING-TOOLS.md#a-tab-on-the-settings-screen)).
- Web panels: `PanelOpen(panel)` connects to a Battle.net web panel such as `GameCreatePanel`, `PanelSend(panel, endpoint, dataJson)` sends it a message as its own page does, `PanelNext(panel, timeout)` returns the game's next message as JSON `{"endpoint":...,"data":...}` (null when none came in time), and `PanelClose(panel)` closes the connection. A change holds only while its connection is open, and the game answers only the newest connection to a panel, so opening one takes it from the screen's own page until the game loads the panel again.
- Commands (the in-game DLL must run in the game; a session opened before the DLL went in sends them once it is in): build a `BwrCommandBatch` with one method per command kind (`batch.Move(unitIds, x, y)`, `batch.PrintText("hello")`; it keeps copies of the unit ids and text, so no pointers are needed) and `Submit(batch)` queues them in order and returns the ids (it allocates the id array; `Submit(batch, ids)` writes the ids into a span you give), and `Clear()` the batch for the next round. `ResultPoll(id)` or `ResultWait(id, timeout)` return the `BwrOutcome` of a command or a request id: `BwrResultState.Pending` until the frame boundary runs the command, `Failed`, `Unavailable` or `NotExecuted` with the reason in `Message`, `Expired` for a command older than the last 1024 the game keeps. `Stage`, `LobbyCreate`, `LobbySetSlot`, `LobbyRead` and `ResultPoll` fill the `Size` of their structs too; in a raw `BwrNative` call, set `Size` and pass the element size of `BwrCommand` yourself.
- Selection and groups: `Select`, `SelectAdd` and `SelectRemove` take 1 to 12 unit ids, `GroupSet` and `GroupAdd` store or add the selection in group `Slot`, and `GroupSelect` recalls group `Slot` as its number key does (the group kinds name no units); an order with no unit ids then goes to the units it selected. `BwrSource.Groups` reads every player's groups.

```csharp
BwrCommandBatch batch = new BwrCommandBatch()
    .Select([firstUnitId, secondUnitId])
    .GroupSet(1)
    .GroupSelect(1)
    .Move([], 640, 480)
    .PrintText("hello");
ulong[] ids = session.Submit(batch);
batch.Clear();
BwrOutcome result = session.ResultWait(ids[0], TimeSpan.FromSeconds(1));
if (result.State != BwrResultState.Ok)
    Console.WriteLine(result.Message);
```

- Keys and mouse: `Key(key, BwrKeyAction.Press)` posts a keyboard message (a Windows virtual-key code) to the game's window from any process; `Mouse(x, y, action)` puts a mouse event at a game screen pixel (`WheelUp` and `WheelDown` turn the wheel), which reaches the input captures as the player's mouse does, and needs the in-game DLL. Or `Shift`, `Control` and `Alt` into the action for the modifier keys (`BwrKeyAction.Press | BwrKeyAction.Control`).
- Files and saves: `FileCopy(name, path)` copies a file out of the game's archives and `GameSave(name)` saves the running match; each returns a `BwrRequest` and needs the in-game DLL. `ReplayCommands(fromOffset, buffer, out nextOffset)` copies the commands of the match's replay stream into `buffer` (at least 1024 bytes) and returns the bytes written; pass `nextOffset` as the next call's `fromOffset` to get each command once (an offset past the end means a new match began: the call returns 0 bytes and `nextOffset` 0). An entry is a little-endian packed `u32` game frame, `u8` slot of the player that gave the command, `u8` length and the command bytes.
- Configuration: `BwrSession.ConfigString(section, key)` and `ConfigInt(section, key, defaultValue)` read the BWAPI configuration of this process (the `BWAPI_CONFIG_<SECTION>__<KEY>` variable, else `bwapi.ini`). `BwrSession.InstanceNumber()` gives BWAPI's instance number of this process: the running processes of its executable, itself included, so the first game is 1. `BwrSession.Games()` lists the running StarCraft processes (process id, pointer width, whether the in-game DLL runs in the game, window handle) without a session. `BwrSession.Inject(processId, module, exportName)` loads a module DLL into a running game (see the C ABI reference's `bwr_inject`). `session.ConfigApply()` has the in-game DLL apply `bwapi.ini` to the game (a request, from any session; the DLL applies nothing on its own).
- Results of a match: `TryAcquireLast` returns the last frame of the match that ended last, from a session on a game that runs the in-game DLL, so `Players` (`Victory`, the scores) and `Game` (`LocalResult`) stay readable after the match. It carries the sources subscribed before the match ended, not the tables read once per match.
- Over the game: with the in-game DLL in the game (`Capabilities()` has `Screen`), a session from `Open` draws and takes the player's input from outside the game, as one from `OpenSelf()` does: `Draw` shows shapes and text on the game screen (with `resolution: BwrDrawResolution.Render` the game's renderer draws them at the resolution it renders in, with rounded and soft-edged shapes, text in installed fonts and `BwrShapeKind.Sprite` images), `RenderWait` waits for the game's next screen update, `ImageSet(image, width, height, rgbaPixels)` and `ImageShare(image, handle)` give those images (pixels, or another process's Direct3D 11 shared texture) and `ImageState` says when one is ready, `FontSet(font, family, pixelSize)` sets an installed font a shape names in `BwrShape.Font`, `TextSize(text, shape, resolution)` measures a text for a box that fits it, `HideUi(BwrPart.Hud | BwrPart.World)`, `TintUi`, `TintUnits`, `CursorScale` and `CursorRead` change the game's own interface and cursor, and `WorldHeight(1)` draws the game's world behind its console (past the HUD they and `WorldHeight` need `BwrCapabilities.ScreenParts`), `SetFilter(BwrFilterKind.Tint, 0.5f, [1f, 0f, 0f, 1f])` shows a tint, scanlines or a vignette over the whole screen, and `InputCapture`, `InputPoll` and `InputText` take the player's mouse and keyboard into a queue instead of the game.
- Targets, events and sounds: a `BwrShape` with `Target`, `TargetId`, `Layer`, `Key`, `Duration` and `BackdropBlur` is placed on a unit, console part, menu control or the minimap, drawn among the game's layers, moved between lists and drawn as glass; `TargetRead(BwrShapeTarget.Unit, id)` reads a target's rectangle and `ImageGame(image, BwrGameImage.Wireframe, id)` sets an image to a picture of the game's own data (both need `BwrCapabilities.ScreenParts`); the static `BwrSession.PictureRead(gameExecutable, BwrGameImage.CommandIcon, ids, maxSide: 48)` copies the pixels of the game's own pictures out (`BwrGamePicture`), read from the data of that game install with no session, running game or in-game DLL. `EventsSubscribe([BwrEventKind.UnitDestroy, BwrEventKind.UnderAttack])` follows game events and `EventsPoll(Span<BwrEvent>, out lost)` takes them (`BwrCapabilities.Events`); `SoundSet`, `SoundPlay` and `SoundStop` play WAV files (`Sound`), and `SoundRule` with `BwrEventKind.GameSound` mute, rescale or replace the game's own sounds in a game `StartGame` started (`GameSounds`).
- Inside the game: `BwrSession.OpenSelf()` opens the session of a module running inside the game (`bwr_open_self`), which a program outside the game cannot use. A .NET module is a NativeAOT library for an x64 game that `Inject` loads; see the InGameOverlay example. On such a session `SetFrameCallback`, `SetLoopCallback`, `SetInputCallback` and `SetRenderCallback` register a function the game calls on its own thread (an `UnmanagedCallersOnly` method; the game waits until it returns), `ChatCapture` and `ChatNext` take the chat lines, and `TextSize` measures a text in the game's own font (`BwrShape.Font` 0), which only the game's thread can; these throw `BwrStatus.Unsupported` on a session from `Open` (`Capabilities()` says beforehand: `Callbacks`, `Chat`). `session.Handle` is valid until the session is disposed, and for a call that may overlap `Dispose` on another thread, hold `session.SafeHandle` with `DangerousAddRef` around it. The function for each task is in the C ABI reference's [Find a call by task](https://github.com/moccohello/bwrapi/blob/main/docs/C-ABI.md#find-a-call-by-task).
- Menu rows and the lobby carry their text and slot arrays as inline buffers in the native layout; `ScreenName()` and `ControlText()` of a `BwrMenuControl` and `SlotKind(slot)` and `SlotRace(slot)` of a `BwrLobby` read them without `unsafe` code.

## Documentation

- C ABI reference (functions, status codes, every source and column with its units): https://github.com/moccohello/bwrapi/blob/main/docs/C-ABI.md
- BWRAPI: https://github.com/moccohello/bwrapi
