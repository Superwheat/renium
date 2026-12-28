#pragma once
// The clock of a test with a made-up real one, and in a process of its own. The
// test of each system has included its helper before this.
#include <cstdio>
#include <cstdlib>
#include <string>

#define CHECK(cond)                                                              \
    do {                                                                         \
        if (!(cond)) {                                                           \
            std::fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__,        \
                         __LINE__, #cond);                                       \
            std::exit(1);                                                        \
        }                                                                        \
    } while (0)

namespace {
constexpr std::int64_t kSecond = 6'000'000, kFrame = kSecond * kFrameMs / 1000;

struct Test {
    Shared memory{};
    std::int64_t now = kSecond;
    std::uint32_t wants[8]{};
    // How far a frame of all these sessions, which works this long, moves the clock.
    std::int64_t frame(std::int64_t work, std::initializer_list<std::uint32_t> sessions, bool front = false) {
        const auto before = now + memory.skipped;
        for (const auto id : sessions) Began(memory, id, now, kSecond);
        now += work;
        for (const auto id : sessions) Finished(memory, id, wants[id], front, now, kSecond);
        return now + memory.skipped - before;
    }
};

void SkipsOnlyWhatIsLeftOfAFrame() {
    Test test;
    test.frame(0, {1, 2});
    CHECK(test.frame(1'000, {1, 2}) == 1'000);
    test.wants[1] = kWaits + 2 * kSessions;
    test.frame(1'000, {1, 2});
    for (int i = 0; i < 100; ++i) CHECK(test.frame(20'000, {1, 2}) == kFrame);
    CHECK(test.memory.wall == test.memory.skipped);
    // A long frame stays as long as it is, and the ones after it catch up as in Studio.
    CHECK(test.frame(kFrame * 3 / 2, {1, 2}) == kFrame * 3 / 2);
    CHECK(test.frame(20'000, {1, 2}) == kFrame / 2);
    CHECK(test.frame(20'000, {1, 2}) == kFrame);
    CHECK(test.frame(kFrame * 10, {1, 2}) == kFrame * 10);
    CHECK(test.frame(20'000, {1, 2}) == kFrame);
    // One session alone does not move the clock of the other.
    CHECK(test.frame(20'000, {1}) == 20'000);
    CHECK(test.frame(20'000, {1}) == 20'000);
    test.frame(20'000, {2});
    // Nor does it while the other is in a frame.
    Began(test.memory, 2, test.now, kSecond);
    test.frame(20'000, {1});
    test.frame(20'000, {1});
    CHECK(Finished(test.memory, 2, 0, false, test.now, kSecond));
    Began(test.memory, 1, test.now, kSecond);
    test.frame(20'000, {2});
    CHECK(test.frame(20'000, {2}) == 20'000);
    CHECK(Finished(test.memory, 1, test.wants[1], false, test.now, kSecond));
    CHECK(!Wants(test.memory, 1, 0, test.now, kSecond));
    test.wants[1] = 0;
    test.frame(20'000, {1, 2});
    CHECK(test.frame(20'000, {1, 2}) == 20'000);
}

void TakesItsRealTimeWhereThatMatters() {
    Test test;
    test.wants[1] = kWaits + 3 * kSessions;
    test.frame(0, {1, 2});
    CHECK(test.frame(20'000, {1, 2}) == 20'000);
    test.frame(20'000, {1, 2, 3});
    CHECK(test.frame(20'000, {1, 2, 3}) == kFrame);
    test.wants[2] = kRealTime;
    CHECK(test.frame(20'000, {1, 2, 3}) == 20'000);
    test.wants[2] = 0;
    test.frame(20'000, {1, 2, 3});
    CHECK(test.frame(20'000, {1, 2, 3}) == kFrame);
    CHECK(test.frame(20'000, {1, 2, 3}, true) == 20'000);
    test.frame(20'000, {1, 2, 3});
    CHECK(test.frame(20'000, {1, 2, 3}) == kFrame);
    Sent(test.memory, 7, test.now);
    CHECK(test.frame(20'000, {1, 2, 3}) == 20'000);
    Answered(test.memory, 7);
    CHECK(test.frame(20'000, {1, 2, 3}) == kFrame);
    Sent(test.memory, 7, test.now);
    test.now += kRequestSeconds * kSecond;
    for (int i = 0; i < 3; ++i) test.frame(20'000, {1, 2, 3});
    CHECK(test.frame(20'000, {1, 2, 3}) == kFrame);
    CHECK(!test.memory.facts);
    test.wants[3] = kFact;
    test.frame(20'000, {1, 2, 3});
    CHECK(test.memory.facts == kFact);
}

void WaitsForTheRealDateBetweenTests() {
    Test test;
    test.wants[1] = kWaits;
    for (int i = 0; i < 499; ++i) test.frame(20'000, {1});
    const std::int64_t ahead = test.memory.wall, end = test.now;
    CHECK(ahead > 5 * kSecond);
    // A long frame and a player who joins after it are no other test.
    test.now += kSecond / 2;
    Rests(test.memory, test.now, kSecond);
    test.frame(4 * kSecond, {1});
    test.frame(0, {1, 2});
    CHECK(test.memory.wall >= ahead);
    for (const auto passed : {kSecond * 5 / 4, 2 * kSecond, 3 * kSecond}) {
        test.now = test.memory.seen + passed;
        const std::int64_t date = test.memory.seen + (test.memory.rests ? test.memory.ahead : test.memory.wall.load());
        Rests(test.memory, test.now, kSecond);
        CHECK(test.now + test.memory.wall == date);
    }
    // The next test takes the date as it is, and from there on it is that of its clock.
    const std::int64_t begun = test.memory.wall, skipped = test.memory.skipped;
    test.wants[5] = kWaits;
    test.now += 3 * kSecond;
    for (int i = 0; i < 99; ++i) test.frame(20'000, {5});
    CHECK(test.now > end && test.memory.wall - begun == test.memory.skipped - skipped);
    test.now += 60 * kSecond;
    Rests(test.memory, test.now, kSecond);
    CHECK(test.memory.wall == 0 && test.memory.skipped > 0);
}

void GoesOnWithoutAPlayerWhoLeft() {
    Test test;
    test.wants[1] = kWaits;
    for (int i = 0; i < 3; ++i) test.frame(20'000, {1, 2, 3});
    CHECK(test.frame(20'000, {1, 2, 3}) == kFrame);
    for (int i = 0; i < 70; ++i) test.frame(100'000, {1, 2});
    CHECK(test.frame(20'000, {1, 2}) == kFrame);
}

void TellsMeasuringFromRequests() {
    const std::string start("\x16\x03\x01\0\x44", 5);
    for (const char* host : {"fra2-128-116-5-3.roblox.com", "lms-aws-us-west-2.roblox.com", "ecsv2.roblox.com"})
        CHECK(OnlyMeasures(start + host) && !OnlyMeasures(host));
    for (const char* host : {"apis.roblox.com", "assetdelivery.roblox.com", "example.com"}) CHECK(!OnlyMeasures(start + host));
}

void HoldsWhileItConnects() {
    const auto holds = [] { return AwaitsAnswer(*shared, Now(), second); };
    const auto connection = socket(AF_INET, SOCK_STREAM, 0);
    sockaddr_in peer{};
    peer.sin_family = AF_INET;
    for (const std::uint32_t address : {0x7f000001u, 0xc0000201u}) {
        peer.sin_addr.s_addr = htonl(address);
        NoteConnects(connection, 9, reinterpret_cast<const sockaddr*>(&peer));
        CHECK(holds() == (address != 0x7f000001));
    }
    Closed(9);
    CHECK(!holds());
    // What a connection is for is asked with its first message alone.
    const std::string measuring("\x16\x03\x01\0\x44" "ecsv2.roblox.com", 21);
    CHECK(LeadsTo(connection, 9, "hello") == Leads::Inside && LeadsTo(connection, 9, measuring) == Leads::Inside);
    Closed(9);
    CHECK(LeadsTo(connection, 9, measuring) == Leads::Measures && LeadsTo(connection, 9, "hello") == Leads::Measures);
    Closed(9);
    for (const char* host : {"apis.roblox.com", "ecsv2.roblox.com"}) {
        const Search search(host, 9);
        CHECK(holds() == (host[0] == 'a'));
    }
    CHECK(!holds());
}

// How a program on this system reads its clock and the date, asks the helper
// and waits. The first of `waits` paces the frames.
struct System {
    double (*clock)();
    std::int64_t (*gameTime)();
    std::int64_t (*serverTime)();
    std::int64_t (*firstServerTime)();
    std::int64_t (*packetTime)();
    std::int64_t (*studioTime)();
    bool (*date)(std::tm&, std::int64_t);
    std::vector<void (*)(double)> waits;
};

void MovesTheClocksOfAProcess(const System& system) {
    const auto tell = [&](Ask ask, std::uint32_t id, std::uint32_t argument = 0) {
        std::tm date{};
        CHECK(system.date(date, kFirst + static_cast<std::int64_t>(ask) * kKind + argument * kArgument + id));
        CHECK(date.tm_year + 1900 == kYear);
    };
    tell(Ask::State, 0);
    std::atomic<bool> ends{false};
    std::atomic<int> longFrames{0};
    std::atomic<std::uint32_t> wants[3]{};
    const auto session = [&](std::uint32_t id) {
        for (double begun = system.clock(), due = begun; !ends; due += 1.0 / 60) {
            for (auto left = due - system.clock(); left > 0; left = due - system.clock()) system.waits[0](left);
            if (system.clock() - begun > 0.1) ++longFrames;
            begun = system.clock();
            tell(Ask::FrameBegins, id);
            tell(Ask::FrameEnds, id, wants[id]);
        }
    };
    std::thread server(session, 1), client(session, 2);
    tell(Ask::Learn, 0);
    system.gameTime();
    tell(Ask::Learn, 0, 1);
    system.serverTime();
    tell(Ask::LearnEnd, 0);
    const auto takes = [&](void (*wait)(double), double length) {
        const auto game = system.clock();
        const auto real = Now();
        while (system.clock() - game < length) wait(length);
        return static_cast<double>(Now() - real) / static_cast<double>(second);
    };
    for (const auto wait : system.waits) CHECK(takes(wait, 0.1) > 0.09);
    wants[1] = kWaits + 2 * kSessions;
    // A busy computer takes longer for some, so the fastest of each kind counts.
    std::vector<double> fastest(system.waits.size(), 1);
    const auto slowest = [&] { return *std::max_element(fastest.begin(), fastest.end()); };
    for (std::size_t i = 0; i < 60 && (slowest() > 0.5 || shared->skipped < 3 * second); ++i) {
        auto& best = fastest[i % fastest.size()];
        best = std::min(best, takes(system.waits[i % fastest.size()], 0.9));
    }
    std::printf("0.9 s of a test in %.2f s, %d long frames, %u skips\n", slowest(), longFrames.load(), shared->skips.load());
    CHECK(slowest() <= 0.5);
    for (const auto followed : {system.gameTime, system.serverTime, system.firstServerTime, system.packetTime}) CHECK(followed() - system.studioTime() >= 2);
    tell(Ask::Wants, 2, wants[2] = kRealTime);
    CHECK(takes(system.waits[0], 0.1) > 0.09);
    ends = true;
    server.join();
    client.join();
}

void TestThePace(const System& system) {
    SkipsOnlyWhatIsLeftOfAFrame();
    TakesItsRealTimeWhereThatMatters();
    WaitsForTheRealDateBetweenTests();
    GoesOnWithoutAPlayerWhoLeft();
    TellsMeasuringFromRequests();
    MovesTheClocksOfAProcess(system);
    HoldsWhileItConnects();
}
}
