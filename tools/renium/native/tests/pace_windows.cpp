#include "../renium_pace_windows.cpp"
#include "pace.h"
#include <chrono>

namespace {
std::int64_t Seconds() { return std::chrono::duration_cast<std::chrono::seconds>(std::chrono::system_clock::now().time_since_epoch()).count(); }
// Adding something keeps the functions from becoming one.
__declspec(noinline) std::int64_t GameNow() { return Seconds() + 3; }
__declspec(noinline) std::int64_t StudioNow() { return Seconds() + 4; }
__declspec(noinline) std::int64_t GameTime() { return std::min<std::int64_t>(_time64(nullptr), GameNow() - 3) + 1; }
__declspec(noinline) std::int64_t StudioTime() { return std::max<std::int64_t>(_time64(nullptr), StudioNow() - 4) + 2; }

// The way of a server's time and of the packets that carry it.
__declspec(noinline) std::int64_t Wall() { return Seconds() + 5; }
__declspec(noinline) std::int64_t TimeOfServer(bool first) {
    static std::atomic<int> firsts{0};
    if (!first) return std::max<std::int64_t>(Wall(), 9) - 4;
    ++firsts;
    return Wall() - 4;
}
std::int64_t ServerTime() { return TimeOfServer(false); }
std::int64_t FirstServerTime() { return TimeOfServer(true); }
__declspec(noinline) std::int64_t PacketTime() {
    if (second < 0) std::puts("[Test] The negotiated peer clock could not open its channel");
    return Wall() - 3;
}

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
    WSADATA winsock;
    CHECK(WSAStartup(MAKEWORD(2, 2), &winsock) == 0);
    LONG coarse = 1;
    Parameters input{sizeof(Parameters), 0, 0, 0, reinterpret_cast<std::uint64_t>(&coarse), {}};
    swprintf_s(input.test, L"renium-pace-test-%lu", GetCurrentProcessId());
    // The editor's window still holds the events of all processes of earlier tests.
    HANDLE left[std::size(others)];
    for (std::size_t at = 0; at < std::size(left); ++at) {
        wchar_t name[96];
        swprintf_s(name, L"%s-%zu", input.test, at);
        CHECK(left[at] = CreateEventW(nullptr, FALSE, FALSE, name));
    }
    ReniumPace(&input);
    CHECK(input.status == kRuns && coarse == 0);
    for (const HANDLE event : left) SetEvent(event);
    for (int tries = 0; tries < 500 && !wakes; ++tries) realSleep(10);
    CHECK(wakes);
    CHECK(IsFront());
    for (int tries = 0; tries < 500 && IsFront(); ++tries) realSleep(10);
    CHECK(!IsFront());
    TestThePace({
        &Clock, &GameTime, &ServerTime, &FirstServerTime, &PacketTime, &StudioTime,
        [](std::tm& date, std::int64_t time) { return _gmtime64_s(&date, &time) == 0; },
        {&WaitForAddress, [](double seconds) { Sleep(static_cast<DWORD>(seconds * 1000)); }},
    });
}
