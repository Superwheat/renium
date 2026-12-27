#pragma once

#include <algorithm>
#include <atomic>
#include <chrono>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#ifdef _WIN32
#include <process.h>
#pragma comment(lib, "ws2_32.lib")
#else
#include <arpa/inet.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

// Studio's test server launches its players one after the other once it is
// fully open, and each of them takes about as long to start as the server did.
// While Renium starts a test they start together with the server, on ports it
// is given beforehand, and it gets each of them when it comes to launch it.
// Studio gives up after a few seconds on the answer to a message, while the
// server may take longer to open its place. So a player asks it for the
// arguments of the test only once it listens. It does that before its game runs
// and has the scripts Roblox gives every player, and one that joins until then
// never gets them. So a player joins once the server launches the first one,
// before which no player of Studio's own can come either. Until that launch it
// has time for all of its own start.
// Their arguments are those of the last player a Studio launched by itself. One
// that would have got others now, as after a change in the Player Emulator, is
// not handed over but ended, and Studio launches its own.
namespace renium_players
{
using Arguments = std::vector<std::string>;
#ifdef _WIN32
using Socket = SOCKET;
using Length = int;
static int drop(Socket socket) { return closesocket(socket); }
static int self() { return _getpid(); }
#else
using Socket = int;
using Length = socklen_t;
static int drop(Socket socket) { return close(socket); }
static int self() { return getpid(); }
#endif

constexpr const char *kInstance = "-instanceId", *kSession = "-parentSessionGuid";

enum Stage : char { kStarted, kListens, kLaunches, kLaunched };
// Tells the early players of this server how far it is.
static void reach(Stage stage);
// Waits in an early player until its server is that far.
static void await(Stage stage);

struct Port
{
    Socket held;
    unsigned short number;
};

// In the order in which the server opens them.
static Port ports[2]{};
static std::atomic<unsigned> opened = 0;
static decltype(&::bind) realBind = ::bind;

// Whether this server was seen to get its arguments, and then to listen. One
// that was not, as in a Studio that does either in another way, remembers no
// arguments, so that no player ever starts early with it.
static std::atomic<bool> answered = false, listens = false;

// The file with the arguments of that player, a line each, and what it held.
// They begin with the Studio they are from: its program, and when that was
// written. An empty line stands before them when the player started with the
// ones before could not be handed over. After two such in a row only the
// Studio is left, and it starts none early any more.
static std::filesystem::path file();
static std::string program, studio;
static Arguments last;
static bool changed = false;

static std::string value(const Arguments& arguments, std::string_view name)
{
    const auto at = std::find(arguments.begin(), arguments.end(), name);
    return at == arguments.end() || at + 1 == arguments.end() ? "" : at[1];
}

static void set(Arguments& arguments, std::string_view name, std::string value)
{
    const auto at = std::find(arguments.begin(), arguments.end(), name);
    if (at != arguments.end() && at + 1 != arguments.end())
        at[1] = std::move(value);
}

static void remember(const Arguments& player, bool changes = false)
{
    std::error_code error;
    std::filesystem::create_directories(file().parent_path(), error);
    auto next = file();
    next += std::to_string(self());
    {
        std::ofstream text(next, std::ios::binary);
        text << (changes ? "\n" : "") << studio << '\n';
        for (size_t at = 1; at < player.size(); ++at)
            text << player[at] << '\n';
    }
    std::filesystem::rename(next, file(), error);
}

// Whether this Studio may start players early, or learn how.
static bool recall()
{
    std::error_code error;
    const auto written = std::filesystem::last_write_time(reinterpret_cast<const char8_t*>(program.c_str()), error).time_since_epoch();
    studio = program + ' ' + std::to_string(std::chrono::duration_cast<std::chrono::seconds>(written).count());
    std::ifstream text(file(), std::ios::binary);
    for (std::string line; std::getline(text, line);)
        last.push_back(line);
    changed = !last.empty() && last[0].empty();
    if (changed)
        last.erase(last.begin());
    if (last.empty() || last[0] != studio)
    {
        last.clear();
        changed = false;
    }
    return last.size() != 1;
}

// The process that started this one, which a server and a player ask for the
// arguments of the test.
static std::string parent;
static thread_local bool asked = false;

// Before a message to the Studio process that a QString names.
static void onMessage(const void* name)
{
    struct Text
    {
        int references, size;
        unsigned capacity;
        ptrdiff_t offset;
    };
    const auto* text = *static_cast<const Text* const*>(name);
    const auto* letters = reinterpret_cast<const char16_t*>(reinterpret_cast<const char*>(text) + text->offset);
    if (!std::string(letters, letters + text->size).ends_with("-" + parent))
        return;
    await(kListens);
    asked = true;
}

// After Studio looked whether a message is there as a whole. The first one
// after a question is its answer, which Studio takes in before anything else.
static void onRead(bool whole)
{
    if (whole && std::exchange(asked, false))
        answered = true;
}

// A player opens such a socket to join once it has its arguments, and others
// long before.
static void onSocket(int family, int kind)
{
    if (answered && family == AF_INET && kind == SOCK_DGRAM)
        await(kLaunches);
}

static bool hold(Port& port)
{
    sockaddr_in address{};
    address.sin_family = AF_INET;
    Length size = sizeof(address);
    port.held = socket(AF_INET, SOCK_DGRAM, 0);
    if (realBind(port.held, reinterpret_cast<sockaddr*>(&address), size)
        || getsockname(port.held, reinterpret_cast<sockaddr*>(&address), &size))
        return false;
    port.number = ntohs(address.sin_port);
    return true;
}

static int bindTo(Socket socket, const sockaddr* address, Length size)
{
    sockaddr_in chosen{};
    int kind = 0;
    Length length = sizeof(kind);
    if (size == sizeof(chosen))
        chosen = *reinterpret_cast<const sockaddr_in*>(address);
    if (chosen.sin_family == AF_INET && !chosen.sin_port && !chosen.sin_addr.s_addr && ports[1].number
        && !getsockopt(socket, SOL_SOCKET, SO_TYPE, reinterpret_cast<char*>(&kind), &length) && kind == SOCK_DGRAM)
        if (const auto at = opened++; at < std::size(ports))
        {
            drop(ports[at].held);
            chosen.sin_port = htons(ports[at].number);
            const int failed = realBind(socket, reinterpret_cast<sockaddr*>(&chosen), size) && realBind(socket, address, size);
            if (at + 1 == std::size(ports))
            {
                listens = answered.load();
                reach(kListens);
            }
            return failed;
        }
    return realBind(socket, address, size);
}

// The arguments of all players that can start together with this server.
static std::vector<Arguments> early(const Arguments& server)
{
    std::vector<Arguments> players;
    if (!hold(ports[0]) || !hold(ports[1]) || last.empty())
        return players;
    const int count = std::atoi(value(server, "-numTestServerPlayersUponStartup").c_str());
    for (int number = 0; number < count; ++number)
    {
        Arguments player = last;
        for (size_t name = 1; name + 1 < player.size(); ++name)
            if (const auto own = value(server, player[name]); !own.empty() && player[name + 1][0] != '-')
                player[name + 1] = own;
        player[0] = program;
        set(player, "-task", "StartClient");
        set(player, "-port", std::to_string(ports[0].number));
        set(player, "-rbxTransportPort", std::to_string(ports[1].number));
        set(player, "-parentPid", std::to_string(self()));
        set(player, kInstance, "StudioPlayer_" + std::to_string(number));
        players.push_back(std::move(player));
    }
    return players;
}

// Whether that player runs just as the one Studio launches would. Studio only
// reports the session id of its server, which that learns late.
static bool same(const Arguments& player, Arguments asked)
{
    set(asked, kSession, value(player, kSession));
    const bool same = std::equal(asked.begin() + 1, asked.end(), player.begin() + 1, player.end());
    if (!same)
        remember(changed ? Arguments{program} : asked, !changed);
    else if (changed)
        remember(last);
    return same;
}

// The early player that Studio launches with `asked`, taken out of `players`.
// Where Studio would launch another one now, all of them end before any joins.
template <class Player>
static bool take(std::vector<Player>& players, const Arguments& asked, Player& found)
{
    if (value(asked, "-task") != "StartClient")
        return false;
    if (last.empty() && listens)
        remember(asked);
    const auto at = std::find_if(players.begin(), players.end(), [&](const Player& player) {
        return value(player.arguments, kInstance) == value(asked, kInstance);
    });
    const bool stands = at != players.end() && same(at->arguments, asked);
    if (stands)
    {
        found = std::move(*at);
        players.erase(at);
    }
    else if (at != players.end())
    {
        for (const auto& player : players)
            stop(player);
        players.clear();
    }
    // Players that Studio launches by itself wait too, also for a server that
    // was not seen to listen.
    reach(kListens);
    reach(kLaunches);
    return stands;
}
}
