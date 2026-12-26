#include "../renium_pace_windows.cpp"
#include "pace.h"

namespace {
// Adding something keeps the two functions from becoming one.
__declspec(noinline) std::int64_t GameTime() { return _time64(nullptr) + 1; }
__declspec(noinline) std::int64_t StudioTime() { return _time64(nullptr) + 2; }

double Clock() {
    LARGE_INTEGER counter;
    QueryPerformanceCounter(&counter);
    return static_cast<double>(counter.QuadPart) / static_cast<double>(second);
}

void WaitForAddress(double seconds) {
    int never = 0, same = 0;
    WaitOnAddress(&never, &same, sizeof(never), static_cast<DWORD>(seconds * 1000 + 1));
}
}

int main() {
    LONG coarse = 1;
    Parameters input{sizeof(Parameters), 0, 0, 0, reinterpret_cast<std::uint64_t>(&coarse), {}};
    swprintf_s(input.test, L"renium-pace-test-%lu", GetCurrentProcessId());
    ReniumPace(&input);
    CHECK(input.status == kRuns && coarse == 0);
    TestThePace({
        &Clock, &GameTime, &StudioTime,
        [](std::tm& date, std::int64_t time) { return _gmtime64_s(&date, &time) == 0; },
        {&WaitForAddress, [](double seconds) { Sleep(static_cast<DWORD>(seconds * 1000)); }},
    });
}
