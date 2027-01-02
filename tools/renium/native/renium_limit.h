#pragma once
#include <algorithm>
#include <atomic>
#include <cstdint>
#include <thread>
#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <cwchar>
#endif

// How many pictures Studio draws a second at most. A film and `rbx fps` both set
// it: it is the least of what they want, and what it was before once neither
// wants anything. A game that waits anywhere else for its next picture answers
// the mouse and the keys later.
class StudioLimit {
public:
    enum Who { kFilm, kCap };

    // Where Studio keeps it, or nowhere if that holds no such number.
    static volatile std::int32_t* Checked(volatile std::int32_t* limit) {
        return limit && *limit >= 0 && *limit <= 1000 ? limit : nullptr;
    }

    // 0 wants nothing.
    static void Want(volatile std::int32_t* limit, Who who, std::int32_t most) {
        static auto& kept = Find();
        while (kept.busy.exchange(1, std::memory_order_acquire)) std::this_thread::yield();
        const std::int32_t now = *limit;
        const auto at = reinterpret_cast<std::uintptr_t>(limit);
        if (kept.at != at) kept.at = at, kept.set = kept.before = now, kept.wanted[kFilm] = kept.wanted[kCap] = 0;
        // Somebody else has changed it.
        if (kept.set != now) kept.before = now;
        kept.wanted[who] = most;
        const auto [least, other] = std::minmax(kept.wanted[kFilm], kept.wanted[kCap]);
        *limit = kept.set = least ? least : other ? other : kept.before;
        kept.busy.store(0, std::memory_order_release);
    }

private:
    struct Kept {
        std::atomic<std::uint32_t> busy;
        std::int32_t before, set, wanted[2];
        std::uint64_t at;
    };

    // On Windows a film and `rbx fps` come from two modules, each with memory of
    // its own.
    static Kept& Find() {
        static Kept own{};
#ifdef _WIN32
        wchar_t name[48];
        swprintf_s(name, L"Local\\renium-limit-%lu", GetCurrentProcessId());
        if (const HANDLE memory = CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, sizeof(Kept), name))
            if (void* const view = MapViewOfFile(memory, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(Kept))) return *static_cast<Kept*>(view);
#endif
        return own;
    }
};
