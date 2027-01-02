// Two ends of a line in one process, and a thread that works beside the one
// that slows it.
#ifdef _WIN32
#include "../renium_weak_windows.cpp"
#else
#include <arpa/inet.h>
#include <signal.h>
#include <sys/wait.h>
#include "../renium_weak_macos.cpp"
#endif
#include <cstdio>
#include <cstdlib>

#define CHECK(cond)                                                              \
    do {                                                                         \
        if (!(cond)) {                                                           \
            std::fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__,        \
                         __LINE__, #cond);                                       \
            std::exit(1);                                                        \
        }                                                                        \
    } while (0)
// What depends on the clock fails while another program holds this one up.
#define IN_TIME(cond)                                                            \
    do {                                                                         \
        if (!(cond)) {                                                           \
            std::fprintf(stderr, "not in time at line %d: %s\n", __LINE__, #cond); \
            return false;                                                        \
        }                                                                        \
    } while (0)

namespace {
// So each part has five tries, and what it left behind ends before the next.
void Try(bool (*part)()) {
    for (int left = 5; !part();) {
        CHECK(--left);
        std::this_thread::sleep_for(std::chrono::milliseconds(300));
    }
}

struct End {
    Socket socket = ::socket(AF_INET, SOCK_DGRAM, 0);
    sockaddr_in address{};
    End() {
        address.sin_family = AF_INET;
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        Length size = sizeof(address);
        CHECK(!bind(socket, reinterpret_cast<const sockaddr*>(&address), size));
        CHECK(!getsockname(socket, reinterpret_cast<sockaddr*>(&address), &size));
        const int room = 1 << 20;
        setsockopt(socket, SOL_SOCKET, SO_RCVBUF, reinterpret_cast<const char*>(&room), sizeof(room));
    }
    std::uint16_t port() const { return ntohs(address.sin_port); }
    void send(const End& to, int number) const {
        char data[1000]{static_cast<char>(number)};
        CHECK(sendto(socket, data, sizeof(data), 0, reinterpret_cast<const sockaddr*>(&to.address), sizeof(to.address)) == sizeof(data));
    }
    // The numbers of the packets that arrive until none does for `seconds`.
    std::vector<int> receive(double seconds) const {
        std::vector<int> numbers;
        for (char data[1500];;) {
            fd_set ready;
            FD_ZERO(&ready);
            FD_SET(socket, &ready);
            timeval wait{0, static_cast<int>(seconds * 1e6)};
            if (select(static_cast<int>(socket) + 1, &ready, nullptr, nullptr, &wait) <= 0) return numbers;
            CHECK(recvfrom(socket, data, sizeof(data), 0, nullptr, nullptr) == 1000);
            numbers.push_back(data[0]);
        }
    }
};

std::uint64_t answer[2];
#ifdef _WIN32
void Asks(Ask ask, std::uint16_t port, double value) {
    Parameters parameters{sizeof(Parameters), static_cast<std::uint32_t>(ask), port, 0, value, {}};
    ReniumWeak(&parameters);
    CHECK(parameters.status == 1);
    std::copy(std::begin(parameters.answer), std::end(parameters.answer), answer);
}
#else
void Asks(Ask ask, std::uint16_t port, double value) { CHECK(!ReniumWeak(static_cast<unsigned>(ask), port, value, answer)); }
#endif

bool CarriesOnlySoMuch() {
    const End server, slow, other;
    constexpr double kRate = 50 * 1028;
    Asks(Ask::Limit, 0, 0);
    Asks(Ask::Limit, slow.port(), kRate);
    const auto begun = Clock::now();
    for (int at = 0; at < 100; ++at) {
        server.send(slow, at);
        server.send(other, at);
    }
    IN_TIME(other.receive(0.05).size() == 100);
    IN_TIME(Seconds(Clock::now() - begun).count() < 0.25);
    const auto arrived = slow.receive(0.2);
    const double took = Seconds(Clock::now() - begun).count() - 0.2;
    // What it did not lose came in order, and as fast as the line is.
    CHECK(std::ranges::is_sorted(arrived));
    IN_TIME(arrived.size() > 10 && arrived.size() < 60);
    IN_TIME(took > static_cast<double>(arrived.size()) / 50 * 0.95 && took < static_cast<double>(arrived.size()) / 50 + 0.1);
    Asks(Ask::Tell, slow.port(), 0);
    const auto carried = static_cast<std::uint32_t>(answer[0]);
    IN_TIME(carried == arrived.size() * 1028 / 1000 && static_cast<std::uint32_t>(answer[1]) == 100 - arrived.size());
    IN_TIME(answer[0] >> 32 >= 200 && answer[0] >> 32 < 5000);
    Asks(Ask::Seconds, slow.port(), 0);
    IN_TIME(std::max(carried, static_cast<std::uint32_t>(answer[0] & 0xffff)) - std::min(carried, static_cast<std::uint32_t>(answer[0] & 0xffff)) <= 1);
    // One rule for everybody who has none of their own.
    Asks(Ask::Limit, 0, kRate);
    Asks(Ask::Limit, slow.port(), 0);
    for (int at = 0; at < 100; ++at) {
        server.send(slow, at);
        server.send(other, at);
    }
    IN_TIME(slow.receive(0.05).size() == 100);
    const auto held = other.receive(0.2).size();
    IN_TIME(held > 10 && held < 60);
    Asks(Ask::Limit, 0, 0);
    return true;
}

void KnowsItsOwnPort() {
    const End server, player;
    std::atomic<bool> asked{false};
    std::thread sends([&] {
        while (!asked) {
            player.send(server, 1);
            std::this_thread::sleep_for(std::chrono::milliseconds(5));
        }
    });
    Asks(Ask::Own, 0, 0);
    asked = true;
    sends.join();
    CHECK(answer[0] == player.port());
}

#ifdef _WIN32
// What a process sends to itself is not on the line, and not its player's port.
bool LeavesOwnPacketsAlone() {
    const End from, to;
    self = GetCurrentProcessId();
    Asks(Ask::Limit, 0, 1028);
    for (int at = 0; at < 50; ++at) from.send(to, at);
    const auto arrived = to.receive(0.05).size();
    Asks(Ask::Limit, 0, 0);
    self = 0;
    IN_TIME(arrived == 50);
    return true;
}
#endif

int longer = 1;
double Works() {
    double took = 0;
    std::thread([&] {
#ifndef _WIN32
        // As what draws and runs scripts in Studio, which comes before others.
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
#endif
        volatile double value = 1;
        const auto begun = Clock::now();
        for (int at = 0; at < 40'000'000 * longer; ++at) value = value * 1.0000001;
        took = Seconds(Clock::now() - begun).count();
    }).join();
    return took;
}

void WorksSlowerFromItsFirstPacket() {
    const End server, player;
    Asks(Ask::Slow, 1, 4);
    CHECK(processor.Times() == 1);
    player.send(server, 1);
    CHECK(processor.Times() == 4);
    Asks(Ask::Slow, 0, 1);
    player.send(server, 1);
    CHECK(processor.Times() == 1);
}

bool WorksSoMuchSlower() {
    const double alone = std::min(Works(), Works());
    Asks(Ask::Slow, 0, 4);
    const double slowed = Works() / alone;
    Asks(Ask::Slow, 0, 1);
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
    const double after = std::min(Works(), Works()) / alone;
    std::printf("%.2f times slower, then %.2f\n", slowed, after);
    IN_TIME(slowed > 3 && slowed < 8 && after < 1.5);
    return true;
}

#ifndef _WIN32
// Other Studios keep every processor busy with threads that come before most.
// A player has to stay as slow beside them.
bool StaysSlowOnABusyComputer(const char* self) {
    const auto busy = fork();
    CHECK(busy >= 0);
    if (!busy) {
        execl(self, self, "busy", nullptr);
        _exit(1);
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(300));
    // So long that the turns of the others even out.
    longer = 5;
    const bool slow = WorksSoMuchSlower();
    kill(busy, SIGKILL);
    waitpid(busy, nullptr, 0);
    return slow;
}

[[noreturn]] void KeepsBusy() {
    alarm(20);
    for (unsigned left = std::thread::hardware_concurrency(); left; --left)
        std::thread([] {
            pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
            for (;;) Awake();
        }).detach();
    for (;;) pause();
}
#endif
}

int main(int argc, char** argv) {
#ifndef _WIN32
    if (argc > 1) KeepsBusy();
#else
    (void)argc, (void)argv;
    WSADATA winsock;
    CHECK(WSAStartup(MAKEWORD(2, 2), &winsock) == 0);
    // The other tests keep every processor busy meanwhile.
    CHECK(SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS));
    Try(LeavesOwnPacketsAlone);
#endif
    Try(CarriesOnlySoMuch);
    KnowsItsOwnPort();
    WorksSlowerFromItsFirstPacket();
    Try(WorksSoMuchSlower);
#ifndef _WIN32
    static const char* self = argv[0];
    Try([] { return StaysSlowOnABusyComputer(self); });
#endif
}
