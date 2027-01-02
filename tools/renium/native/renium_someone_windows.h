#pragma once
#include <windows.h>
#include <atomic>
#include <climits>
#include <mutex>
#include <utility>

// Whether someone is at this Studio: its window is in front, and the keyboard or
// the mouse was used a short while ago.
namespace renium_someone {
constexpr DWORD kPresentMs = 60'000;
inline std::atomic<ULONGLONG> looked{0};
inline std::atomic<bool> there{true};

inline bool AnyKeyPressed() {
    bool pressed = false;
    for (int key = 1; key < 255; ++key) pressed |= GetAsyncKeyState(key) != 0;
    return pressed;
}

// When someone last used the keyboard or the mouse. Wine also says so of each
// window that opens under a pointer at rest.
inline DWORD LastUsed() {
    static std::mutex turn;
    const std::lock_guard lock(turn);
    static const bool wine = GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "wine_get_version") != nullptr;
    static DWORD said = 0, used = ::GetTickCount() - kPresentMs;
    static POINT pointer{LONG_MIN, LONG_MIN};
    LASTINPUTINFO input{sizeof(input)};
    if (!GetLastInputInfo(&input) || input.dwTime == said) return used;
    said = input.dwTime;
    POINT now{};
    GetCursorPos(&now);
    const auto before = std::exchange(pointer, now);
    const bool moved = before.x != LONG_MIN && (before.x != now.x || before.y != now.y);
    if (!wine || AnyKeyPressed() || moved) used = said;
    return used;
}

inline bool Looks(DWORD other) {
    DWORD owner = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &owner);
    const bool present = ::GetTickCount() - LastUsed() < kPresentMs;
    return present && owner && (owner == GetCurrentProcessId() || owner == other);
}

// The window can also be one of the process `other`. A frame does not wait to
// learn this: in Wine all programs ask one server, which can take longer than the
// frame. While nothing recent is known someone may be there.
inline bool IsThere(DWORD other = 0) {
    static std::atomic<DWORD> with{0};
    static std::atomic<bool> looks{false};
    const auto now = ::GetTickCount64();
    if (now - looked > 1000) there = true;
    if (now - looked < 50 || looks.exchange(true)) return there;
    looked = now;
    with = other;
    const auto look = [](PTP_CALLBACK_INSTANCE, void*) {
        there = Looks(with);
        looks = false;
    };
    if (!TrySubmitThreadpoolCallback(look, nullptr, nullptr)) look(nullptr, nullptr);
    return there;
}
}
