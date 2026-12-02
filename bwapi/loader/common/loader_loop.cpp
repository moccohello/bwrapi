#include "loader_loop.h"

#include "module_channel.h"
#include "target_game.h"
#include "text.h"

#include <windows.h>

#include <chrono>
#include <iostream>
#include <thread>

namespace Bwapi44Loader {

namespace {

using BWRAPI::Bwapi44Module::ModuleGame;
using BWRAPI::Bwapi44Module::ModuleSet;

DWORD target_server_pid = 0;
BWRAPI::Bwapi44Module::ModuleHostKind module_mark = BWRAPI::Bwapi44Module::ModuleHostKind::Module;
// Signalled by the server when it sends the tournament advertisement; a TournamentModule's onFirstAdvertisement runs then.
HANDLE advertisement = nullptr;

void reconnect() {
  while (!BWAPI::BWAPIClient.connect()) {
    connect_retry(target_server_pid);
    std::this_thread::sleep_for(std::chrono::milliseconds(1000));
  }
  check_release(*BWAPI::BWAPIClient.data);
  target_server_pid = BWAPI::bwrapi_target_server_pid = BWAPI::bwrapi_connected_server_pid;
  BWRAPI::Bwapi44Module::module_channel(*BWAPI::BWAPIClient.data).module_host = module_mark;
  if (advertisement != nullptr) CloseHandle(advertisement);
  advertisement = OpenEventA(SYNCHRONIZE, FALSE, advertisement_event_name(target_server_pid).c_str());
}

void update() {
  BWAPI::BWAPIClient.update();
  if (BWAPI::BWAPIClient.isConnected()) return;
  std::cout << "Reconnecting..." << std::endl;
  reconnect();
}

bool advertised() { return advertisement != nullptr && WaitForSingleObject(advertisement, 0) == WAIT_OBJECT_0; }

}  // namespace

void tell_game(ModuleGame& game, const std::string& line) {
  game.printf("\x06" "ERROR: %s", BWRAPI::Bwapi44Text::ansi_from_utf8(line).c_str());
  BWAPI::BWAPIClient.update();
}

void run_matches(const std::function<void(ModuleSet&, ModuleGame&)>& open_modules, BWRAPI::Bwapi44Module::ModuleHostKind mark) {
  module_mark = mark;
  std::cout << "Connecting..." << std::endl;
  reconnect();
  for (;;) {
    std::cout << "waiting to enter match" << std::endl;
    while (!BWAPI::Broodwar->isInGame()) update();
    std::cout << "entered match" << std::endl;
    auto& game = *static_cast<ModuleGame*>(BWAPI::BroodwarPtr);
    {
      ModuleSet modules;
      game.open_match();
      open_modules(modules, game);
      std::cout << "starting match!" << std::endl;
      while (BWAPI::BWAPIClient.isConnected() && game.isInGame()) {
        const BWRAPI::Bwapi44Module::ModuleChannel& channel = BWRAPI::Bwapi44Module::module_channel(game.data());
        modules.judge_server_commands(game, channel.server_commands, channel.in_game != 0);
        if (advertised()) modules.fire_first_advertisement(game);
        modules.process_events(game);
        modules.judge_text_sizes(game, channel.grid != 0, channel.show_fps != 0);
        BWAPI::BWAPIClient.update();
      }
      game.close_match();
    }
    std::cout << "Game ended" << std::endl;
    if (!BWAPI::BWAPIClient.isConnected()) {
      std::cout << "Reconnecting..." << std::endl;
      reconnect();
    }
  }
}

}  // namespace Bwapi44Loader
