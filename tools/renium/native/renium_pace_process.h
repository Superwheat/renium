#pragma once
// What the clock of a test needs in each of its processes, alike on every
// system. The file that includes this has included the system's sockets, and
// gives it the real clock in `Now` and what ends a wait in `Skipped`.
#include <initializer_list>
#include <mutex>
#include <string_view>
#include "renium_pace.h"

namespace {
using namespace renium_pace;

Shared* shared = nullptr;
std::int64_t second = 0, joined = 0;

std::int64_t Now();
bool IsFront();
void Skipped();

std::int64_t Ahead() { return shared->skipped.load(std::memory_order_acquire) - joined; }

// The waits of this process that a skip can bring to their end.
struct Wait {
    enum State : std::uint32_t { Free, Taken, Waiting, Waking };
    std::atomic<std::uint32_t> state;
    std::atomic<std::uint32_t> kind;
    std::atomic<void*> address;
};
Wait waits[256];

class Listed {
public:
    explicit Listed(void* address, std::uint32_t kind = 0) {
        for (auto& wait : waits) {
            std::uint32_t free = Wait::Free;
            if (wait.state.load(std::memory_order_relaxed) != free || !wait.state.compare_exchange_strong(free, Wait::Taken)) continue;
            wait.address = address;
            wait.kind = kind;
            wait.state = Wait::Waiting;
            wait_ = &wait;
            return;
        }
    }
    // Not while a skip still wakes it, as what is waited on may go after this.
    ~Listed() {
        for (std::uint32_t waiting = Wait::Waiting; wait_ && !wait_->state.compare_exchange_weak(waiting, Wait::Free); waiting = Wait::Waiting) {}
    }
    Listed(const Listed&) = delete;
private:
    Wait* wait_ = nullptr;
};

template <typename Wake>
void WakeListed(Wake wake) {
    for (auto& wait : waits) {
        std::uint32_t waiting = Wait::Waiting;
        if (wait.state.load(std::memory_order_relaxed) != waiting || !wait.state.compare_exchange_strong(waiting, Wait::Waking)) continue;
        wake(wait.address.load(), wait.kind.load());
        wait.state = Wait::Waiting;
    }
}

// Only the short waits, with which frames are paced and jobs come due.
bool Follows(std::int64_t length) {
    return length > 0 && length <= second && shared->skipping.load(std::memory_order_relaxed);
}
std::int64_t Left(std::int64_t end) { return std::max<std::int64_t>(0, end - Now() - Ahead()); }

// The date moves for the game alone. What Studio itself signs and stores goes
// by the real one, so calls from Luau are told by the functions they come
// through, of which `os.time` has one of its own and `DateTime.now` and
// `GetServerTimeNow` the second.
constexpr std::uint32_t kTimeCallers = 1, kDateCallers = 2;
struct Caller {
    void* frames[2];
    bool operator==(const Caller&) const = default;
};
std::mutex learning;
Caller learned[16];
std::atomic<std::uint32_t> learnedCount{0};
thread_local bool learns = false;

bool AsksForCaller() { return shared->wall.load(std::memory_order_acquire) || learns; }

std::int64_t WallAhead(const Caller& caller) {
    const auto count = learnedCount.load(std::memory_order_acquire);
    if (std::find(learned, learned + count, caller) != learned + count) return shared->wall.load(std::memory_order_acquire);
    if (learns) {
        const std::lock_guard lock(learning);
        const auto last = learnedCount.load();
        if (last < std::size(learned)) {
            learned[last] = caller;
            learnedCount.store(last + 1, std::memory_order_release);
        }
    }
    return 0;
}

// A request to somewhere else takes its real time, from the search for its host
// on, so the game gets no less of it, and so does one to this machine for as
// long as those usually take.
template <typename Socket>
bool IsOutside(Socket socket, const sockaddr* peer) {
    int kind = 0;
    socklen_t kindSize = sizeof(kind);
    if (!peer || getsockopt(socket, SOL_SOCKET, SO_TYPE, reinterpret_cast<char*>(&kind), &kindSize) || kind != SOCK_STREAM) return false;
    const auto loops = [](const void* address) { return *static_cast<const unsigned char*>(address) == 127; };
    if (peer->sa_family == AF_INET) return !loops(&reinterpret_cast<const sockaddr_in*>(peer)->sin_addr);
    if (peer->sa_family != AF_INET6) return false;
    const auto& address = reinterpret_cast<const sockaddr_in6*>(peer)->sin6_addr;
    return !IN6_IS_ADDR_LOOPBACK(&address) && !(IN6_IS_ADDR_V4MAPPED(&address) && loops(address.s6_addr + 12));
}

template <typename Socket>
bool IsOutside(Socket socket) {
    sockaddr_storage peer{};
    socklen_t size = sizeof(peer);
    return !getpeername(socket, reinterpret_cast<sockaddr*>(&peer), &size) && IsOutside(socket, reinterpret_cast<sockaddr*>(&peer));
}

bool AsksOverHttp(const char* data, std::size_t size) {
    return std::ranges::any_of(std::initializer_list<std::string_view>{"GET ", "POST ", "PUT ", "PATCH ", "DELETE ", "HEAD "},
        [&](std::string_view verb) { return std::string_view(data, size).starts_with(verb); });
}

// Studio measures the ways to its data centers and reports on itself over
// connections of their own, whose first message names the host. No answer of
// theirs reaches a game.
bool NamesMeasuringHost(std::string_view text) {
    return std::ranges::any_of(std::initializer_list<std::string_view>{"-128-116-", "lms-", "lms.", "roblox-poc.", "ecsv2.", "ephemeralcounters.", "client-telemetry.", "metrics."},
        [&](std::string_view host) { return text.find(host) != text.npos; });
}
bool OnlyMeasures(std::string_view first) { return first.starts_with("\x16\x03") && NamesMeasuringHost(first); }
std::atomic<std::uint64_t> measures[64];

// Less than this is no request: it says that a connection is alive or ends.
constexpr std::size_t kSmallestRequest = 50;

template <typename Socket>
void NoteSent(Socket socket, std::uint64_t connection, const void* data, std::size_t size) {
    if (size < kSmallestRequest || !data) return;
    if (std::ranges::any_of(measures, [&](const auto& place) { return place == connection; })) return;
    if (OnlyMeasures({static_cast<const char*>(data), size})) {
        Answered(*shared, connection);
        for (auto& place : measures)
            if (std::uint64_t none = 0; place.compare_exchange_strong(none, connection)) return;
    }
    if (IsOutside(socket)) Sent(*shared, connection, Now());
    else if (AsksOverHttp(static_cast<const char*>(data), size)) Sent(*shared, connection, Now() - kRequestSeconds * second + second / 4);
}

template <typename Socket>
void NoteConnects(Socket socket, std::uint64_t connection, const sockaddr* peer) {
    if (IsOutside(socket, peer)) Sent(*shared, connection, Now());
}

// A search for a host goes by its thread, which no socket has as its number.
class Search {
public:
    Search(const char* host, std::uint64_t thread) : search_(thread | std::uint64_t{1} << 63) {
        if (host && !NamesMeasuringHost(host)) Sent(*shared, search_, Now());
    }
    ~Search() { Answered(*shared, search_); }
    Search(const Search&) = delete;
private:
    const std::uint64_t search_;
};

void Closed(std::uint64_t connection) {
    Answered(*shared, connection);
    for (auto& place : measures)
        if (place == connection) place = 0;
}

bool AnswersQuestion(std::tm* date, const std::int64_t* time) {
    Question question;
    if (!date || !time || !Read(*time, question)) return false;
    switch (question.ask) {
    case Ask::State: break;
    case Ask::FrameBegins: Began(*shared, question.id, Now(), second); break;
    case Ask::FrameEnds:
        if (Finished(*shared, question.id, question.argument, IsFront(), Now(), second)) Skipped();
        break;
    case Ask::Wants:
        if (!Wants(*shared, question.id, question.argument, Now(), second)) Skipped();
        break;
    case Ask::Learn: learns = true; break;
    case Ask::LearnEnd: learns = false; break;
    case Ask::Count: break;
    }
    Answer(*shared, *date, second);
    return true;
}
}
