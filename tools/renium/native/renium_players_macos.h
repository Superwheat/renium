#pragma once

#include "renium_players.h"

#include <cerrno>
#include <csignal>
#include <cstdlib>
#include <fcntl.h>
#include <mutex>
#include <spawn.h>
#include <sys/wait.h>
#include <thread>

extern char** environ;

namespace renium_players
{
struct Player
{
    Arguments arguments;
    pid_t process;
    // Tells the player how far its server is. It ends when this closes before
    // Studio has launched it.
    int server;
};

constexpr const char* kServer = "RENIUM_EARLY_PLAYER";
static std::vector<Player> players;
// The server gets further on one thread and launches players on another.
static std::recursive_mutex playersTurn;
static std::atomic<char> reached = kLaunched;

static bool tell(const Player& player, Stage stage) { return write(player.server, &stage, 1) == 1; }

static void reach(Stage stage)
{
    const std::lock_guard turn(playersTurn);
    for (const auto& player : players)
        tell(player, stage);
}

static void await(Stage stage)
{
    for (char now = reached; now < stage; now = reached)
        reached.wait(now);
}

static void begin(Arguments arguments, const char* launcher)
{
    int ends[2];
    if (pipe(ends))
        return;
    std::vector<char*> texts;
    for (auto& argument : arguments)
        texts.push_back(argument.data());
    texts.push_back(nullptr);
    posix_spawnattr_t attributes;
    posix_spawn_file_actions_t files;
    posix_spawnattr_init(&attributes);
    posix_spawnattr_setflags(&attributes, POSIX_SPAWN_CLOEXEC_DEFAULT);
    posix_spawn_file_actions_init(&files);
    for (const int kept : {0, 1, 2, ends[0]})
        posix_spawn_file_actions_addinherit_np(&files, kept);
    fcntl(ends[1], F_SETFD, FD_CLOEXEC);
    fcntl(ends[1], F_SETNOSIGPIPE, 1);
    setenv(kServer, std::to_string(ends[0]).c_str(), 1);
    pid_t process = 0;
    const bool runs = !posix_spawn(&process, launcher, &files, &attributes, texts.data(), environ);
    unsetenv(kServer);
    posix_spawn_file_actions_destroy(&files);
    posix_spawnattr_destroy(&attributes);
    close(ends[0]);
    if (runs)
        players.push_back({std::move(arguments), process, ends[1]});
    else
        close(ends[1]);
}

static void stop(const Player& player)
{
    kill(player.process, SIGKILL);
    waitpid(player.process, nullptr, 0);
    close(player.server);
}

// In place of a launch by Studio.
static bool handOver(pid_t* process, char* const texts[])
{
    Arguments asked;
    for (; *texts; ++texts)
        asked.emplace_back(*texts);
    const std::lock_guard turn(playersTurn);
    Player player;
    if (!take(players, asked, player))
        return false;
    if (waitpid(player.process, nullptr, WNOHANG) || !tell(player, kLaunched))
    {
        stop(player);
        return false;
    }
    close(player.server);
    if (process)
        *process = player.process;
    return true;
}

// In a player that started early.
static void followServer()
{
    const char* text = getenv(kServer);
    if (!text)
        return;
    const int server = std::atoi(text);
    unsetenv(kServer);
    fcntl(server, F_SETFD, FD_CLOEXEC);
    reached = kStarted;
    std::thread([server] {
        while (reached != kLaunched)
        {
            char stage;
            const auto got = read(server, &stage, 1);
            if (got < 0 && errno == EINTR)
                continue;
            if (got != 1)
                _exit(0);
            reached = std::max<char>(reached, stage);
            reached.notify_all();
        }
        close(server);
    }).detach();
}

static std::filesystem::path file()
{
    const char* home = getenv("HOME");
    return std::filesystem::path(home ? home : "") / "Library/Application Support/Renium/test-player.txt";
}

static std::vector<std::filesystem::path> places()
{
    const char* home = getenv("HOME");
    return {std::filesystem::path(home ? home : "") / "Documents/Roblox"};
}

static void start(const Arguments& server, const char* engine, const char* launcher)
{
    followServer();
    parent = value(server, "-parentPid");
    program = engine;
    if (value(server, "-task") != "StartServer" || !getenv("RENIUM_BACKGROUND_LAUNCH") || !recall())
        return;
    for (auto& player : early(server))
        begin(std::move(player), launcher);
}
}
