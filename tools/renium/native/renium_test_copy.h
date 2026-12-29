#pragma once

#ifdef _WIN32
#include "renium_players_windows.h"
#else
#include "renium_players_macos.h"
#endif
#include <thread>

// The server of a test opens a copy that Studio wrote of the place. Where the
// test is to try other scripts, Renium left a folder for the Studio that starts
// it, and puts them into the copy before the server opens it. It takes the
// folder away once it has, or cannot.
namespace renium_test_copy
{
static void start(const renium_players::Arguments& server)
{
    using namespace std::chrono_literals;
    const auto folder = renium_players::file().parent_path() / ("test-copy-" + renium_players::value(server, "-parentPid"));
    std::error_code error;
    if (renium_players::value(server, "-task") != "StartServer" || !std::filesystem::exists(folder, error))
        return;
    const auto place = renium_players::written().u8string();
    std::ofstream(folder / "part", std::ios::binary).write(reinterpret_cast<const char*>(place.data()), static_cast<std::streamsize>(place.size()));
    std::filesystem::rename(folder / "part", folder / "place", error);
    // Nobody takes that where the Renium that left the folder is gone.
    const auto began = std::chrono::steady_clock::now();
    while (std::filesystem::exists(folder, error)
        && std::chrono::steady_clock::now() - began < (std::filesystem::exists(folder / "taken", error) ? 120s : 5s))
        std::this_thread::sleep_for(2ms);
    // The next server need not wait for nobody again.
    std::filesystem::remove_all(folder, error);
}
}
