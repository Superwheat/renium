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
/// Whether this process itself is at that end: Studio on Windows wakes its own
/// threads by such packets, which no line carries.
bool IsOwn(std::uint16_t port);

struct Told {
    std::uint64_t carried = 0;
    std::uint32_t lost = 0, waitingMs = 0, ageMs = 0;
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

inline void SlowDown(double times);

class Lines {
public:
    /// `rate` in bytes a second, 0 for as much as there is. Port 0 stands for
    /// every other end without a line of its own.
    void Limit(std::uint16_t port, double rate) {
        const std::lock_guard lock(mutex_);
        inside_.clear();
        rates_[port] = rate;
        if (rate <= 0) lines_.erase(port);
        limits_ = std::ranges::any_of(rates_, [](const auto& rate) { return rate.second > 0; });
        Watch();
    }

    /// Called for all that Studio sends. True: it is on its way.
    template <typename Copy>
    bool Takes(Socket socket, const sockaddr* to, Length size, Copy copy) {
        if (!watches_.load(std::memory_order_relaxed)) return false;
        const auto port = PeerOf(socket, to);
        if (!port) return false;
        std::unique_lock lock(mutex_);
        const auto [inside, isNew] = inside_.try_emplace(port);
        if (isNew) inside->second = IsOwn(port);
        if (inside->second) return false;
        if (asks_ || slower_ > 1) Note(socket);
        const auto own = rates_.find(port);
        const double rate = own != rates_.end() ? own->second : rates_[0];
        if (rate <= 0) return false;
        Packet packet{{}, socket, {}, to ? size : 0, {}};
        if (to) std::memcpy(&packet.to, to, std::min<std::size_t>(size, sizeof(packet.to)));
        copy(packet.data);
        auto& line = lines_[port];
        const auto now = Clock::now();
        if (line.seconds.empty()) line.began = now;
        const auto begins = std::max(line.free, now);
        if (Seconds(begins - now).count() > std::max(kLongestWait, kLeastRoom / rate)) {
            ++line.told.lost;
            return true;
        }
        const auto length = static_cast<double>(packet.data.size()) + kAround;
        line.free = packet.due = begins + std::chrono::duration_cast<Clock::duration>(Seconds(length / rate));
        line.told.carried += static_cast<std::uint64_t>(length);
        const auto second = static_cast<std::size_t>(Seconds(packet.due - line.began).count());
        if (second >= line.seconds.size()) line.seconds.resize(second + 1);
        line.seconds[second] += static_cast<std::uint32_t>(length);
        packets_.push(std::move(packet));
        if (!std::exchange(runs_, true)) std::thread([this] { Run(); }).detach();
        lock.unlock();
        changed_.notify_one();
        return true;
    }

    /// The port this process sends from, and 0 if it sends nothing for a while.
    std::uint16_t Own() {
        std::unique_lock lock(mutex_);
        inside_.clear();
        asks_ = watches_ = true;
        noted_.wait_for(lock, std::chrono::seconds(2), [this] { return !asks_; });
        asks_ = false;
        Watch();
        return own_;
    }

    /// Has the process work so many times slower from the next packet on, which
    /// is the first one of a player that is not in its game yet.
    void SlowFromNext(double times) {
        const std::lock_guard lock(mutex_);
        if (times > 1) inside_.clear();
        slower_ = times;
        Watch();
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
            told.ageMs = std::max(told.ageMs, static_cast<std::uint32_t>(Seconds(Clock::now() - line.began).count() * 1000));
        }
        return told;
    }

    /// The KB that arrived at `port` in the second `at` since its first packet.
    std::uint16_t Second(std::uint16_t port, std::size_t at) {
        const std::lock_guard lock(mutex_);
        const auto line = lines_.find(port);
        if (line == lines_.end() || at >= line->second.seconds.size()) return 0;
        return static_cast<std::uint16_t>(std::min<std::uint32_t>((line->second.seconds[at] + 500) / 1000, UINT16_MAX));
    }

private:
    struct Line {
        Clock::time_point free{}, began{};
        Told told;
        std::vector<std::uint32_t> seconds;
    };

    void Watch() { watches_ = limits_ || asks_ || slower_ > 1; }

    void Note(Socket socket) {
        if (slower_ > 1) SlowDown(std::exchange(slower_, 1));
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
    double slower_ = 1;
    std::uint16_t own_ = 0;
    std::map<std::uint16_t, bool> inside_;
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
/// memory nor writes anything. Each turn begins with another thread: the first
/// ones run longer, as it takes a while to come to the last.
struct Others {
    void Find();
    void Stop(std::size_t turn);
    void Go(std::size_t turn);
    static std::size_t First(std::size_t turn, std::size_t count) { return count ? turn * 7919 % count : 0; }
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
        if (times > 1 && !runs_.exchange(true)) {
            std::thread([this] { Gauge(); }).detach();
            std::thread([this] { Run(); }).detach();
        }
    }
    double Times() const { return std::max(1.0, times_.load()); }

private:
    static constexpr double kWorks = 0.0015, kLongest = 0.006, kAtOnce = 0.0002, kMostOwed = 0.1;
    static constexpr std::size_t kFindsAgain = 40;

    /// Stops and goes on like every other thread, and counts how long it really
    /// ran: stopping many takes a while, and none runs at once when it may. It
    /// works only while the thread of `Run` does not, so both need one processor.
    void Gauge() {
#ifdef __APPLE__
        // As the threads that draw and run scripts: one that waits longer for a
        // processor than they do counts too little of their time.
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
#endif
        auto last = Clock::now();
        for (int turn = turns_; runs_; Awake()) {
            const int now = turns_;
            const auto at = Clock::now();
            const double ran = Seconds(at - last).count();
            if (now == turn && turns_ == now && ran < kAtOnce) worked_ = worked_ + ran;
            turn = now;
            last = at;
        }
        gauges_ = false;
    }

    void Run() {
        Others others;
        double owed = 0, worked = worked_, works = kWorks;
        auto last = Clock::now();
        gauges_ = true;
        for (std::size_t at = 0;; ++at) {
            const double times = times_;
            if (times <= 1) {
                const std::lock_guard lock(mutex_);
                if (times_ > 1) continue;
                runs_ = false;
                while (gauges_) std::this_thread::yield();
                return;
            }
            if (at % kFindsAgain == 0) others.Find();
            others.Sleep(works);
            const double could = Seconds(Clock::now() - last).count();
            ++turns_;
            others.Stop(at);
            // Where they are slow to go on, that is a smaller part of a longer turn.
            works = std::clamp(works * (worked_ - worked < 0.8 * could ? 1.2 : 0.95), kWorks, kLongest);
            // A processor that sleeps meanwhile is much slower at first.
            for (;; Awake()) {
                const auto now = Clock::now();
                const double ran = worked_;
                owed += (ran - worked) * times - Seconds(now - last).count();
                worked = ran;
                last = now;
                if (owed <= 0) break;
            }
            owed = std::max(owed, -kMostOwed);
            ++turns_;
            others.Go(at);
        }
    }

    std::mutex mutex_;
    std::atomic<double> times_{1}, worked_{0};
    std::atomic<int> turns_{0};
    std::atomic<bool> runs_{false}, gauges_{false};
};
inline Processor& processor = *new Processor;
inline void SlowDown(double times) { processor.Slow(times); }

/// What Renium asks of a process, and the answer.
enum class Ask : std::uint32_t { Limit, Own, Tell, Slow, Seconds, Count };
inline bool Do(Ask ask, std::uint16_t port, double value, std::uint64_t (&answer)[2]) {
    switch (ask) {
        case Ask::Limit: lines.Limit(port, value); return true;
        case Ask::Own: answer[0] = lines.Own(); return true;
        // With a port, only from the first packet on.
        case Ask::Slow:
            lines.SlowFromNext(port ? value : 1);
            if (!port) processor.Slow(value);
            return true;
        case Ask::Tell: {
            const auto told = lines.Tell(port);
            answer[0] = std::uint64_t{told.ageMs} << 32 | static_cast<std::uint32_t>(told.carried / 1000);
            answer[1] = std::uint64_t{told.waitingMs} << 32 | told.lost;
            return true;
        }
        // Eight seconds from the one in `value` on, the first one lowest.
        case Ask::Seconds:
            answer[0] = answer[1] = 0;
            for (std::size_t at = 0; at < 8; ++at)
                answer[at / 4] |= std::uint64_t{lines.Second(port, static_cast<std::size_t>(value) + at)} << at % 4 * 16;
            return true;
        default: return false;
    }
}
}
