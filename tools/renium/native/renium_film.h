#pragma once
#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <utility>
#include "renium_limit.h"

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

// The game draws in step with a film, so that its pictures are equally far apart
// in the game, not only in the file. Studio's own limit sets how many it draws a
// second, a multiple of the film's. A game that waits for anything else answers
// the mouse and the keys later, so a picture waits here only for the little that
// the limit leaves uneven. Someone who is at that window has the game as it is
// without a film.
class FilmPace {
public:
    // For `a_second` ticks and a film of `fps`. `limit` is where Studio keeps its
    // own, where that was found.
    FilmPace(double a_second, double fps, volatile std::int32_t* limit)
        : second_(a_second), fps_(fps), interval_(static_cast<std::int64_t>(a_second / fps)), limit_(StudioLimit::Checked(limit)) {}
    FilmPace(const FilmPace&) = delete;
    ~FilmPace() { End(); }

    // When the picture goes out that is ready `now`.
    std::int64_t Due(std::int64_t now, bool someone) {
        if (someone) {
            GiveBack();
            lost_ = seen_ = 0;
            apart_ = 0;
            return now;
        }
        if (seen_ < kFirst) {
            ready_[seen_++] = now;
            if (seen_ == kFirst) Settle();
            return now;
        }
        next_ += std::llround(static_cast<double>(now - next_) / apart_) * apart_;
        const bool off = std::abs(now - next_) > apart_ / 4;
        lost_ = std::max(0, lost_ + (off ? 4 : -1));
        if (lost_ > kOften) lost_ = seen_ = 0;
        return off ? now : std::max(now, next_);
    }

    // Whether the film has a picture for this moment already: of the several that
    // the game draws for each, it takes the one nearest to it.
    bool Early(std::int64_t now) const { return take_ && now < take_ - (apart_ ? apart_ / 2 : interval_ / 4); }
    void Taken(std::int64_t now) {
        const auto off = now - take_;
        if (!take_ || off >= interval_) take_ = now;
        // The game's steps are not exactly as long as the film's.
        else if (seen_ == kFirst) take_ += off / 8;
        take_ += interval_;
    }

    // Studio gets its own limit back.
    void End() {
        GiveBack();
        limit_ = nullptr;
    }

private:
    void GiveBack() {
        if (std::exchange(sets_, false)) StudioLimit::Want(limit_, StudioLimit::kFilm, 0);
    }
    static constexpr int kFirst = 10;
    // Reached once more than every fifth picture is off the beat for a while.
    static constexpr int kOften = 20;

    // What the last pictures tell: first how many the game draws by itself, then
    // whether it keeps up with the limit, and when it is ready in each step.
    void Settle() {
        // One that was late came long after the one before and soon before the next.
        std::array<std::int64_t, kFirst - 1> steps;
        for (int n = 0; n < kFirst - 1; ++n) steps[n] = ready_[n + 1] - ready_[n];
        const auto [soon, longest] = std::ranges::minmax(steps);
        const double took = std::max<double>(1, ready_[kFirst - 1] - ready_[0] - longest - soon) / (kFirst - 3);
        const double times = second_ / took / fps_;
        if (!apart_) return Draw(std::max(std::ceil(60 / fps_), std::min(std::round(times), std::floor(240 / fps_))));
        const double least = std::ceil(30 / fps_);
        if (took > apart_ * 13.0 / 12 && times_ > least) return Draw(std::max(least, std::floor(times * 1.05)));
        const auto last = ready_[kFirst - 1];
        for (auto& ready : ready_) ready -= std::llround(static_cast<double>(ready - last) / apart_) * apart_;
        std::ranges::sort(ready_);
        // Right after most of them were ready.
        next_ = ready_[kFirst * 2 / 3] + apart_ / 12;
    }
    // So many pictures for each of the film.
    void Draw(double times) {
        times_ = times;
        apart_ = static_cast<std::int64_t>(second_ / (fps_ * times));
        seen_ = 0;
        if (!limit_) return;
        sets_ = true;
        StudioLimit::Want(limit_, StudioLimit::kFilm, static_cast<std::int32_t>(std::lround(fps_ * times)));
    }

    double second_, fps_, times_ = 0;
    std::int64_t interval_, take_ = 0;
    volatile std::int32_t* limit_;
    bool sets_ = false;
    std::array<std::int64_t, kFirst> ready_{};
    int seen_ = 0, lost_ = 0;
    std::int64_t apart_ = 0, next_ = 0;
};

struct FilmRequest {
    std::uint32_t size, version, start, host;
    double fps;
    // Where Studio keeps its own limit of pictures a second, or nowhere.
    std::uint64_t limit;
    std::uint32_t done, kind;
    wchar_t name[128];
    char error[256];
};
#ifdef _WIN32
static_assert(sizeof(FilmRequest) == 552);
#endif
