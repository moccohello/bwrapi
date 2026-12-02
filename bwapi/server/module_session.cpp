#include "module_session.h"

#include "chat.h"

#include "../loader/common/module_channel.h"
#include "../loader/common/module_check.h"

#include <cstring>
#include <fstream>
#include <iostream>
#include <sstream>

namespace BWRAPI::Bwapi44 {

namespace {

// A relative module path is the game folder's, where the official server runs from.
std::wstring module_path(const std::string& configured) {
  std::filesystem::path path(Bwapi44Text::wide_from_utf8(configured));
  if (path.is_relative()) path = game_folder() / path;
  return path.lexically_normal().wstring();
}

using Bwapi44Text::utf8_from_wide;

std::optional<std::string> override_value(const std::filesystem::path& file, const std::string& key) {
  std::ifstream stream(file);
  std::string line;
  while (std::getline(stream, line)) {
    if (!line.empty() && line.back() == '\r') line.pop_back();
    if (line.compare(0, key.size() + 1, key + "=") == 0) return line.substr(key.size() + 1);
  }
  return std::nullopt;
}

std::string configured_module(int instance) { return ai_module_entry(config_string("ai", "ai"), instance); }

}

std::string ai_module_entry(const std::string& list, int instance) {
  std::istringstream entries(list);
  std::string name = list.substr(0, list.find_first_of(','));
  for (int index = 0; index < instance && entries; ++index) std::getline(entries, name, ',');
  const auto trim = [&name](auto is_trimmed) {
    while (!name.empty() && is_trimmed(name.back())) name.pop_back();
    std::size_t first = 0;
    while (first < name.size() && is_trimmed(name[first])) ++first;
    name.erase(0, first);
  };
  trim([](char c) { return c == ' ' || c == '\t' || c == '\r' || c == '\n'; });
  trim([](char c) { return c == '"'; });
  return name;
}

ModuleSession::~ModuleSession() {
  release();
  if (advertisement_ != nullptr) CloseHandle(advertisement_);
}

bool ModuleSession::open(std::string& error) {
  advertisement_ = CreateEventA(nullptr, FALSE, FALSE, Bwapi44Loader::advertisement_event_name(game_pid_).c_str());
  if (advertisement_ == nullptr) {
    error = win_error("CreateEvent advertisement");
    return false;
  }
  if (!remote_referee_.open(error)) {
    error = "tournament referee pipe setup failed: " + error;
    CloseHandle(advertisement_);
    advertisement_ = nullptr;
    return false;
  }
  return true;
}

Referee* ModuleSession::referee() {
  switch (role_) {
    case Role::LocalReferee:
      return &local_referee_;
    case Role::RemoteReferee:
      return &remote_referee_;
    default:
      return nullptr;
  }
}

void ModuleSession::lose_referee(bool client_connected, std::uint32_t frame) {
  role_ = Role::None;
  const std::string reason = "the tournament referee disconnected; the match goes on without the TournamentModule";
  std::cerr << "[bwapi44] " << reason << '\n';
  status_.write("TournamentLost", client_connected, reason, frame, game_pid_);
}

void ModuleSession::release() {
  if (Referee* held = referee()) held->close();
  role_ = Role::None;
  match_.close();
}

// A TournamentModule this process cannot load goes to a connected referee, unless an AI module runs here: BWAPI.dll hands
// each event to both in turn.
void ModuleSession::load(BWAPI::GameData& data, bool with_ai, bool client_hosts_tournament) {
  report_ = {};
  report_.tried = true;
  const std::string folder = utf8_from_wide(std::filesystem::current_path().wstring());
  Bwapi44Module::ModuleChannel& channel = Bwapi44Module::module_channel(data);
  const std::string tournament_path =
      client_hosts_tournament ? std::string()
                              : override_value(override_, "tournament").value_or(config_string("ai", "tournament"));
  const std::optional<std::string> overridden = override_value(override_, "ai");
  report_.dll = overridden ? *overridden : configured_module(data.instanceID);
  const auto fail = [this](const std::string& text) {
    std::cerr << "[bwapi44] " << text << '\n';
    status_.write("ModuleFailed", false, text, 0, game_pid_);
  };
  if (!Bwapi44Module::store_text(channel.game_folder, folder)) {
    fail("the game folder " + folder + " is longer than " + std::to_string(sizeof(channel.game_folder) - 1) +
         " bytes, so no module is loaded");
    return;
  }
  if (with_ai) {
    if (!overridden && config_string("ai", "ai").empty())
      std::cerr << "[bwapi44] Could not find ai under ai in the bwapi.ini\n";
    std::cerr << "[bwapi44] working folder " << folder << '\n';
  }

  const auto explain = [&fail](const char* what, const std::string& path, const Bwapi44Module::LoadResult& result) {
    const std::string text = result.status == Bwapi44Module::LoadStatus::LoadFailed
                                 ? Bwapi44Loader::explain_load_failure(what, path, result.error).message
                                 : std::string("the ") + what + " " + path + " does not export " + result.missing;
    fail(text);
    return text;
  };
  Bwapi44Module::LoadResult tournament;
  if (!tournament_path.empty()) {
    match_.open(&data);
    tournament = match_.load_tournament(module_path(tournament_path));
  }
  Bwapi44Module::LoadResult ai;
  if (with_ai) {
    if (!match_.opened()) match_.open(&data);
    ai.status = Bwapi44Module::LoadStatus::LoadFailed;
    ai.error = ERROR_FILE_NOT_FOUND;
    if (!report_.dll.empty()) ai = match_.load_ai(module_path(report_.dll));
    if (ai.status == Bwapi44Module::LoadStatus::Loaded && match_.ai_started()) role_ = Role::AiModule;
  }
  if (!tournament_path.empty() && !ai_running() && tournament.status == Bwapi44Module::LoadStatus::LoadFailed &&
      remote_referee_.connected()) {
    tournament = remote_referee_.load(data, utf8_from_wide(module_path(tournament_path)));
    if (tournament.status == Bwapi44Module::LoadStatus::Loaded) role_ = Role::RemoteReferee;
  }
  if (tournament.status == Bwapi44Module::LoadStatus::ExportsMissing) {
    report_.tournament_exports_missing = true;
    report_.tournament_missing = tournament.missing;
  }
  if (!tournament_path.empty() && tournament.status != Bwapi44Module::LoadStatus::Loaded)
    explain("TournamentModule", tournament_path, tournament);
  report_.tournament_loaded = has_referee() || match_.tournament_loaded();
  if (ai_running()) {
    report_.ai = Report::Ai::Loaded;
    return;
  }
  if (with_ai) {
    report_.missing = ai.missing;
    report_.ai = ai.status == Bwapi44Module::LoadStatus::ExportsMissing ? Report::Ai::ExportsMissing
                                                                         : Report::Ai::LoadFailed;
    if (!report_.dll.empty()) report_.reason = explain("AI module", report_.dll, ai);
  }
  if (match_.tournament_loaded())
    role_ = Role::LocalReferee;
  else
    match_.close();
}

void ModuleSession::begin_match(bool client_hosts_tournament, bool attended) {
  tournament_ = report_.tournament_loaded || client_hosts_tournament;
  advertised_ = false;
  ResetEvent(advertisement_);
  announcement_ = attended;
}

bool ModuleSession::advertisement_due(const BwrFrame& frame) {
  if (!tournament_ || advertised_) return false;
  const std::uint32_t slot = frame.local_player < kPlayablePlayerCount ? frame.local_player : 0;
  if (frame.game_frame <= slot * 8) return false;
  advertised_ = true;
  return true;
}

// Another instance's advertisement stops this one's, whatever the flags say.
void ModuleSession::advertised(const std::string& text) {
  if (tournament_ && text == tournament_advertisement()) advertised_ = true;
}

void ModuleSession::tell_advertised() {
  SetEvent(advertisement_);
  if (ai_running()) match_.first_advertisement();
}

void ModuleSession::announce(BWAPI::GameData& data) {
  if (!announcement_) return;
  announce_failure(*announcement_, data);
  announcement_.reset();
  report_ = {};
}

// When no module or client runs, the dummy module turns every flag on. A failed module is reported; BWAPI's own
// "connected", "loaded" and "is now live" announcements are left out.
void ModuleSession::announce_failure(bool attended, BWAPI::GameData& data) {
  if (attended) return;
  if (report_.tournament_exports_missing)
    print_text(data, "\x06" "ERROR: Failed to find the " + report_.tournament_missing + " function in tournament module.");
  if (report_.tried && report_.ai == Report::Ai::Loaded) return;
  for (const int flag : {BWAPI::Flag::CompleteMapInformation, BWAPI::Flag::UserInput}) enable_flag(data, flag);
  if (report_.tried && report_.ai == Report::Ai::ExportsMissing) {
    print_text(data, "\x06" "ERROR: Failed to find the " + report_.missing + " function in " + report_.dll);
    return;
  }
  print_text(data, "\x06" "ERROR: Failed to load the AI Module \"" +
                       (report_.tried ? report_.dll : configured_module(data.instanceID)) + "\".");
  if (report_.tried && !report_.reason.empty()) print_text(data, "\x06" "ERROR: " + report_.reason.substr(0, report_.reason.find('\n')));
}

}
