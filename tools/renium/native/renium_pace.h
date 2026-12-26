#pragma once
// While Renium waits for something in a test, the rest of every frame in which
// Studio would only wait for the next one is skipped: the clock of the test is
// put forward once each of its sessions has finished its frame. A frame that
// takes longer than that takes as long as ever, so a game never sees a longer
// one than without this.
#include <algorithm>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <ctime>
#include <utility>

namespace renium_pace {
/// What a session says: whether something waits in it, whether it needs the real
/// time, two facts for the other sessions, and how many sessions its test has.
constexpr std::uint32_t kWaits = 1, kRealTime = 2, kFact = 4, kFacts = 3 * kFact, kSessions = 16;
constexpr std::uint32_t kParts = 32, kRequests = 64;
/// A little longer than the frames of Studio, so that the next one is due when
/// the clock gets there, whatever moment its own rhythm has.
constexpr std::int64_t kFrameMs = 17;
/// How long a session counts that shows no frame, and a request without answer,
/// and after how long without any session no test runs.
constexpr std::int64_t kSessionSeconds = 1, kRequestSeconds = 3, kRestSeconds = 5;

/// One session of the test: its server or one of its clients.
struct Part {
    std::uint32_t id, wants;
    std::int64_t seen;
    bool began, finished, front;
};

/// A connection that sent something outside and has no answer yet.
struct Request {
    std::atomic<std::uint64_t> connection;
    std::atomic<std::int64_t> since;
};

/// What the processes of one test share. All of it begins as zeros.
struct Shared {
    std::atomic<std::uint32_t> lock, facts, skips, processes;
    std::atomic<bool> skipping;
    /// How far the clock is ahead, and how far the date.
    std::atomic<std::int64_t> skipped, wall;
    /// When the last frame began, to where the clock was put after it, when one
    /// ended last, and how far the date was ahead in a test that is over.
    std::int64_t began, due, seen, rested;
    Part parts[kParts];
    Request requests[kRequests];
};

class Turn {
public:
    explicit Turn(Shared& shared) : lock_(shared.lock) {
        for (int tries = 0; tries < 100'000 && !held_; ++tries) {
            std::uint32_t open = 0;
            held_ = lock_.compare_exchange_weak(open, 1, std::memory_order_acquire);
        }
    }
    ~Turn() { if (held_) lock_.store(0, std::memory_order_release); }
    explicit operator bool() const { return held_; }
private:
    std::atomic<std::uint32_t>& lock_;
    bool held_ = false;
};

inline Part* Find(Shared& shared, std::uint32_t id, std::int64_t now, std::int64_t second) {
    Part *own = nullptr, *place = nullptr;
    for (auto& part : shared.parts) {
        if (part.id == id) own = &part;
        else if (part.id && now - part.seen > kSessionSeconds * second) part = {};
        if (!part.id && !place) place = &part;
    }
    if (own || !place) return own;
    *place = {};
    place->id = id;
    place->seen = now;
    return place;
}

inline bool Wanted(const Shared& shared) {
    bool waits = false, realTime = false;
    std::uint32_t expected = 0, present = 0;
    for (const auto& part : shared.parts) {
        if (!part.id) continue;
        ++present;
        waits |= part.wants & kWaits;
        realTime |= part.wants & kRealTime || part.front;
        expected = std::max(expected, part.wants / kSessions);
    }
    return waits && !realTime && present >= expected;
}

inline bool AwaitsAnswer(const Shared& shared, std::int64_t now, std::int64_t second) {
    return std::ranges::any_of(shared.requests, [&](const Request& request) {
        const auto since = request.since.load(std::memory_order_relaxed);
        return since && now - since < kRequestSeconds * second;
    });
}

/// The server of another test comes up. Its date is the real one again, but not
/// before the end of the last test, as this one may read what that one saved.
/// `late` when the game has read the real date already, which it then keeps.
inline void TestBegins(Shared& shared, bool late, std::int64_t now) {
    const Turn turn(shared);
    const auto ahead = shared.wall + std::exchange(shared.rested, 0) - (now - shared.seen);
    shared.wall = late ? 0 : std::max<std::int64_t>(0, ahead);
}

/// Between two tests the date is the real one.
inline void Rests(Shared& shared, std::int64_t now, std::int64_t second) {
    const Turn turn(shared);
    if (now - shared.seen > kRestSeconds * second) shared.rested += shared.wall.exchange(0);
}

/// Whether waits have to listen for skips after this.
inline bool Wants(Shared& shared, std::uint32_t id, std::uint32_t wants, std::int64_t now, std::int64_t second) {
    const Turn turn(shared);
    Part* own = turn ? Find(shared, id, now, second) : nullptr;
    if (own) own->wants = wants;
    return shared.skipping = Wanted(shared);
}

/// A session begins a frame.
inline void Began(Shared& shared, std::uint32_t id, std::int64_t now, std::int64_t second) {
    const Turn turn(shared);
    Part* own = turn ? Find(shared, id, now, second) : nullptr;
    if (!own) return;
    if (std::ranges::none_of(shared.parts, [](const Part& part) { return part.id && part.began; }))
        shared.began = now + shared.skipped;
    own->began = true;
}

/// A session has finished a frame. Answers whether the clock was put forward,
/// which happens only between the frames of all sessions.
inline bool Finished(Shared& shared, std::uint32_t id, std::uint32_t wants, bool front, std::int64_t now, std::int64_t second) {
    const Turn turn(shared);
    Part* own = turn ? Find(shared, id, now, second) : nullptr;
    if (!own) return false;
    // The test only stood still.
    if (now - own->seen > kRestSeconds * second) shared.wall += std::exchange(shared.rested, 0);
    shared.seen = own->seen = now;
    own->wants = wants;
    own->finished = own->began;
    own->front = front;
    std::uint32_t facts = 0;
    for (const auto& part : shared.parts) facts |= part.wants & kFacts;
    shared.facts = facts;
    const bool skipping = Wanted(shared);
    shared.skipping = skipping;
    if (std::ranges::any_of(shared.parts, [](const Part& part) { return part.id && !part.finished; })) return false;
    for (auto& part : shared.parts) part.began = part.finished = false;
    const auto frame = second * kFrameMs / 1000, clock = now + shared.skipped;
    auto due = shared.due + frame;
    if (due < clock - frame || due > clock + frame) due = shared.began + frame;
    shared.due = skipping && !AwaitsAnswer(shared, now, second) ? due : 0;
    if (shared.due <= clock) return false;
    shared.skipped += shared.due - clock;
    shared.wall += shared.due - clock;
    shared.skips.fetch_add(1);
    return true;
}

inline void Sent(Shared& shared, std::uint64_t connection, std::int64_t now) {
    for (auto& request : shared.requests)
        if (request.connection == connection) return request.since.store(now);
    for (auto& request : shared.requests) {
        std::uint64_t none = 0;
        if (request.connection.compare_exchange_strong(none, connection)) return request.since.store(now);
    }
}

inline void Answered(Shared& shared, std::uint64_t connection) {
    for (auto& request : shared.requests)
        if (request.connection == connection) {
            request.since = 0;
            request.connection = 0;
        }
}

/// Renium's plugin speaks through `os.date`: a time that no calendar has is a
/// question here, and the date is the answer.
constexpr std::int64_t kFirst = 5'000'000'000'000'000, kKind = 1'000'000'000'000, kArgument = 1'000'000;
constexpr int kYear = 6200;
enum class Ask { State, Wants, FrameBegins, FrameEnds, Learn, LearnEnd, TestBegins, Rests, Count };

struct Question {
    Ask ask;
    std::uint32_t argument, id;
};

inline bool Read(std::int64_t time, Question& question) {
    const auto value = time - kFirst;
    if (value < 0 || value >= static_cast<std::int64_t>(Ask::Count) * kKind) return false;
    question = {static_cast<Ask>(value / kKind), static_cast<std::uint32_t>(value % kKind / kArgument),
        static_cast<std::uint32_t>(value % kArgument)};
    return true;
}

inline void Answer(const Shared& shared, std::tm& date, std::int64_t second) {
    std::memset(&date, 0, sizeof(date));
    date.tm_year = kYear - 1900;
    date.tm_hour = static_cast<int>(shared.facts / kFact);
    date.tm_min = static_cast<int>(shared.wall / (second / 1000));
    date.tm_sec = shared.skipping;
}
}
