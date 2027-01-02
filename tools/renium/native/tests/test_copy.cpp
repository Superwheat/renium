// A test waits for Renium only where that left a folder for it.
#include "../renium_test_copy.h"

#include <cstdio>
#include <cstdlib>
#ifdef _M_X64
#define STUDIO __declspec(noinline)
static bool holdsForeground() { return false; }
#elif defined(__arm64__)
#define STUDIO __attribute__((optnone, noinline))
#endif
#ifdef __APPLE__
extern "C" bool ReniumStudioIsActive() { return false; }
#endif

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

// Windows can go on holding a file for a moment once it has its new name.
static void renameSlowly(const fs::path& from, const fs::path& to)
{
#ifdef _WIN32
    constexpr DWORD kAll = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    const HANDLE held = CreateFileW(from.c_str(), DELETE, kAll, nullptr, OPEN_EXISTING, 0, nullptr);
#endif
    fs::rename(from, to);
    std::this_thread::sleep_for(50ms);
#ifdef _WIN32
    CloseHandle(held);
#endif
}

static std::chrono::duration<double> started(const char* task)
{
    const auto began = std::chrono::steady_clock::now();
    renium_test_copy::start({"Studio", "-task", task, "-parentPid", "7"});
    return std::chrono::steady_clock::now() - began;
}

#ifdef STUDIO
// Plays Studio, which writes a place into a text for an ordinary Play.
static STUDIO void* studioWrites(std::string* copy, const std::string* place, int flags, void* a, void* b, void* c, void* d)
{
    *copy = flags == 0x240 && !a && !b && !c && d == copy ? *place : "an argument is lost";
    return copy;
}

static STUDIO std::string studioPlays(const std::string& place)
{
    std::string copy;
    if (studioWrites(&copy, &place, 0x240, nullptr, nullptr, nullptr, &copy) != &copy)
        copy = "the answer is lost";
    // Studio frees it and goes on to write into it as its own.
    copy += "!";
    return copy;
}

static bool leavePlace()
{
    const auto to = reinterpret_cast<std::uintptr_t>(studioWrites), from = reinterpret_cast<std::uintptr_t>(studioPlays);
#ifdef _WIN32
    const auto* image = reinterpret_cast<const BYTE*>(GetModuleHandleW(nullptr));
    const auto start = reinterpret_cast<std::uintptr_t>(image);
    const auto file = renium_panels::placesFile(image);
    const auto isCall = [&](std::uintptr_t at) {
        return renium_panels::isAsKnown(
            image, {"copy", static_cast<std::uint32_t>(at - start), static_cast<std::uint32_t>(to - start)});
    };
    constexpr int kStep = 1;
#else
    const auto studio = renium_panels::program(0);
    const auto start = studio.start;
    const auto file = renium_panels::placesFile(studio);
    const auto isCall = [&](std::uintptr_t at) { return renium_panels::isAsKnown(studio, {"copy", at, to}); };
    constexpr int kStep = 4;
#endif
    for (auto at = from; at < from + 0x400; at += kStep)
        if (isCall(at))
            return static_cast<bool>(std::ofstream(file) << "copy " << std::hex << at - start << ' ' << to - start << '\n');
    return false;
}
#endif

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
        // It cannot be read either until the rename that put it there is through.
        std::string named;
        while (!std::getline(std::ifstream(folder / "place", std::ios::binary), named))
            std::this_thread::sleep_for(1ms);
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
#ifdef STUDIO
    const std::string scripts(100'000, 's'), tried(300'000, 't');
    const auto own = renium_test_copy::folderOf(std::to_string(renium_players::self()));
    check(!renium_test_copy::install() && studioPlays(scripts) == scripts + "!", "a call was changed without a file");
    check(leavePlace() && renium_test_copy::install(), "the call of the file was not found");
    check(studioPlays(scripts) == scripts + "!", "a Play without a folder keeps its scripts");
    for (const auto& ready : {std::string("short"), scripts, tried})
    {
        fs::create_directories(own);
        std::thread puts([&] {
            while (!fs::exists(own / "place.rbxl"))
                std::this_thread::sleep_for(1ms);
            fs::rename(own / "place.rbxl", own / "taken.rbxl");
            std::string text;
            while (!(std::ifstream(own / "taken.rbxl", std::ios::binary) >> text))
                std::this_thread::sleep_for(1ms);
            check(text == scripts, "Renium gets the copy as Studio wrote it");
            std::ofstream(own / "taken.rbxl", std::ios::binary | std::ios::trunc) << ready;
            renameSlowly(own / "taken.rbxl", own / "ready.rbxl");
        });
        check(studioPlays(scripts) == ready + "!" && !fs::exists(own), "an ordinary Play gets its copy back changed");
        puts.join();
    }
    fs::create_directories(own);
    std::thread stops([&] {
        while (!fs::exists(own / "place.rbxl"))
            std::this_thread::sleep_for(1ms);
        std::this_thread::sleep_for(50ms);
        std::error_code error;
        while (fs::exists(own, error))
            fs::remove_all(own, error);
    });
    check(studioPlays(scripts) == scripts + "!", "an ordinary Play goes on where Renium cannot change its copy");
    stops.join();
#endif
    std::error_code error;
    fs::remove_all(root, error);
    return failed;
}
