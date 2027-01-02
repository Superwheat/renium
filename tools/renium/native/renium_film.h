#pragma once
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <utility>

// The memory a recording shares with Studio: this header, then the pictures in
// NV12, or with all their colors, each at a place of its own. src/studio/film.rs
// reads the same layout.
constexpr std::uint32_t kFilmVersion = 1;
constexpr std::uint32_t kFilmSlots = 120;
constexpr std::size_t kFilmPictures = 8192;

// What is asked for: a recording, one picture with all its colors, or that the
// window goes on showing its picture while others are drawn, which are taken
// whenever one is asked for.
enum FilmKind : std::uint32_t { kFilm, kWhole, kStill };
// For so many seconds at most.
constexpr int kStillSeconds = 10;
// What Renium writes for the number of a picture to ask for the next one.
constexpr std::uint64_t kFilmAsked = ~std::uint64_t{0};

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
    // Pictures nobody made room for in time, or how often a window that keeps
    // its picture showed it.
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

// The game draws in step with a film, as with a screen of that rate: whatever is
// ready before its moment waits for it. So the pictures of the film are equally
// far apart in the game, not only in the file.
class FilmPace {
public:
    // For `a_second` ticks and a film of `fps`. The game answers its player as
    // usual, so it draws several pictures for each of a slower film, and fewer
    // where the computer is not ready in time for them.
    FilmPace(double a_second, double fps)
        : apart_(Apart(a_second, fps, 60)), slower_(Apart(a_second, fps, 30)) {}

    // When the picture goes out that is ready `now`.
    std::int64_t Due(std::int64_t now) {
        if (next_) late_ = std::max(0, late_ + (now > next_ ? 4 : -1));
        if (late_ > kOften) apart_ = slower_;
        if (now >= next_ + apart_) next_ = now;
        return std::max(now, std::exchange(next_, next_ + apart_));
    }

private:
    // Reached once more than every fifth picture is late for a while.
    static constexpr int kOften = 20;
    static std::int64_t Apart(double a_second, double fps, double least) {
        return static_cast<std::int64_t>(a_second / (fps * std::ceil(least / fps)));
    }
    std::int64_t apart_, slower_, next_ = 0;
    int late_ = 0;
};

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
