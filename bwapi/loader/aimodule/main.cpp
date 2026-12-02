#include "../common/loader_loop.h"
#include "../common/loader_options.h"
#include "../common/module_check.h"
#include "../common/target_game.h"

#include <windows.h>

#include <iostream>
#include <string>

namespace {

[[noreturn]] void fail_in_game(BWRAPI::Bwapi44Module::ModuleGame& game, const std::string& line, const Bwapi44Loader::Problem& problem,
                               bool printed = false) {
  Bwapi44Loader::tell_game(game, line);
  Bwapi44Loader::tell_game(game, problem.message.substr(0, problem.message.find('\n')));
  if (printed) ExitProcess(static_cast<UINT>(problem.code));
  Bwapi44Loader::fail(problem);
}

}  // namespace

int main() {
  static_assert(sizeof(void*) == 4, "bwrapi-aimodule-loader must be built as x86");
  const Bwapi44Loader::Arguments arguments;
  const Bwapi44Loader::Options options = Bwapi44Loader::parse_options(arguments.count(), arguments.values(), {0, 1}, "<aimodule.dll>");
  BWAPI::bwrapi_target_server_pid = options.pid;
  std::string path;
  if (!options.modules.empty()) {
    path = options.modules[0];
  } else {
    std::cout << "Enter path name to AI DLL: " << std::endl;
    std::getline(std::cin, path);
    path = BWRAPI::Bwapi44Text::utf8_from_ansi(path.data(), path.size());
  }
  const Bwapi44Loader::Problem problem =
      Bwapi44Loader::check_module("AI module", path, {"gameInit", "newAIModule"});
  if (options.check_only) {
    if (problem) Bwapi44Loader::fail(problem);
    std::cout << "OK: the AI module " << Bwapi44Loader::full_path(path)
              << " is a 32-bit DLL with gameInit and newAIModule, and the DLLs it needs are there." << std::endl;
    return 0;
  }
  if (problem) {
    std::cerr << "bwrapi-loader error " << problem.code << ": " << problem.message << "\nThe game is told when its match starts."
              << std::endl;
  }
  Bwapi44Loader::run_matches([&](auto& modules, auto& game) {
    if (problem) {
      fail_in_game(game,
                   problem.code == Bwapi44Loader::kExitModuleExportsMissing
                       ? "Failed to find the gameInit and newAIModule functions in " + path
                       : "Failed to load the AI Module \"" + path + "\".",
                   problem, true);
    }
    const auto result = modules.load_ai(BWRAPI::Bwapi44Text::wide_from_utf8(Bwapi44Loader::full_path(path)), game);
    if (result.status == BWRAPI::Bwapi44Module::LoadStatus::LoadFailed) {
      fail_in_game(game, "Failed to load the AI Module \"" + path + "\".",
                   Bwapi44Loader::explain_load_failure("AI module", path, result.error));
    }
    if (result.status == BWRAPI::Bwapi44Module::LoadStatus::ExportsMissing) {
      fail_in_game(game, "Failed to find the gameInit and newAIModule functions in " + path,
                   {Bwapi44Loader::kExitModuleExportsMissing,
                    "the AI module " + Bwapi44Loader::full_path(path) + " does not export gameInit and newAIModule."});
    }
  });
}
