#pragma once
#include <atomic>
#include <cstddef>
#include <cstdint>

// The memory a recording shares with Studio: this header, then the pictures in
// NV12, or with all their colors, each at a place of its own. src/studio/film.rs
// reads the same layout.
constexpr std::uint32_t kFilmVersion = 1;
constexpr std::uint32_t kFilmSlots = 120;
constexpr std::size_t kFilmPictures = 8192;

// What is asked for: a recording, one picture with all its colors, or that the
// window goes on showing its picture while others are drawn and taken.
enum FilmKind : std::uint32_t { kFilm, kWhole, kStill };
// For so many seconds at most.
constexpr int kStillSeconds = 10;

struct FilmSlot {
    // The how manieth picture it holds, and 0 while it is free.
    std::atomic<std::uint64_t> number;
    std::int64_t ticks;
    std::uint32_t width, height, pitch, reserved;
};
static_assert(sizeof(FilmSlot) == 32);

struct FilmHeader {
    std::uint32_t version, slots;
    std::uint64_t slot_bytes;
    // The view, which gets another window when Play starts or stops.
    std::atomic<std::uint64_t> window;
    std::atomic<std::uint32_t> active;
    // Pictures nobody made room for in time.
    std::atomic<std::uint32_t> lost;
    // What a picture takes that has become too big for its place.
    std::atomic<std::uint64_t> wanted;
    char error[216];
    FilmSlot slot[kFilmSlots];
};
static_assert(offsetof(FilmHeader, slot) == 256);
static_assert(sizeof(FilmHeader) <= kFilmPictures);

inline std::uint8_t* FilmPicture(FilmHeader* header, std::size_t slot) {
    return reinterpret_cast<std::uint8_t*>(header) + kFilmPictures + slot * header->slot_bytes;
}

struct FilmRequest {
    std::uint32_t size, version, start, host;
    double fps;
    std::uint32_t done, kind;
    wchar_t name[128];
    char error[256];
};
#ifdef _WIN32
static_assert(sizeof(FilmRequest) == 544);
#endif
