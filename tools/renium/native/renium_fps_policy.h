#pragma once
#include <algorithm>
#include <array>
#include <chrono>
#include <cstdint>
#include <mutex>

namespace renium_fps {
constexpr unsigned kActionStatus = 0;
constexpr unsigned kActionDefault = 1;
constexpr unsigned kActionUnlock = 2;

constexpr std::uint64_t kLeaseMs = 5000;

inline bool Unlocked(unsigned mode, std::uint64_t deadline, std::uint64_t now) {
    return mode == kActionUnlock && now < deadline;
}

/// Lets each view begin no more than so many frames a second. Studio decides
/// whether to draw a frame on the thread that runs the game, so waiting there
/// makes all of it slower, as a display or a slow device does.
class Pace {
public:
    using Clock = std::chrono::steady_clock;

    /// How long the frame of `view` that is about to begin has to wait. One that
    /// was a little late is made up for, one that took too long is not.
    Clock::duration Waits(const void* view, Clock::time_point now, std::uint32_t most) {
        const auto length = std::chrono::round<Clock::duration>(std::chrono::duration<double>(1.0 / most));
        const std::lock_guard lock(mutex_);
        auto known = std::ranges::find(views_, view, &View::view);
        if (known == views_.end()) {
            known = std::ranges::min_element(views_, {}, &View::due);
            *known = {view, now};
        }
        auto& due = known->due;
        if (now - due > length || due - now > length) due = now;
        const auto waits = (std::max)(due - now, Clock::duration{});
        due += length;
        return waits;
    }

private:
    struct View {
        const void* view = nullptr;
        Clock::time_point due{};
    };
    std::mutex mutex_;
    std::array<View, 8> views_{};
};
}
