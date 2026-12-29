#pragma once
// What the clock of a test needs in each of its processes, alike on every
// system. The file that includes this has included the system's sockets, and
// gives it the real clock in `Now` and what ends a wait in `Skipped`.
#include <cstdlib>
#include <cstring>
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
enum class Learns : std::uint32_t { Dates, ServerTime, Nothing };
struct Known {
    Caller caller;
    Learns by;
    bool moves;
};
std::mutex learning;
Known known[32];
std::atomic<std::uint32_t> knownCount{0};
thread_local Learns learns = Learns::Nothing;

bool AsksForCaller() { return shared->wall.load(std::memory_order_acquire) || learns != Learns::Nothing; }

struct Range {
    const char* begin;
    const char* end;
    bool Holds(const void* at) const { return at >= begin && at < end; }
};
Range StudioCode();
Range StudioTexts();

// The place that an instruction, or two of them, name relative to themselves.
#if defined(__aarch64__) || defined(_M_ARM64)
constexpr std::ptrdiff_t kInstruction = 4;
const char* NamedBy(const char* instruction) {
    std::uint32_t words[2];
    std::memcpy(words, instruction, sizeof(words));
    const auto [adrp, add] = words;
    if ((adrp & 0x9f000000) != 0x90000000 || (add & 0xffc003e0) != (0x91000000 | (adrp & 31) << 5)) return nullptr;
    const auto pages = static_cast<std::int32_t>((adrp & 0xffffe0) << 8 | (adrp >> 29 & 3) << 11) >> 11;
    return reinterpret_cast<const char*>((reinterpret_cast<std::uintptr_t>(instruction) & ~0xfffull) + pages * 4096ll + (add >> 10 & 0xfff));
}
#else
constexpr std::ptrdiff_t kInstruction = 1;
const char* NamedBy(const char* lea) {
    std::int32_t distance;
    std::memcpy(&distance, lea + 3, sizeof(distance));
    const auto* bytes = reinterpret_cast<const unsigned char*>(lea);
    return (bytes[0] & 0xfb) == 0x48 && bytes[1] == 0x8d && (bytes[2] & 0xc7) == 5 ? lea + 7 + distance : nullptr;
}
#endif

// `GetServerTimeNow` reads the date at another place when it is first asked.
constexpr std::ptrdiff_t kSameFunction = 0x200;

// A server dates packets for its clients, by which `GetServerTimeNow` goes
// there, and no script can make it do so to learn from. It reads the date
// through the function that `GetServerTimeNow` uses, in the files that log
// these. What else goes through that function dates timers, and those must not
// jump.
constexpr std::string_view kPacketTexts[] = {"peer clock could not open", "Accepted new H3 connection"};
constexpr std::ptrdiff_t kSameFile = 0x8000;
constexpr std::size_t kTextLength = 128;

bool DatesPackets(const void* call) {
    const auto code = StudioCode(), texts = StudioTexts();
    if (!code.Holds(call)) return false;
    const auto* const at = static_cast<const char*>(call);
    const auto* const last = at + std::min(kSameFile, code.end - at);
    for (const auto* place = at - std::min(kSameFile, at - code.begin); place < last; place += kInstruction) {
        const auto* text = NamedBy(place);
        if (!texts.Holds(text)) continue;
        const std::string_view said(text, std::min<std::size_t>(kTextLength, texts.end - text));
        for (const auto wanted : kPacketTexts)
            if (said.substr(0, said.find('\0')).find(wanted) != said.npos) return true;
    }
    return false;
}

std::int64_t WallAhead(const Caller& caller) {
    const auto wall = shared->wall.load(std::memory_order_acquire);
    const auto count = knownCount.load(std::memory_order_acquire);
    bool likeServerTime = false, inServerTime = false;
    for (const auto* one = known; one < known + count; ++one) {
        if (one->caller == caller) return one->moves ? wall : 0;
        if (one->by != Learns::ServerTime || one->caller.frames[0] != caller.frames[0]) continue;
        likeServerTime = true;
        inServerTime |= std::abs(static_cast<const char*>(one->caller.frames[1]) - static_cast<const char*>(caller.frames[1])) < kSameFunction;
    }
    const bool taught = learns != Learns::Nothing;
    if (count == std::size(known) || !(taught || likeServerTime)) return 0;
    const bool moves = taught || inServerTime || DatesPackets(caller.frames[1]);
    const std::lock_guard lock(learning);
    if (knownCount.load() == count) {
        known[count] = {caller, learns, moves};
        knownCount.store(count + 1, std::memory_order_release);
    }
    return moves ? wall : 0;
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

bool AsksOverHttp(std::string_view sent) {
    return std::ranges::any_of(std::initializer_list<std::string_view>{"GET ", "POST ", "PUT ", "PATCH ", "DELETE ", "HEAD "},
        [&](std::string_view verb) { return sent.starts_with(verb); });
}

// Studio measures the ways to its data centers and reports on itself over
// connections of their own, whose first message names the host. No answer of
// theirs reaches a game.
bool NamesMeasuringHost(std::string_view text) {
    return std::ranges::any_of(std::initializer_list<std::string_view>{"-128-116-", "lms-", "lms.", "roblox-poc.", "ecsv2.", "ephemeralcounters.", "client-telemetry.", "metrics."},
        [&](std::string_view host) { return text.find(host) != text.npos; });
}
bool OnlyMeasures(std::string_view first) { return first.starts_with("\x16\x03") && NamesMeasuringHost(first); }

// What a connection is for is asked once: Studio sends much in small pieces.
enum class Leads : std::uint32_t { Outside, Inside, Measures };
struct Connected {
    std::atomic<std::uint64_t> connection;
    std::atomic<Leads> to;
};
Connected connected[256];

// Less than this is no request: it says that a connection is alive or ends.
constexpr std::size_t kSmallestRequest = 50;

template <typename Socket>
Leads LeadsTo(Socket socket, std::uint64_t connection, std::string_view first) {
    for (const auto& known : connected)
        if (known.connection.load(std::memory_order_acquire) == connection) return known.to;
    const auto to = OnlyMeasures(first) ? Leads::Measures : IsOutside(socket) ? Leads::Outside : Leads::Inside;
    if (to == Leads::Measures) Answered(*shared, connection);
    constexpr std::uint64_t kTaken = ~std::uint64_t{0};
    for (auto& free : connected) {
        std::uint64_t none = 0;
        if (free.connection.load(std::memory_order_relaxed) || !free.connection.compare_exchange_strong(none, kTaken)) continue;
        free.to = to;
        free.connection.store(connection, std::memory_order_release);
        break;
    }
    return to;
}

void Forget(std::uint64_t connection) {
    for (auto& known : connected)
        if (known.connection == connection) known.connection = 0;
}

template <typename Socket>
void NoteSent(Socket socket, std::uint64_t connection, const void* data, std::size_t size) {
    if (size < kSmallestRequest || !data) return;
    const std::string_view sent(static_cast<const char*>(data), size);
    const auto to = LeadsTo(socket, connection, sent);
    if (to == Leads::Outside) Sent(*shared, connection, Now());
    else if (to == Leads::Inside && AsksOverHttp(sent)) Sent(*shared, connection, Now() - kRequestSeconds * second + second / 4);
}

template <typename Socket>
void NoteConnects(Socket socket, std::uint64_t connection, const sockaddr* peer) {
    Forget(connection);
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
    Forget(connection);
}

// Until when pictures go to the window without waiting for the display.
std::atomic<std::int64_t> displayFreeUntil{0};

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
    case Ask::Learn: learns = question.argument ? Learns::ServerTime : Learns::Dates; break;
    case Ask::LearnEnd: learns = Learns::Nothing; break;
    case Ask::Rests: Rests(*shared, Now(), second); break;
    // The game has read the real date before this helper came.
    case Ask::KeepsDate: shared->wall = 0; break;
    case Ask::FreesDisplay: displayFreeUntil = Now() + question.argument * second; break;
    case Ask::Count: break;
    }
    Answer(*shared, *date, second);
    return true;
}
}
