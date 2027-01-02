#pragma once
#include <CoreGraphics/CoreGraphics.h>
#include <time.h>
#include <atomic>
#include <cstdint>

extern "C" bool ReniumStudioIsActive();

// Whether someone is at this Studio: it is in front, and the keyboard or the
// mouse was used a short while ago.
namespace renium_someone {
inline std::atomic<std::uint64_t> looked{0};
inline std::atomic<bool> there{false};

inline bool IsThere() {
    constexpr double kPresentSeconds = 60;
    const auto now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (now - looked < 50'000'000) return there;
    looked = now;
    return there = ReniumStudioIsActive()
        && CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType) < kPresentSeconds;
}
}
