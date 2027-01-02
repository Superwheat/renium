#pragma once
#include <algorithm>
#include <array>
#include <chrono>
#include <cstdint>
#include <mutex>
#include "renium_limit.h"

namespace renium_fps {
constexpr unsigned kActionStatus = 0;
constexpr unsigned kActionDefault = 1;
constexpr unsigned kActionUnlock = 2;

constexpr std::uint64_t kLeaseMs = 5000;

inline bool Unlocked(unsigned mode, std::uint64_t deadline, std::uint64_t now) {
    return mode == kActionUnlock && now < deadline;
}

/// Lets each view begin no more than so many frames a second, as a display or a
/// slow device does. Studio's own limit takes over from the first frames that
/// have to wait, as a game that waits here answers the mouse and the keys later.
/// Where Studio has no limit, or does not keep to it, they all wait here: on the
/// thread that runs the game, so that all of it gets slower.
class Pace {
public:
    using Clock = std::chrono::steady_clock;

    /// 0 lets Studio draw as many as it does by itself. `limit` is where it keeps
    /// its own, or nowhere.
    void Hold(std::uint32_t most, volatile std::int32_t* limit) {
        const std::lock_guard lock(mutex_);
        if (most == most_) return;
        LetGo();
        most_ = most;
        limit_ = StudioLimit::Checked(limit);
    }

    std::uint32_t most() {
        const std::lock_guard lock(mutex_);
        return most_;
    }

    /// How long the frame of `view` that is about to begin has to wait. One that
    /// was a little late is made up for, one that took too long is not.
    Clock::duration Waits(const void* view, Clock::time_point now) {
        const std::lock_guard lock(mutex_);
        if (most_ == 0) return {};
        if (limited_) {
            if (view == limited_) Look(now);
            return {};
        }
        const auto length = std::chrono::round<Clock::duration>(std::chrono::duration<double>(1.0 / most_));
        auto known = std::ranges::find(views_, view, &View::view);
        if (known == views_.end()) {
            known = std::ranges::min_element(views_, {}, &View::due);
            *known = {view, now};
        }
        auto& due = known->due;
        if (now - due > length || due - now > length) due = now;
        const auto waits = (std::max)(due - now, Clock::duration{});
        due += length;
        known->waited = waits.count() > 0 ? known->waited + 1 : 0;
        if (limit_ && known->waited == kWaited) {
            StudioLimit::Want(limit_, StudioLimit::kCap, static_cast<std::int32_t>(most_));
            limited_ = view;
            since_ = now;
            frames_ = 0;
        }
        return waits;
    }

private:
    static constexpr int kWaited = 4;

    /// Whether Studio keeps to its limit.
    void Look(Clock::time_point now) {
        ++frames_;
        const std::chrono::duration<double> passed = now - since_;
        if (passed.count() < 1) return;
        if (frames_ > passed.count() * most_ * 1.1 + 2) {
            LetGo();
            limit_ = nullptr;
        }
        since_ = now;
        frames_ = 0;
    }

    void LetGo() {
        if (limited_) StudioLimit::Want(limit_, StudioLimit::kCap, 0);
        limited_ = nullptr;
        views_ = {};
    }

    struct View {
        const void* view = nullptr;
        Clock::time_point due{};
        int waited = 0;
    };
    std::mutex mutex_;
    std::array<View, 8> views_{};
    std::uint32_t most_ = 0;
    volatile std::int32_t* limit_ = nullptr;
    /// The view that had to wait.
    const void* limited_ = nullptr;
    Clock::time_point since_{};
    int frames_ = 0;
};
}
