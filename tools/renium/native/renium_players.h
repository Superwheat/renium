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
// Studio gives up after a few seconds on the answer to a message, so a player
// asks the server for the arguments of the test only once that has them itself.
// It listens before its game has the scripts Roblox gives every player, and one
// that it lets in until then never gets them. It reads them all in one go, and
// lets nobody in meanwhile. So a player gets ready to join while the server
// opens its place, and joins as soon as the server reads the first of them, or
// at the latest once the server launches the first player.
// Their arguments are those of the last player a Studio launched by itself,
// remembered with what the Player Emulator was set to. One that would have got
// others now is not handed over but ended, and Studio launches its own. So the
// first early players with new arguments join only at that launch.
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
// A script started the test. Players say so where their server does.
constexpr const char *kOfScript = "-studiotestservicemode";
// The folder of Studio with those scripts.
constexpr std::string_view kScripts = "/scripts/PlayerScripts/";

enum Stage : char { kStarted, kAnswers, kJoins, kLaunched };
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
// They begin with the Studio they are from: its program, when that was written,
// and what its Player Emulator was set to. An empty line stands before them
// until a player started with them was handed over, and they count as such
// where it cannot be told what the Player Emulator is set to. If the first one
// cannot be, only the Studio is left, and it starts none early any more.
static std::filesystem::path file();
// The folders where Studio saves the place for the server of a test right
// before it, numbered where another test has it open.
static std::vector<std::filesystem::path> places();
static std::string program, studio;
static Arguments last;
static bool proven = false;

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

static void follow(Arguments& player, const Arguments& server, const char* flag)
{
    if (std::find(server.begin(), server.end(), flag) == server.end())
        std::erase(player, flag);
    else if (std::find(player.begin(), player.end(), flag) == player.end())
        player.emplace_back(flag);
}

// The place that a Studio saved last for a test, or none if that is long ago.
static std::filesystem::path written()
{
    std::error_code error;
    std::filesystem::path place;
    auto newest = std::filesystem::file_time_type::clock::now() - std::chrono::minutes(1);
    for (const auto& folder : places())
        for (const auto& entry : std::filesystem::directory_iterator(folder, error))
        {
            const auto name = entry.path().filename().u8string();
            if (!name.starts_with(u8"server") || !name.ends_with(u8".rbxl") || name.find_first_not_of(u8"0123456789", 6) != name.size() - 5)
                continue;
            if (const auto written = entry.last_write_time(error); !error && written > newest)
            {
                place = entry.path();
                newest = written;
            }
        }
    return place;
}

// What the players of this test emulate, or nothing if that cannot be told.
// Studio saves the values of that service one after another, each in a part of
// its own, and packing leaves the short ones as they are. Its ids are others in
// every place, or packed with the number the service has there, and nobody tells
// the players.
static std::string emulated()
{
    constexpr std::string_view service = "PlayerEmulatorService", id = "Id\x1f";
    constexpr uint32_t head = 32, longest = 4096, name = 8;
    const auto place = written();
    if (place.empty())
        return "";
    std::ifstream file(place, std::ios::binary);
    struct
    {
        char kind[4];
        uint32_t packed, size, unused;
    } part;
    std::string own, values, between;
    for (file.seekg(head); file.read(reinterpret_cast<char*>(&part), sizeof(part));)
    {
        const uint32_t length = part.packed ? part.packed : part.size;
        if (length > longest)
        {
            file.seekg(length, std::ios::cur);
            continue;
        }
        std::string text(length, '\0');
        file.read(text.data(), length);
        text.erase(0, length > part.size ? length - part.size : 0);
        if (text.find(id) != text.npos)
            continue;
        const std::string_view kind(part.kind, sizeof(part.kind));
        if (kind == "INST" && text.size() > name && std::string_view(text).substr(name).starts_with(service))
            own = text.substr(0, sizeof(uint32_t));
        else if (kind == "PROP" && !own.empty() && text.starts_with(own))
            values += std::exchange(between, "") + text.substr(own.size());
        else if (!values.empty())
            between += text;
    }
    return std::to_string(std::hash<std::string>{}(values));
}

static void remember(const Arguments& player, bool proves = false)
{
    std::error_code error;
    std::filesystem::create_directories(file().parent_path(), error);
    auto next = file();
    next += std::to_string(self());
    {
        std::ofstream text(next, std::ios::binary);
        text << (proves ? "" : "\n") << studio << '\n';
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
    studio = program + ' ' + std::to_string(std::chrono::duration_cast<std::chrono::seconds>(written).count()) + ' ' + emulated();
    std::ifstream text(file(), std::ios::binary);
    for (std::string line; std::getline(text, line);)
        last.push_back(line);
    proven = !last.empty() && !last[0].empty();
    if (!last.empty() && !proven)
        last.erase(last.begin());
    if (last.empty() || last[0] != studio)
        last.clear();
    proven = proven && !studio.ends_with(' ');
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
    await(kAnswers);
    asked = true;
}

// After Studio looked whether a message is there as a whole. The first one
// after a question is its answer, which Studio takes in before anything else.
static void onRead(bool whole)
{
    if (!whole || !std::exchange(asked, false))
        return;
    answered = true;
    reach(kAnswers);
}

// A player opens such a socket to join once it has its arguments, and others
// long before.
static void onSocket(int family, int kind)
{
    if (answered && family == AF_INET && kind == SOCK_DGRAM)
        await(kJoins);
}

// Before the server opens a file, on any thread.
template <class Letter>
static void onFile(const Letter* path)
{
    static std::atomic<bool> reads = false;
    if (!listens || !proven || reads)
        return;
    const std::basic_string_view<Letter> text(path);
    const auto same = [](Letter letter, char wanted) { return letter == Letter(wanted) || (wanted == '/' && letter == '\\'); };
    if (std::search(text.begin(), text.end(), kScripts.begin(), kScripts.end(), same) != text.end() && !reads.exchange(true))
        reach(kJoins);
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
                listens = answered.load();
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
        follow(player, server, kOfScript);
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
// reports the session id of its server, which that learns late, and its order
// of the arguments is another one on every system.
static bool same(const Arguments& player, Arguments asked)
{
    set(asked, kSession, value(player, kSession));
    const bool same = std::is_permutation(asked.begin() + 1, asked.end(), player.begin() + 1, player.end());
    if (!same)
        remember(proven ? asked : Arguments{program}, !proven);
    else if (!proven)
        remember(last, true);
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
    // was not seen to get so far.
    reach(kAnswers);
    reach(kJoins);
    return stands;
}
}
