#pragma once
// Gives one player of a test less than this computer has: a line that carries
// only so much in a second, and a processor that is so many times slower. The
// file that includes this has included the system's sockets.
//
// The server and the players of a test talk over UDP on this machine. Each side
// holds back what it sends itself: a packet arrives once the line has carried
// it and all before it, and is lost where too many wait, as on a real one. So
// what the game sees of it, late and lost packets and a longer ping, comes from
// Roblox's own network code.
#include <algorithm>
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstring>
#include <map>
#include <mutex>
#include <queue>
#include <thread>
#include <utility>
#include <vector>

namespace renium_weak {
#ifdef _WIN32
using Socket = SOCKET;
using Length = int;
#else
using Socket = int;
using Length = socklen_t;
#endif
using Clock = std::chrono::steady_clock;
using Seconds = std::chrono::duration<double>;

/// What a packet has around it on a real line, for how long packets wait in
/// front of one at the most, and how many bytes may wait there at any speed.
constexpr double kAround = 28, kLongestWait = 0.3, kLeastRoom = 16 * 1500;

struct Packet {
    Clock::time_point due;
    Socket socket;
    sockaddr_storage to;
    Length size;
    std::vector<char> data;
    bool operator<(const Packet& other) const { return due > other.due; }
};
/// Sends it as the system does. A `size` of 0: to where the socket is connected.
void Deliver(const Packet& packet);

struct Told {
    std::uint64_t carried = 0;
    std::uint32_t lost = 0, waitingMs = 0;
};

/// The port at the other end of a socket that talks to this machine over UDP.
inline std::uint16_t PortOf(const sockaddr* address) {
    if (address->sa_family == AF_INET) {
        const auto& to = *reinterpret_cast<const sockaddr_in*>(address);
        return *reinterpret_cast<const unsigned char*>(&to.sin_addr) == 127 ? ntohs(to.sin_port) : 0;
    }
    if (address->sa_family != AF_INET6) return 0;
    const auto& to = *reinterpret_cast<const sockaddr_in6*>(address);
    const bool inside = IN6_IS_ADDR_LOOPBACK(&to.sin6_addr) || (IN6_IS_ADDR_V4MAPPED(&to.sin6_addr) && to.sin6_addr.s6_addr[12] == 127);
    return inside ? ntohs(to.sin6_port) : 0;
}

inline std::uint16_t PeerOf(Socket socket, const sockaddr* to) {
    int kind = 0;
    Length length = sizeof(kind);
    if (getsockopt(socket, SOL_SOCKET, SO_TYPE, reinterpret_cast<char*>(&kind), &length) || kind != SOCK_DGRAM) return 0;
    sockaddr_storage peer{};
    length = sizeof(peer);
    if (!to && getpeername(socket, reinterpret_cast<sockaddr*>(&peer), &length)) return 0;
    return PortOf(to ? to : reinterpret_cast<sockaddr*>(&peer));
}

class Lines {
public:
    /// `rate` in bytes a second, 0 for as much as there is. Port 0 stands for
    /// every other end without a line of its own.
    void Limit(std::uint16_t port, double rate) {
        const std::lock_guard lock(mutex_);
        rates_[port] = rate;
        limits_ = std::ranges::any_of(rates_, [](const auto& rate) { return rate.second > 0; });
        watches_ = limits_ || asks_;
    }

    /// Called for all that Studio sends. True: it is on its way.
    template <typename Copy>
    bool Takes(Socket socket, const sockaddr* to, Length size, Copy copy) {
        if (!watches_.load(std::memory_order_relaxed)) return false;
        const auto port = PeerOf(socket, to);
        if (!port) return false;
        std::unique_lock lock(mutex_);
        if (asks_) Note(socket);
        const auto own = rates_.find(port);
        const double rate = own != rates_.end() ? own->second : rates_[0];
        if (rate <= 0) return false;
        Packet packet{{}, socket, {}, to ? size : 0, {}};
        if (to) std::memcpy(&packet.to, to, std::min<std::size_t>(size, sizeof(packet.to)));
        copy(packet.data);
        auto& line = lines_[port];
        const auto now = Clock::now();
        const auto begins = std::max(line.free, now);
        if (Seconds(begins - now).count() > std::max(kLongestWait, kLeastRoom / rate)) {
            ++line.told.lost;
            return true;
        }
        const auto length = static_cast<double>(packet.data.size()) + kAround;
        line.free = packet.due = begins + std::chrono::duration_cast<Clock::duration>(Seconds(length / rate));
        line.told.carried += static_cast<std::uint64_t>(length);
        packets_.push(std::move(packet));
        if (!std::exchange(runs_, true)) std::thread([this] { Run(); }).detach();
        lock.unlock();
        changed_.notify_one();
        return true;
    }

    /// The port this process sends from, and 0 if it sends nothing for a while.
    std::uint16_t Own() {
        std::unique_lock lock(mutex_);
        asks_ = watches_ = true;
        noted_.wait_for(lock, std::chrono::seconds(2), [this] { return !asks_; });
        asks_ = false;
        watches_ = limits_;
        return own_;
    }

    Told Tell(std::uint16_t port) {
        const std::lock_guard lock(mutex_);
        Told told;
        for (const auto& [at, line] : lines_) {
            if (port && at != port) continue;
            told.carried += line.told.carried;
            told.lost += line.told.lost;
            const auto waits = std::chrono::duration_cast<std::chrono::milliseconds>(line.free - Clock::now()).count();
            told.waitingMs = std::max(told.waitingMs, static_cast<std::uint32_t>(std::max<long long>(waits, 0)));
        }
        return told;
    }

private:
    struct Line {
        Clock::time_point free{};
        Told told;
    };

    void Note(Socket socket) {
        sockaddr_storage own{};
        Length length = sizeof(own);
        if (getsockname(socket, reinterpret_cast<sockaddr*>(&own), &length)) return;
        own_ = ntohs(own.ss_family == AF_INET6 ? reinterpret_cast<sockaddr_in6*>(&own)->sin6_port : reinterpret_cast<sockaddr_in*>(&own)->sin_port);
        asks_ = false;
        noted_.notify_all();
    }

    void Run() {
        std::unique_lock lock(mutex_);
        for (;;) {
            if (packets_.empty()) {
                changed_.wait(lock);
                continue;
            }
            if (const auto due = packets_.top().due; due > Clock::now()) {
                changed_.wait_until(lock, due);
                continue;
            }
            const auto packet = packets_.top();
            packets_.pop();
            lock.unlock();
            Deliver(packet);
            lock.lock();
        }
    }

    std::mutex mutex_;
    std::condition_variable changed_, noted_;
    std::atomic<bool> watches_{false};
    bool limits_ = false, asks_ = false, runs_ = false;
    std::uint16_t own_ = 0;
    std::map<std::uint16_t, double> rates_;
    std::map<std::uint16_t, Line> lines_;
    std::priority_queue<Packet> packets_;
};
/// It outlives everything that still sends while the process ends.
inline Lines& lines = *new Lines;

inline void Awake() {
#if defined(_MSC_VER)
    YieldProcessor();
#elif defined(__aarch64__)
    __asm__ volatile("yield");
#else
    __builtin_ia32_pause();
#endif
}

/// Stops and goes on with all threads of this process but the one that calls.
/// Between the two that one may not wait for any of them, so it neither takes
/// memory nor writes anything.
struct Others {
    void Find();
    void Stop();
    void Go();
    void Sleep(double seconds);
};

/// A processor that is `times` slower: after each moment of work all threads
/// stand still for as many as it takes. That is short beside a frame, so what
/// works in a frame takes that much longer, whatever thread it is on.
class Processor {
public:
    void Slow(double times) {
        const std::lock_guard lock(mutex_);
        times_ = times;
        if (times > 1 && !runs_.exchange(true)) std::thread([this] { Run(); }).detach();
    }
    double Times() const { return std::max(1.0, times_.load()); }

private:
    static constexpr double kWorks = 0.0015, kMostOwed = 0.1;
    static constexpr int kFindsAgain = 40;

    void Run() {
        Others others;
        double owed = 0;
        for (int at = 0;; ++at) {
            const double times = times_;
            if (times <= 1) {
                const std::lock_guard lock(mutex_);
                if (times_ > 1) continue;
                runs_ = false;
                return;
            }
            if (at % kFindsAgain == 0) others.Find();
            const auto begun = Clock::now();
            others.Sleep(kWorks);
            const auto stopped = Clock::now();
            owed += Seconds(stopped - begun).count() * (times - 1);
            others.Stop();
            // A processor that sleeps meanwhile is much slower at first.
            while (Seconds(Clock::now() - stopped).count() < owed) Awake();
            others.Go();
            owed = std::clamp(owed - Seconds(Clock::now() - stopped).count(), -kMostOwed, kMostOwed);
        }
    }

    std::mutex mutex_;
    std::atomic<double> times_{1};
    std::atomic<bool> runs_{false};
};
inline Processor& processor = *new Processor;

/// What Renium asks of a process, and the answer.
enum class Ask : std::uint32_t { Limit, Own, Tell, Slow, Count };
inline bool Do(Ask ask, std::uint16_t port, double value, std::uint64_t (&answer)[2]) {
    switch (ask) {
        case Ask::Limit: lines.Limit(port, value); return true;
        case Ask::Own: answer[0] = lines.Own(); return true;
        case Ask::Slow: processor.Slow(value); return true;
        case Ask::Tell: {
            const auto told = lines.Tell(port);
            answer[0] = told.carried;
            answer[1] = std::uint64_t{told.waitingMs} << 32 | told.lost;
            return true;
        }
        default: return false;
    }
}
}
