#include "../renium_pace_macos.mm"
#include "pace.h"

extern "C" bool ReniumStudioIsActive() { return false; }

namespace {
std::int64_t Seconds() { return std::chrono::duration_cast<std::chrono::seconds>(std::chrono::system_clock::now().time_since_epoch()).count(); }
// Adding something keeps the functions from becoming one.
__attribute__((noinline)) std::int64_t GameNow() { return Seconds() + 3; }
__attribute__((noinline)) std::int64_t StudioNow() { return Seconds() + 4; }
__attribute__((noinline)) std::int64_t GameTime() { return std::min<std::int64_t>(time(nullptr), GameNow() - 3) + 1; }
__attribute__((noinline)) std::int64_t StudioTime() { return std::max<std::int64_t>(time(nullptr), StudioNow() - 4) + 2; }

// The way of a server's time and of the packets that carry it.
__attribute__((noinline)) std::int64_t Wall() { return Seconds() + 5; }
__attribute__((noinline)) std::int64_t TimeOfServer(bool first) {
    static std::atomic<int> firsts{0};
    if (!first) return std::max<std::int64_t>(Wall(), 9) - 4;
    ++firsts;
    return Wall() - 4;
}
std::int64_t ServerTime() { return TimeOfServer(false); }
std::int64_t FirstServerTime() { return TimeOfServer(true); }
__attribute__((noinline)) std::int64_t PacketTime() {
    if (second < 0) std::puts("[Test] The negotiated peer clock could not open its channel");
    return Wall() - 3;
}

double Clock() { return static_cast<double>(mach_absolute_time()) / static_cast<double>(second); }

void WaitForAddress(double seconds) {
    std::uint32_t never = 0;
    __ulock_wait(kCompare | kNoErrno, &never, 0, static_cast<std::uint32_t>(seconds * 1e6 + 1));
}

void WaitForCondition(double seconds) {
    pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
    pthread_cond_t condition = PTHREAD_COND_INITIALIZER;
    const auto length = Spec(static_cast<std::int64_t>(seconds * 1e9));
    pthread_mutex_lock(&mutex);
    pthread_cond_timedwait_relative_np(&condition, &mutex, &length);
    pthread_mutex_unlock(&mutex);
}

void WaitTillDate(double seconds) {
    pthread_mutex_t mutex = PTHREAD_MUTEX_INITIALIZER;
    pthread_cond_t condition = PTHREAD_COND_INITIALIZER;
    timespec now;
    clock_gettime(CLOCK_REALTIME, &now);
    const auto till = Spec(Nanos(now) + static_cast<std::int64_t>(seconds * 1e9));
    pthread_mutex_lock(&mutex);
    pthread_cond_timedwait(&condition, &mutex, &till);
    pthread_mutex_unlock(&mutex);
}

void WaitForNotice(double seconds) {
    std::mutex mutex;
    std::condition_variable condition;
    std::unique_lock lock(mutex);
    condition.wait_for(lock, std::chrono::duration<double>(seconds));
}

void SleepSpec(double seconds) {
    const auto length = Spec(static_cast<std::int64_t>(seconds * 1e9));
    nanosleep(&length, nullptr);
}
}

int main() {
    char folder[] = "/tmp/renium-pace-test-XXXXXX";
    CHECK(mkdtemp(folder));
    setenv("RENIUM_NATIVE_DIR", folder, 1);
    const char* problem = ReniumPace("shared");
    if (problem) std::fprintf(stderr, "%s\n", problem);
    CHECK(!problem);
    CHECK(!unlink((std::string(folder) + "/shared").c_str()) && !rmdir(folder));
    TestThePace({
        &Clock, &GameTime, &ServerTime, &FirstServerTime, &PacketTime, &StudioTime,
        [](std::tm& date, std::int64_t asked) { const time_t time = asked; return gmtime_r(&time, &date) != nullptr; },
        {&WaitForAddress, &WaitForCondition, &WaitTillDate, &WaitForNotice, &SleepSpec,
            [](double seconds) { std::this_thread::sleep_for(std::chrono::duration<double>(seconds)); }},
    });
}
