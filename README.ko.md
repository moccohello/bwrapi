# BWRAPI

[English](README.md)

BWRAPI는 내 프로그램이 StarCraft: Remastered 1.23.10의 x64·x86 게임을 다루게 해 준다. frame마다 게임 상태를 표로 읽고, 명령을 보내 결과를 받고, 게임을 켜서 메뉴와 로비를 조작하고, 로비 없이 경기를 시작하고, 리플레이를 읽고, 게임 화면에 그린다. C·C++용 C ABI 하나(`bwrapi.dll`)와 Python(`bwrapi.native`)·.NET(`BwrApi.Client`) 바인딩으로 이루어진다. launcher와 매칭 클라이언트, 래더, overlay와 통계 도구, 관전·리플레이 도구, 학습 환경을 이 위에 만든다.

BWAPI가 Brood War 1.16.1에서 했던 것처럼 게임 안의 DLL이 frame마다 상태를 읽고 frame 경계에서 명령을 실행한다. 읽기에는 게임에 아무것도 필요 없다. 프로그램이 자기 프로세스에서 게임의 메모리를 읽을 수 있다.

같은 C ABI 위에 만든 BWAPI server로 BWAPI 4.4 봇도 BWRAPI에서 돈다: [BWRAPI로 만든 것](#bwrapi로-만든-것).

**고지.** BWRAPI는 독립적인 비공식 프로젝트다. Blizzard Entertainment가 만들거나 보증하거나 지원하지 않으며, StarCraft는 Blizzard Entertainment의 상표다. BWRAPI는 StarCraft 프로세스에 DLL을 올리고 그 메모리를 읽고 쓰므로 Blizzard 약관에 어긋날 수 있고, 사용에 따른 결과(계정 제재 포함)는 사용자가 책임진다. 표는 게임 메모리에서 읽은 값이라 로컬 플레이어에게 보이지 않는 유닛도 담는다. 다른 사람과 하는 온라인 경기에서 상대가 모르는 정보를 얻는 데 쓰지 마라. DLL과 주입기는 코드 서명이 없어 백신이 막을 수 있다([문제 해결](docs/TROUBLESHOOTING.md#antivirus-software-removes-or-blocks-the-dll-or-the-injector), 영어).

## 어디서 무엇이 되나

- **게임**: StarCraft: Remastered **1.23.10.13515**의 x64 게임(`StarCraft\x86_64`)과 x86 게임(`StarCraft\x86`). BWRAPI는 게임 주 모듈의 이미지 크기와 빌드 시각으로 판을 알아보고, 다른 판은 거절한다(`BWR_UNSUPPORTED_BUILD`). Brood War 1.16.1은 지원하지 않는다.
- **시스템**: Windows 10 또는 11, 64비트. 게임 연결은 Windows에서만 된다.
- **경기**: 컴퓨터 상대 싱글, 로컬 네트워크(LAN), Battle.net(C ABI 로비 호출이나 `bwapi.ini`의 `auto_menu`로 방 만들기·참가. 내 프로그램이 그 경기에서 돈다). 리플레이와 관전 슬롯도 된다. 경기를 정하는 프로그램(매칭 서버)이 `bwr_match_start`로 로비 화면 없이 경기를 시작할 수 있다. 사람 한 명과 컴퓨터는 게임 안 DLL이 있는 어느 게임에서나, 사람이 둘 이상이면 BWRAPI가 켠 게임에서 직접 만든 relay를 거쳐 시작한다([자세히](docs/BUILDING-TOOLS.md#starting-a-match-without-the-lobby), 영어). 직접 만든 relay가 있으면 서로 다른 네트워크의 사람들이 서로의 LAN 게임에 들어갈 수 있다([LAN 터널](docs/BUILDING-TOOLS.md#joining-lan-games-across-networks), 영어). Battle.net과 다른 방식이 다루지 않는 것: [알려진 한계](#알려진-한계).

| | x64 게임 | x86 게임 |
|---|---|---|
| 게임을 읽거나 켜는 프로그램(`bwr_open`, `bwr_start`) | x64 프로그램 | x64·x86 프로그램 |
| 게임 안 모듈(게임 안에서 도는 내 DLL) | x64 DLL. C, C++, .NET NativeAOT | x86 DLL. C, C++(.NET NativeAOT는 x86 Windows를 지원하지 않는다) |

`bwrapi.native`는 64비트 Python이 필요하고, 그 Python은 x86·x64 게임을 모두 읽고 켠다. `BwrApi.Client`는 x64·x86 프로세스에서 돈다.

게임을 어떻게 켰는지가 나머지를 정한다. 두 비트 수 모두 그렇다.

| | BWRAPI가 게임을 켠 경우 | 이미 켜진 게임에 붙은 경우 |
|---|---|---|
| 방법 | `bwr_start`(Python `Session.start_game`, .NET `BwrSession.StartGame`) | 직접(Battle.net이나 바로) 켠 게임에: `bwr_inject`, `bwrapi-inject`, Python `Session.attach`, .NET `BwrSession.Attach`. `bwr_open`으로 읽기만 할 때는 주입이 필요 없다 |
| `bwrapi.dll`이 적재되는 때 | 게임 자기 코드가 돌기 전(조기) | 게임이 도는 중(후기) |
| 코드 패치 | 게임에 들어간다 | 없다 |
| 경기·리플레이가 멈췄거나 리플레이가 끝난 동안 게임 안 모듈의 loop 콜백을 부르는 것 | 게임의 match 루프의 step | 게임 안 DLL의 감시 스레드, 게임 속도의 frame 시간마다 한 번 |
| 경기의 turn을 나르는 `[relay]` 키(`server`, `depth`) | 동작한다 | 효과 없음 |
| `bwr_match_start`, 사람이 둘 이상(경기의 turn이 relay를 거친다) | 동작한다 | `BWR_UNSUPPORTED` |
| `bwr_match_start`, 사람 한 명과 컴퓨터 | 동작한다 | 동작한다 |
| `[relay] room`([LAN 터널](docs/BUILDING-TOOLS.md#joining-lan-games-across-networks)) | 동작한다 | 동작한다 |

**코드 패치**는 BWRAPI가 게임 자기 코드의 명령 몇 개를 메모리에서 바꿔, match 루프의 모든 step, 경기를 떠나기 전, 모든 수리·환불 쓰기에서 불리게 하는 것이다. 자기 코드가 돌기 전에 `bwrapi.dll`을 적재한 게임만 받는다. x64 게임도 x86 게임도 받는다. 게임이 코드 패치를 가졌는지는 `bwr_capabilities`의 `BWR_CAP_EVERY_FRAME`으로 물을 수 있고, relay를 쓰는 중이면 `BWR_CAP_RELAY`도 켜진다. 나머지는 어느 쪽이든 같다. 붙은 게임에 코드 패치가 없는 이유: [알려진 한계](#알려진-한계), [구조, 코드 패치](docs/ARCHITECTURE.ko.md#코드-패치).

## 여기서 시작

| 하려는 일 | 갈 곳 |
|---|---|
| 5분 안에 내 프로그램으로 게임 읽기 | [빠른 시작](#빠른-시작) |
| 명령 보내기, 게임 켜기, 메뉴·로비 조작, 경기를 돌리고 결과 모으기 | [도구 만들기](docs/BUILDING-TOOLS.md)(영어) |
| 게임 화면에 그리기, 인터페이스 숨기기, 채팅·플레이어 입력 가로채기 | [게임 안 모듈](docs/C-ABI.md#in-game-modules)(영어)과 [예제](#예제) |
| BWAPI 4.4 봇 실행, Python이나 C++로 봇 만들기 | [bwapi/README.md](bwapi/README.md)(영어) |
| BWRAPI 고치기 | [소스에서 빌드](#소스에서-빌드)와 [CONTRIBUTING.md](CONTRIBUTING.md)(영어) |

## 빠른 시작

StarCraft: Remastered가 설치돼 있어야 하고, 내 프로그램은 게임과 같은 권한 수준으로 실행해야 한다(보통 둘 다 관리자가 아니게). 게임을 켜고 컴퓨터 상대 사용자 지정 게임을 연다. Battle.net은 평소대로 게임을 켠다. `StarCraft.exe`를 직접 켤 때는 `StarCraft.exe -launch`로 실행한다. Battle.net이 켜지 않은 게임은 `-launch`가 없으면 몇 초 안에 끝나고, 켜진 게임 옆에 하나 더 켠 게임도 그렇다([문제 해결](docs/TROUBLESHOOTING.md#the-game-closes-as-soon-as-it-starts), 영어). 그다음 세 언어 가운데 하나로 내 유닛을 읽는다. 게임에는 아무것도 넣지 않는다.

### Python

1. 64비트 Python 3.11 이상을 설치하고 BWRAPI를 설치한다.
   ```powershell
   pip install bwrapi
   ```
2. 게임의 프로세스 ID(PID)를 찾는다. `python -c "from bwrapi import native; print(native.games())"`가 실행 중인 게임을 `pid`·비트 수와 함께 나열한다.
3. [examples/python/abi_read_units.py](examples/python/abi_read_units.py)를 저장하고 `python abi_read_units.py <PID>`로 실행한다.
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

명령을 보내려면 게임 안 DLL이 게임에 있어야 한다. `Session.attach`가 넣고 명령을 받을 때까지 기다린다. 아래는 플레이어가 선택한 유닛을 옮기고 명령 결과를 읽는다.

```python
with native.Session.attach(pid) as session:
    (command_id,) = session.submit(abi.command_move([], 1024, 768))   # 유닛 id 없음: 선택된 유닛
    outcome = session.result_wait(command_id, 1000)
    print(outcome.state == abi.RESULT_OK, outcome.message)
```

다음: [Python 안내](docs/PYTHON.md)(영어).

### C와 C++

1. [GitHub Releases](https://github.com/moccohello/bwrapi/releases)에서 `bwrapi-windows.zip`을 받아 푼다.
2. 푼 폴더에서 *x64 Native Tools Command Prompt for VS*를 열고 예제를 빌드한다.
   ```bat
   cl /I include examples\read_units.c x64\bwrapi.lib
   copy x64\bwrapi.dll .
   ```
3. 작업 관리자의 세부 정보 탭에서 게임의 PID를 찾아 `read_units <PID>`를 실행한다. 내 유닛 목록이 출력된다.

zip의 `README.txt`가 명령과 게임 안 모듈로 이어진다. [examples/c/submit_move.c](examples/c/submit_move.c)가 명령을 보낸다.

### .NET

`dotnet add package BwrApi.Client` 뒤 [ObserverQuickstart](examples/dotnet/ObserverQuickstart/Program.cs)가 새 frame마다 내 유닛을 출력한다. 패키지의 [README](dotnet/BwrApi.Client/README.md)(영어)는 한 프로그램에서 게임을 켜고 읽는다.

어느 언어든 다음은 [도구 만들기](docs/BUILDING-TOOLS.md)(영어)다. 인터페이스 고르기, C ABI가 하는 일, 게임을 켜서 경기 결과를 얻기까지의 한 흐름이 있다. 함수·상태 코드·열은 모두 [C ABI 레퍼런스](docs/C-ABI.md)(영어)에 있다.

## C ABI가 하는 일

| 필요한 것 | 쓸 것 |
|---|---|
| 게임에 아무것도 넣지 않고 다른 프로세스에서 읽기 | C·C++의 `bwr_open`, `bwrapi.native`(Python), `BwrApi.Client`(.NET) |
| 명령 보내기, 게임 켜기, 메뉴·로비 조작 | 같은 호출에 게임 안 DLL이 필요하다. `bwr_start`가 넣고, 켜져 있는 게임에는 `bwr_inject`나 `bwrapi-inject`로 넣는다 |
| 화면에 그리기, 게임 인터페이스 숨기기·색 입히기(콘솔을 걷어내고 월드를 그 뒤까지 그리기 포함), 플레이어의 마우스·키보드 가져가기 | 게임에 게임 안 DLL이 있으면 내 프로그램 하나로 된다(`bwr_open`: [outside_panel.c](examples/c/outside_panel.c), [abi_panel.py](examples/python/abi_panel.py), [unit_alerts.c](examples/c/unit_alerts.c)). 도형을 유닛·콘솔 부위·미니맵에 붙이고, 움직이고, 유리처럼 흐리게 할 수 있으며 사건 줄과 소리도 있다([Building tools](docs/BUILDING-TOOLS.md#drawing-and-input)). 아니면 게임 안 모듈: 게임 안에서 도는 내 DLL. C·C++이나 .NET NativeAOT 라이브러리([예제](#예제)). 채팅 가로채기와 콜백은 모듈이 게임 안에서 연 세션(`bwr_open_self`)에서만 되고, `bwr_capabilities`가 미리 알려 준다 |
| BWAPI API(유닛 객체, `can*` 검사, latency 보정) | `bwrapi-bwapi` 위의 BWAPI 4.4 봇([BWRAPI로 만든 것](#bwrapi로-만든-것)) |

작업별 전체 목록: [도구 만들기, What the C ABI covers](docs/BUILDING-TOOLS.md#what-the-c-abi-covers)(영어).

## 요구 사항

- Windows 10 또는 11, 64비트.
- StarCraft: Remastered **1.23.10.13515**, x64 또는 x86 게임.
  - 다른 빌드는 `BWR_UNSUPPORTED_BUILD`로 거절한다. 메시지에 찾은 빌드와 지원하는 빌드가 나온다.
  - Blizzard가 게임을 패치하면 새 빌드를 넣은 BWRAPI가 나올 때까지 거절된다([FAQ](docs/FAQ.md#what-happens-when-the-game-is-patched), 영어).
- Python: 64비트 Python 3.11 이상. 패키지는 64비트 Windows Python용으로만 만든다. 32비트 Python은 그렇다고 알리는 오류로 거절하고, 64비트 Python은 x86·x64 게임을 모두 읽고 켠다.
- .NET: .NET 10 이상.
- StarCraft와 내 프로그램을 같은 권한 수준으로 실행한다. 둘 다 관리자로, 또는 둘 다 일반으로. 다르면 Windows가 연결을 거부한다([문제 해결](docs/TROUBLESHOOTING.md#access-is-denied), 영어).

`bwrapi.dll`과 `bwrapi-inject.exe`는 C 런타임을 정적으로 링크해 Visual C++ Redistributable이 필요 없다.

## 설치

| 패키지 | 쓰는 사람 | 받는 법 | 시작할 곳 |
|---|---|---|---|
| Python `bwrapi` | Python 프로그램 | `pip install bwrapi` | [빠른 시작, Python](#python) |
| `bwrapi-windows.zip` | C·C++ 프로그램, 게임 안 모듈 | [GitHub Releases](https://github.com/moccohello/bwrapi/releases) | [빠른 시작, C와 C++](#c와-c), zip 안의 `README.txt` |
| NuGet `BwrApi.Client` | .NET 프로그램 | `dotnet add package BwrApi.Client` | [`BwrApi.Client`](dotnet/BwrApi.Client/README.md)(영어) |

패키지마다 들어 있는 것:

- **Python 패키지 `bwrapi`**: C ABI 바인딩(`bwrapi.native`), 게임 비트 수별 `bwrapi.dll`·injector. 설치된 패키지의 `bwrapi\bin\x64`·`bwrapi\bin\x86`에 있다(`native.dll_path("x64")`와 `native.injector_path("x64")`가 알려 준다). 거기 있는 `bwrapi-inject.exe`는 `PATH`에 없고 콘솔 명령도 아니다. 경로로 직접 실행하거나 `native.inject(pid)`나 `Session.attach(pid)`를 부른다. 예제는 패키지에 없고 [examples/python](examples/python)에 있다.
- **`bwrapi-windows.zip`**: `x64\`·`x86\`(`bwrapi.dll`, `bwrapi.lib`, `bwrapi-inject.exe`), `include\bwrapi.h`, `examples\`(C 예제), `README.txt`, `C-ABI.md`, `LICENSE`, `THIRD_PARTY_NOTICES.md`.
- **NuGet 패키지 `BwrApi.Client`**: .NET 바인딩과 x64·x86 프로세스용 `bwrapi.dll`·`bwrapi-inject.exe`.

BWAPI 4.4 봇의 패키지 `bwrapi-bwapi`와 `bwrapi-bwapi-windows.zip`은 [bwapi/README.md](bwapi/README.md#install)(영어)에 있다.

## 용어

문서는 다음 말을 쓴다.

- **게임 안 DLL**: 게임에 적재된 `bwrapi.dll`. 같은 파일이 내 프로그램이 링크하는 C ABI 라이브러리다.
- **게임 안 모듈**: 게임 안에서 C ABI를 쓰는 내 DLL. `bwr_inject`나 `bwrapi-inject`로 넣는다.
- **세션**: `bwr_open`(모듈에서는 `bwr_open_self`)이 돌려주는 것. 프로그램은 이것으로 게임 하나를 읽고 명령을 보낸다.
- **C/C++ zip**: `bwrapi-windows.zip`.
- **BWRAPI가 켠 게임**과 **붙은 게임**: [어디서 무엇이 되나](#어디서-무엇이-되나)를 본다. 앞의 것이 조기 주입, 뒤의 것이 후기 주입이다.

## 예제

| 예제 | 언어 | 보여 주는 것 |
|---|---|---|
| [examples/python/abi_read_units.py](examples/python/abi_read_units.py) | Python | 내 유닛 읽기(주입 없음) |
| [examples/python/abi_direct_match.py](examples/python/abi_direct_match.py) | Python | relay를 거쳐 두 게임에서 로비 화면 없이 경기 하나를 시작한다(`bwr_match_start`) |
| [examples/python/abi_lobby.py](examples/python/abi_lobby.py) | Python | 로비 호출로 게임과 컴퓨터 상대 싱글 경기를 시작하고, frame을 읽고, 경기를 떠난다 |
| [examples/python/abi_groups.py](examples/python/abi_groups.py) | Python | 유닛 선택, 부대 지정·호출, 선택된 유닛에 명령 |
| [examples/python/abi_input.py](examples/python/abi_input.py) | Python | 키와 마우스로 선택 상자 끌기, 부대 지정, 명령을 내린 뒤 게임 저장과 게임 안 파일 복사 |
| [examples/python/abi_menu.py](examples/python/abi_menu.py) | Python | 게임의 열린 메뉴 화면과 컨트롤 나열, 하나 누르기 |
| [examples/python/abi_replay_commands.py](examples/python/abi_replay_commands.py) | Python | 진행 중인 경기나 리플레이의 명령을 게임이 기록하는 대로 출력 |
| [examples/python/abi_match_result.py](examples/python/abi_match_result.py) | Python | 진행 중인 경기가 끝나길 기다렸다가 게임이 마지막으로 게시한 frame(`acquire_last`)에서 결과 출력 |
| [examples/python/abi_net_depth.py](examples/python/abi_net_depth.py) | Python | 진행 중인 경기의 relay 측정값(`BWR_SOURCE_NET`: 왕복, step을 기다린 횟수, 여유, 깊이)을 출력하고 인자로 받은 깊이를 설정 |
| [examples/python/abi_start_instances.py](examples/python/abi_start_instances.py) | Python | 같은 실행 파일로 게임 여러 개를 켜되 각자 `BWAPI_CONFIG_*` 변수로 자기 `bwapi.ini` 설정을 주고, 각각이 명령을 받을 때까지 기다리기 |
| [examples/c/read_units.c](examples/c/read_units.c) | C | 내 유닛 읽기(주입 없음) |
| [examples/c/submit_move.c](examples/c/submit_move.c) | C | 이동 명령을 보내고 결과 읽기 |
| [examples/c/in_game_module.c](examples/c/in_game_module.c) | C | 게임 안 모듈: 글자·상자·그림 그리고 채팅 보내고 클릭 받기 |
| [examples/c/overlay_pan.c](examples/c/overlay_pan.c) | C | 게임 안 모듈: 입력 콜백으로 가운데 버튼 끌어 화면 이동, 키 막기 |
| [examples/c/hide_interface.c](examples/c/hide_interface.c) | C | 게임 안 모듈: 키로 켜고 끄며 `bwr_hide_ui`로 게임 자체의 월드나 인터페이스를 숨겨 자체 overlay 사용 |
| [examples/c/screen_filter.c](examples/c/screen_filter.c) | C | 게임 안 모듈: `/tint` 같은 채팅 줄을 채팅 캡처로 받아 `bwr_set_filter`로 게임 화면에 필터 씌우기 |
| [examples/c/outside_panel.c](examples/c/outside_panel.c) | C | 게임 밖 프로그램: 설치된 글꼴의 글자가 있는 반투명 둥근 패널을 그리고, 패널 안 클릭을 세어 게임에는 넘기지 않는다(`bwr_open`, `bwr_render_wait`, `bwr_font_set`, `bwr_input_capture`, `bwr_input_poll`) |
| [examples/python/abi_panel.py](examples/python/abi_panel.py) | Python | 같은 일을 Python으로: 실행 중인 게임 위에 글자가 있는 패널과 클릭 횟수 |
| [examples/c/unit_alerts.c](examples/c/unit_alerts.c) | C | 게임 밖 프로그램: 다친 유닛에 붙어 체력에 따라 줄어드는 체력 막대, 프로그램이 직접 그리는 미니맵 점, 잃은 유닛과 공격마다 소리와 함께 뜨는 유리 알림 패널(`bwr_events_poll`, `bwr_sound_play`) |
| [examples/python/abi_events.py](examples/python/abi_events.py) | Python | 사건 줄을 Python으로: 공격받은 유닛을 1초 동안 따라다니는 고리 |
| [examples/python/abi_settings_tab.py](examples/python/abi_settings_tab.py) | Python | 게임 설정 화면에 내 프로그램의 탭을 넣고, 그 체크박스 값을 127.0.0.1의 로컬 서버로 받기(`bwr_panel_html_set`) |
| [examples/python/abi_game_pictures.py](examples/python/abi_game_pictures.py) | Python | 게임의 명령 아이콘을 게임 안 DLL 없이 게임 자료에서 읽어 TGA 파일로 쓰기(`bwr_picture_read`) |
| [examples/c/sharp_overlay.c](examples/c/sharp_overlay.c) | C | 게임 안 모듈: 게임이 그리는 해상도(`BWR_RESOLUTION_RENDER`)에서 그림자 있는 둥근 패널, `bwr_image_set`으로 등록한 그림, 지도 점에 붙는 배지, `bwr_text_size`로 잰 글자 상자 그리기 |
| [examples/dotnet/ObserverQuickstart](examples/dotnet/ObserverQuickstart/Program.cs) | C# | 새 frame마다 유닛 읽기 |
| [examples/dotnet/StartAndRead](examples/dotnet/StartAndRead/Program.cs) | C# | 게임 안 DLL이 든 게임을 켜고 경기를 기다려 내 유닛을 출력 |
| [examples/dotnet/CommandQuickstart](examples/dotnet/CommandQuickstart/Program.cs) | C# | 게임 안 DLL을 기다렸다가 내 유닛에 이동 명령을 보내고 명령 결과 읽기 |
| [examples/dotnet/LobbyAutomation](examples/dotnet/LobbyAutomation/Program.cs) | C# | 게임을 하나 이상 켜고, 메뉴 화면을 나열하고, 싱글 로비를 시작까지 조작 |
| [examples/dotnet/MatchResult](examples/dotnet/MatchResult/Program.cs) | C# | 켜진 게임에 붙어 경기를 따라가고 마지막 frame에서 승패 읽기 |
| [examples/dotnet/InGameOverlay](examples/dotnet/InGameOverlay/Module.cs) | C# | NativeAOT 라이브러리인 게임 안 모듈: 글자를 그리고 화면에 색을 씌우는 frame 콜백 |

C 예제는 zip의 `examples\`에도 있다. 각 파일 머리에 빌드·실행 방법이 있다. 도구의 어느 단계에 어느 예제가 맞는지: [도구 만들기](docs/BUILDING-TOOLS.md#examples-by-step)(영어). BWAPI 4.4 봇의 예제는 [bwapi/README.md](bwapi/README.md#examples)(영어)에 있다.

## BWRAPI로 만든 것

### BWAPI 4.4 봇

`bwrapi-bwapi`는 StarCraft: Remastered에서 BWAPI 4.4 봇을 돌린다. BWAPI 4.4 헤더로 빌드한 AIModule DLL, client 프로그램, TournamentModule은 다시 빌드하지 않고, Python 봇은 BWAPI 4.4 API로 만든다. 게임 안 BWAPI server `bwrapi_bwapi.dll`은 공개 C ABI(`bwrapi.h`와 게임 안의 `bwrapi.dll`)로만 게임을 읽어 BWAPI의 `GameData`를 채우므로, 봇은 공식 프로토콜로 접속한다. launcher `bwrapi-launcher`가 Chaoslauncher를 대신한다.

```powershell
pip install bwrapi-bwapi                 # 같은 버전의 bwrapi도 함께 설치한다
bwrapi-run bot.py --inject               # 켜진 게임에서 Python 봇
bwrapi-launcher run C:\Bots\MyBot.dll    # AIModule DLL
```

설치, 첫 봇, launcher, BWAPI 4.4에서 옮겨 오기, BWAPI 4.4와 다른 점: [bwapi/README.md](bwapi/README.md)(영어). 그 패키지에는 BWAPI 4.4로 빌드한 LGPL-3.0 바이너리도 들어 있다([라이선스](bwapi/README.md#license), 영어).

## 문제가 생기면

- `bwr_games`(Python `native.games()`, .NET `BwrSession.Games()`)가 실행 중인 게임을 PID·비트 수·게임 안 DLL 여부와 함께 나열한다.
- 실패한 호출은 모두 이유를 말한다. C는 `bwr_last_error`, Python과 .NET은 예외의 메시지.
- 게임 안 DLL은 `%LOCALAPPDATA%\BWRAPI\<게임 PID>\bwrapi.log`에 로그를 쓴다. 두지 못한 코드 패치, `auto_menu`, relay, LAN 터널.
- 증상·원인·조치: [문제 해결](docs/TROUBLESHOOTING.md)(영어). 자주 묻는 질문: [FAQ](docs/FAQ.md)(영어).

## 알려진 한계

이 절은 BWRAPI가 하지 않거나 다르게 하는 것을 모아 둔 곳이고, 다른 문서는 여기를 가리킨다. 항목마다 조건과 이유를 적는다. BWAPI 4.4 봇이 다르게 보는 것은 [bwapi/README.md, Known limitations](bwapi/README.md#known-limitations)(영어)에 있다.

- **게임과 시스템**: StarCraft: Remastered 1.23.10.13515뿐이고, x64 게임과 x86 게임을 64비트 Windows 10·11에서 쓴다. 다른 판은 거절한다(`BWR_UNSUPPORTED_BUILD`). BWRAPI는 아는 판의 `Layout`으로만 게임을 읽기 때문이다. Blizzard가 패치하면 BWRAPI 릴리스가 그 판을 더할 때까지 거절한다([FAQ](docs/FAQ.md#what-happens-when-the-game-is-patched), 영어). 게임 연결은 Windows에서만 된다.
- **Battle.net**: C ABI 로비 호출이나 `auto_menu = BATTLE_NET`으로 방을 만들고(Maps 폴더의 맵, 게임 종류, 컴퓨터 슬롯), 목록에 있는 공개 방에 이름으로 참가하거나, 요청에 암호를 실으면 비공개 방에 참가한다. 프로그램이 그 경기에서 돈다. 그 밖의 Battle.net 화면은 구동하지 않는다([자세히](bwapi/docs/BWAPI-COMPATIBILITY.md#battlenet), 영어).
- **BWRAPI가 붙은 게임**: `bwrapi.dll`이 들어올 때 이미 떠 있던 게임은 그 전에 자기 이미지를 다시 매핑했으므로 BWRAPI가 코드 패치를 둘 수 없다([구조, 코드 패치](docs/ARCHITECTURE.ko.md#코드-패치)). 그런 게임에서는 경기가 멈춘 동안의 loop 콜백이 게임 안 DLL의 감시 스레드에서 오고, 경기의 turn을 나르는 `[relay]` 키가 효과가 없다. BWRAPI가 켠 게임에는 코드 패치가 있다([어디서 무엇이 되나](#어디서-무엇이-되나)).
- **로비 없는 경기**: `bwr_match_start`는 Melee와 Use Map Settings의 사람·컴퓨터·관전자를 앉히고, 팀 게임 종류(그 로비가 팀을 정한다)는 앉히지 않는다. 사람이 둘 이상이면 `[relay]`가 필요하다([자세히](docs/BUILDING-TOOLS.md#starting-a-match-without-the-lobby), 영어).
- **LAN 터널**: IPv4만 나르고 게임에 딸린 Bonjour 서비스가 있어야 하며, 한 PC의 게임들이 한 방에 들어가면 다른 구성원의 주소를 서로 나눠 쓰므로 한 PC에서 한 방에 함께 있을 수 있는 게임은 둘이다([자세히](docs/BWAPI-INI.md#lan-tunnel), 영어).
- **Relay**: 이 저장소에는 relay 서버가 없다. `[relay]`를 쓰는 사람이 [relay 프로토콜의 frame](docs/BWAPI-INI.md#frames)(영어)대로 서버를 만든다. 경기의 turn을 나르는 키는 코드 패치가 있는 게임에서, `room`은 어느 게임에서나 동작한다. 조용해진 relay(연결이 닫혔거나, 시스템이 알리지 않는 네트워크 분리)는 `[relay] timeout`초 뒤에 알아채고, 게임이 8초 안에 다시 붙지 못하면 경기는 relay를 기다리며 떠나는 것만 할 수 있다. 떠난 관전자도 플레이어만큼 기다린다([자세히](docs/BWAPI-INI.md#leaves-and-reconnection), 영어).
- **x86 게임의 아주 긴 경기**: 한 경기가 약 1,100만 frame을 넘으면 x86 게임은 메모리가 바닥나 끝난다. 게임 자체의 경기 기록이 frame마다 늘기 때문이다. 속도 0에 화면을 끄면 6~7분이 걸린다. 길게 빨리 돌릴 때는 x64 게임을 쓰거나 그 전에 새 경기를 시작한다([FAQ](docs/FAQ.md#why-does-the-x86-game-end-in-a-very-long-fast-match), 영어).
- **`auto_menu`**: `game_type`은 게임의 만들기 창이 내놓는 종류(싱글 3가지, 네트워크 12가지)만 받는다. 거절된 맵이 50번을 넘으면 메뉴 구동을 멈춘다([`auto_menu` 키](docs/BWAPI-INI.md#auto_menu), [문제 해결](docs/TROUBLESHOOTING.md#the-auto_menu-stops-before-the-match), 영어).
- **게임 쓰기**: 명령은 게임 자신의 명령 경로와 함수를 지나고, 몇 가지만 게임 메모리에 직접 쓴다(DAT 규칙 표의 칸, 타일의 탐색 플래그, 플레이어 색, 리플레이·관전 슬롯의 시야). 체력·자원·위치나 임의 주소를 쓰는 명령은 없다([구조, 명령이 쓰는 것](docs/ARCHITECTURE.ko.md#명령이-쓰는-것)).

## 버전

패키지 버전과 C ABI 버전은 따로다. C ABI 버전은 `major.minor`다(`bwr_abi_version`, `BWR_ABI_MAJOR`).

- 프로그램은 ABI major가 같은 어떤 `bwrapi.dll`과도 동작한다.
- minor 버전은 추가만 한다. 새 함수·source·상수, 표 끝의 열, `size`가 있는 구조체 끝의 필드.
- `bwrapi.native`는 major가 다른 `bwrapi.dll`을 적재할 때 거절한다.

패키지 1.0.0은 C ABI 1.0을 담는다. Python 패키지 `bwrapi`와 `bwrapi-bwapi`는 버전이 같고, `bwrapi-bwapi`는 자기와 같은 버전의 `bwrapi`를 요구한다. 바뀐 내용은 [CHANGELOG.md](CHANGELOG.md)에 있다.

## 소스에서 빌드

저장소를 clone한 뒤 `cargo xtask build`, `test`, `package`를 실행한다. `cargo xtask build core`(그리고 `test core`, `package core`)는 BWAPI 소스 없이 C ABI, 바인딩, 핵심 패키지만 만든다. 범위를 빼면 두 제품을 모두 만든다. Windows에는 Rust, C++ 데스크톱 워크로드를 넣은 Visual Studio, .NET 10 SDK, Python 3.11 이상이 필요하고, BWAPI 쪽에는 git도 필요하다. 빌드는 설치된 Visual Studio를 쓰고 toolset을 고정하지 않는다. Visual Studio 18(2026)로 빌드·시험했다. 필요한 것, 옵션, 각 명령이 만드는 것: [CONTRIBUTING.md](CONTRIBUTING.md#build-and-test)(영어).

## 문서

- [docs/BUILDING-TOOLS.md](docs/BUILDING-TOOLS.md): 인터페이스 고르기, C ABI가 하는 일, 게임을 켜서 경기 결과를 얻기까지의 한 흐름, relay와 로비 없는 경기
- [docs/C-ABI.md](docs/C-ABI.md): C ABI 레퍼런스(작업별 호출 표, 함수, 상태 코드, source와 열, 명령)
- [docs/PYTHON.md](docs/PYTHON.md): `bwrapi.native` Python 안내
- [docs/BWAPI-INI.md](docs/BWAPI-INI.md): 핵심이 읽는 `bwapi.ini` 키, relay의 frame, LAN 터널, 게임 여러 개
- [dotnet/BwrApi.Client/README.md](dotnet/BwrApi.Client/README.md): .NET 바인딩
- [docs/FAQ.md](docs/FAQ.md): 자주 묻는 질문
- [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md): 증상·원인·조치
- [bwapi/README.md](bwapi/README.md): BWRAPI 위의 BWAPI 4.4 봇. 그 안내서는 [bwapi/docs](bwapi/docs)에 있다(Python 봇, launcher, BWAPI 4.4에서 옮겨 오기, 호환)
- [CHANGELOG.md](CHANGELOG.md): 버전별 변경
- [CONTRIBUTING.md](CONTRIBUTING.md): BWRAPI 빌드·시험·변경·릴리스
- [llms.txt](llms.txt): AI 코딩 에이전트용 짧은 안내
- [skills/bwrapi](skills/bwrapi/SKILL.md): 같은 내용을 AI 코딩 에이전트의 스킬로 만든 것. `skills/bwrapi` 폴더를 에이전트의 스킬 폴더에 복사한다(Claude Code는 프로젝트나 홈 폴더의 `.claude/skills/`)
- [docs/ARCHITECTURE.ko.md](docs/ARCHITECTURE.ko.md): 내부 구조와 새 게임 판을 더하는 법(기여자용, [영어판](docs/ARCHITECTURE.md))

ARCHITECTURE.ko.md와 이 문서를 뺀 문서는 영어다.

## 문제 신고와 기여

[프로젝트 저장소](https://github.com/moccohello/bwrapi/issues)에 이슈를 남긴다. 다음을 함께 적어 주면 좋다.

- 게임 판(1.23.10), x64·x86, 게임을 켠 방법(Battle.net·직접·`bwr_start`). 지원하지 않는 판이면 `BWR_UNSUPPORTED_BUILD` 메시지 전체.
- 프로그램 종류(C·C++, 게임 안 모듈, Python `bwrapi.native`, .NET), 실패한 호출과 그 상태·메시지, 가능하면 문제가 재현되는 짧은 프로그램.
- 게임 안 DLL의 로그 `%LOCALAPPDATA%\BWRAPI\<게임 PID>\bwrapi.log`, 봇이면 같은 폴더의 BWAPI server 로그 `bwrapi_bwapi.log`.
- 기대한 동작과 실제 동작.

BWAPI 4.4 봇이면 [bwapi/README.md](bwapi/README.md#reporting-a-problem)(영어)가 적은 것도 함께 적는다. 빌드와 변경 방법은 [CONTRIBUTING.md](CONTRIBUTING.md)에 있다. 보안 문제는 공개 이슈가 아니라 저장소 Security 탭의 **Report a vulnerability**로 비공개 제보한다.

## 라이선스

[MIT](LICENSE). 핵심 패키지인 Python 패키지 `bwrapi`, `bwrapi-windows.zip`, NuGet 패키지 `BwrApi.Client`에는 BWAPI 코드가 없다. `bwrapi.dll`과 `bwrapi-inject.exe`에 들어간 구성 요소는 그 파일을 담은 모든 패키지에 들어 있는 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)에 있다. BWAPI 패키지에는 BWAPI 4.4(LGPL-3.0)로 빌드한 바이너리도 들어 있다: [bwapi/README.md, License](bwapi/README.md#license)(영어).
