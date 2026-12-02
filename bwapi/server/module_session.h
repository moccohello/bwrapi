#pragma once

#include "common.h"
#include "session.h"
#include "referee.h"
#include "../loader/common/module_host.h"

#include <filesystem>
#include <optional>
#include <string>

namespace BWRAPI::Bwapi44 {

// The entry of a comma list of modules that game number `instance` (1 for the first) loads; a number past the list takes its last entry.
std::string ai_module_entry(const std::string& list, int instance);

// The modules of one match: the AI module and TournamentModule this process loads, or the referee that holds the TournamentModule
// elsewhere. The AI module runs here only where no client is attached, and a referee's match goes with it.
class ModuleSession {
 public:
  // What holds the match; a referee is the local TournamentModule beside the dummy module or a client, or a remote one.
  enum class Role { None, AiModule, LocalReferee, RemoteReferee };

  ModuleSession(StatusWriter& status, DWORD game_pid) : status_(status), game_pid_(game_pid) {}
  ~ModuleSession();
  ModuleSession(const ModuleSession&) = delete;
  ModuleSession& operator=(const ModuleSession&) = delete;

  bool open(std::string& error);
  // A launcher's file of `ai=` and `tournament=` lines (UTF-8) names the modules of this game before bwapi.ini does.
  void set_override(std::filesystem::path path) { override_ = std::move(path); }

  // Loads the modules of the match that starts; `with_ai` where no client takes it.
  void load(BWAPI::GameData& data, bool with_ai, bool client_hosts_tournament);
  void release();

  Role role() const { return role_; }
  bool ai_running() const { return role_ == Role::AiModule; }
  Referee* referee();
  bool has_referee() const { return role_ == Role::LocalReferee || role_ == Role::RemoteReferee; }
  bool holds_match() const { return role_ != Role::None; }
  void process_events() { match_.process_events(); }

  // A referee that connects serves from the next match start.
  bool accept_referee() { return remote_referee_.accept(); }
  void lose_referee(bool client_connected, std::uint32_t frame);

  // Sets what the match's tournament flag, advertisement and announcement start from.
  void begin_match(bool client_hosts_tournament, bool attended);
  bool tournament() const { return tournament_; }
  // The first frame past 8 frames per player slot sends the advertisement unless one was seen.
  bool advertisement_due(const BwrFrame& frame);
  void advertised(const std::string& text);
  void tell_advertised();
  // What a module that could not start reports once the match has begun.
  void announce(BWAPI::GameData& data);

 private:
  struct Report {
    enum class Ai { NotTried, Loaded, LoadFailed, ExportsMissing };
    bool tournament_exports_missing = false;
    std::string tournament_missing;
    Ai ai = Ai::NotTried;
    std::string dll;
    std::string missing;
    std::string reason;
    bool tournament_loaded = false;
    bool tried = false;
  };

  void announce_failure(bool attended, BWAPI::GameData& data);

  StatusWriter& status_;
  DWORD game_pid_;
  std::filesystem::path override_;
  Report report_;
  Bwapi44Module::ModuleMatch match_;
  LocalReferee local_referee_{match_};
  RemoteReferee remote_referee_;
  Role role_ = Role::None;
  // A TournamentModule runs in the match; advertised_ is set once its advertisement was sent or seen.
  bool tournament_ = false;
  bool advertised_ = false;
  // Whether a client took the match.
  std::optional<bool> announcement_;
  // Signalled with the advertisement; the tournament loader waits on it.
  HANDLE advertisement_ = nullptr;
};

}
