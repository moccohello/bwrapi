#pragma once

#include <windows.h>

#include <algorithm>
#include <cstddef>
#include <string>
#include <string_view>

// Text a BWAPI client sees is in the system code page, as the official server writes it. Everything else here is UTF-8 (the
// C ABI) or UTF-16 (Windows).
namespace BWRAPI::Bwapi44Text {

// vSendTextEx formats into 80 bytes; the game takes 78 of them.
constexpr std::size_t kSendTextLimit = 78;

// Game::printf formats into 512 bytes, which keep 510.
constexpr std::size_t kPrintTextLimit = 510;

// Text in `page` as UTF-16. False when `flags` (MB_ERR_INVALID_CHARS) reject it or it is empty.
inline bool to_wide(UINT page, DWORD flags, const char* text, std::size_t length, std::wstring& wide) {
  const int size = MultiByteToWideChar(page, flags, text, static_cast<int>(length), nullptr, 0);
  wide.assign(static_cast<std::size_t>(size > 0 ? size : 0), L'\0');
  if (size > 0) MultiByteToWideChar(page, flags, text, static_cast<int>(length), wide.data(), size);
  return size > 0;
}

// UTF-8 as it is; an invalid byte becomes U+FFFD.
inline std::wstring wide_from_utf8(const std::string& text) {
  std::wstring wide;
  to_wide(CP_UTF8, 0, text.data(), text.size(), wide);
  return wide;
}

inline std::wstring wide_from_ansi(const char* text, std::size_t length) {
  std::wstring wide;
  to_wide(CP_ACP, 0, text, length, wide);
  return wide;
}

inline std::string utf8_from_wide(const std::wstring& wide) {
  const int size = WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()), nullptr, 0, nullptr, nullptr);
  std::string text(static_cast<std::size_t>(size > 0 ? size : 0), '\0');
  if (size > 0) WideCharToMultiByte(CP_UTF8, 0, wide.data(), static_cast<int>(wide.size()), text.data(), size, nullptr, nullptr);
  return text;
}

inline std::string ansi_from_wide_run(const std::wstring& wide) {
  const DWORD flags = GetACP() == CP_UTF8 ? 0 : WC_NO_BEST_FIT_CHARS;
  const int size = WideCharToMultiByte(CP_ACP, flags, wide.data(), static_cast<int>(wide.size()), nullptr, 0, nullptr, nullptr);
  std::string text(static_cast<std::size_t>(size > 0 ? size : 0), '\0');
  if (size > 0) WideCharToMultiByte(CP_ACP, flags, wide.data(), static_cast<int>(wide.size()), text.data(), size, nullptr, nullptr);
  return text;
}

// A character the system code page lacks becomes one '?'; no look-alike takes its place. A character outside the BMP is
// a pair of UTF-16 units that Windows would mark twice.
inline std::string ansi_from_wide(const std::wstring& wide) {
  std::string text;
  std::size_t start = 0;
  for (std::size_t at = 0; at + 1 < wide.size(); ++at) {
    if ((wide[at] & 0xFC00) != 0xD800 || (wide[at + 1] & 0xFC00) != 0xDC00) continue;
    text += ansi_from_wide_run(wide.substr(start, at - start));
    const std::string pair = ansi_from_wide_run(wide.substr(at, 2));
    text += pair == "??" ? "?" : pair;
    start = ++at + 1;
  }
  return text + ansi_from_wide_run(wide.substr(start));
}

inline std::string ansi_from_utf8(const std::string& text) { return ansi_from_wide(wide_from_utf8(text)); }

inline std::string utf8_from_ansi(const char* text, std::size_t length) {
  return utf8_from_wide(wide_from_ansi(text, length));
}

// The longest prefix of `length` bytes of system code page text that fits `capacity` bytes without splitting a character.
inline std::size_t ansi_prefix_length(const char* text, std::size_t length, std::size_t capacity) {
  if (length <= capacity) return length;
  // A character of any code page is at most 4 bytes, so a cut that splits one is found within 3 bytes back.
  std::wstring wide;
  for (std::size_t cut = capacity; cut > 0 && cut + 4 > capacity; --cut)
    if (to_wide(CP_ACP, MB_ERR_INVALID_CHARS, text, cut, wide)) return cut;
  return capacity;
}

// UTF-8 `text` as system code page text in `destination` of `size` bytes, cut at a character, always ended by a NUL. ASCII
// is the same byte in every code page, so only text with a byte of 0x80 or more is converted.
inline void copy_ansi(char* destination, std::size_t size, std::string_view text) {
  const bool ascii = std::all_of(text.begin(), text.end(), [](char byte) { return static_cast<unsigned char>(byte) < 0x80; });
  std::size_t length;
  if (ascii) {
    length = std::min(text.size(), size - 1);
    std::copy_n(text.data(), length, destination);
  } else {
    const std::string ansi = ansi_from_utf8(std::string(text));
    length = ansi_prefix_length(ansi.data(), ansi.size(), size - 1);
    std::copy_n(ansi.data(), length, destination);
  }
  destination[length] = '\0';
}

}  // namespace BWRAPI::Bwapi44Text
