// The server of a test waits for Renium only where that left a folder for it.
#include "../renium_test_copy.h"

#include <cstdio>
#include <cstdlib>

namespace fs = std::filesystem;
using namespace std::chrono_literals;

static void home(const fs::path& folder)
{
#ifdef _WIN32
    SetEnvironmentVariableW(L"LOCALAPPDATA", folder.c_str());
    SetEnvironmentVariableW(L"USERPROFILE", folder.c_str());
#else
    setenv("HOME", folder.c_str(), 1);
#endif
}

static std::chrono::duration<double> started(const char* task)
{
    const auto began = std::chrono::steady_clock::now();
    renium_test_copy::start({"Studio", "-task", task, "-parentPid", "7"});
    return std::chrono::steady_clock::now() - began;
}

int main()
{
    const auto root = fs::temp_directory_path() / ("renium-test-copy-" + std::to_string(renium_players::self()));
    home(root);
    const auto place = renium_players::places()[0] / "server.rbxl";
    const auto folder = renium_players::file().parent_path() / "test-copy-7";
    fs::create_directories(place.parent_path());
    fs::create_directories(folder.parent_path());
    std::ofstream(place) << "copy";
    int failed = 0;
    const auto check = [&](bool holds, const char* what) {
        if (!holds)
            std::printf("failed: %s\n", what), ++failed;
    };
    check(started("StartServer") < 1s, "nothing is waited for without a folder");
    fs::create_directories(folder);
    check(started("StartClient") < 1s && fs::is_empty(folder), "a player does not wait");
    std::thread renium([&] {
        while (!fs::exists(folder / "place"))
            std::this_thread::sleep_for(1ms);
        std::string named;
        std::getline(std::ifstream(folder / "place", std::ios::binary), named);
        check(fs::path(std::u8string(named.begin(), named.end())) == place, "the server names its copy");
        fs::rename(folder / "place", folder / "taken");
        std::this_thread::sleep_for(300ms);
        std::ofstream(place) << "tried";
        fs::remove_all(folder);
    });
    const auto took = started("StartServer");
    renium.join();
    std::string text;
    std::ifstream(place) >> text;
    check(took >= 300ms && took < 4s && text == "tried", "the server waits until its copy is ready");
    fs::create_directories(folder);
    const auto alone = started("StartServer");
    check(alone >= 4s && alone < 10s && !fs::exists(folder), "a folder nobody serves holds one server up for seconds");
    std::error_code error;
    fs::remove_all(root, error);
    return failed;
}
