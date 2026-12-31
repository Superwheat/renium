// Plays Studio, which notes that a player has a keyboard or a mouse and tells
// the game so, on a simulated phone and on a computer.
#include "../renium_player_input.h"

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <thread>
#ifdef _M_X64
#define STUDIO __declspec(noinline)
static bool holdsForeground() { return false; }
#elif defined(__arm64__)
#define STUDIO __attribute__((optnone, noinline))
#endif
#ifdef __APPLE__
extern "C" bool ReniumStudioIsActive() { return false; }
#endif

#ifdef STUDIO
namespace fs = std::filesystem;

struct Service
{
    char others[0xf7]{};
    char keyboard = 0, other = 0, mouse = 0;
};
static Service service;
static int platform = 0;
static const char keyboardProperty = 'k', mouseProperty = 'm';
static std::string told;

static STUDIO int studioNamesPlatform(void* of) { return of == &service ? platform : -1; }

static STUDIO void studioTells(void* of, const void* property)
{
    told += of == &service ? *static_cast<const char*>(property) : '?';
}

static STUDIO void studioNotesKeyboard(Service& of, char has)
{
    of.keyboard = has;
    studioTells(&of, &keyboardProperty);
}

static STUDIO void studioNotesMouse(Service& of, char has)
{
    of.mouse = has;
    studioTells(&of, &mouseProperty);
}

static bool leavePlaces()
{
#ifdef _WIN32
    const auto* image = reinterpret_cast<const BYTE*>(GetModuleHandleW(nullptr));
    const auto start = reinterpret_cast<std::uintptr_t>(image);
    const auto file = renium_panels::placesFile(image);
    const auto isCall = [&](std::uintptr_t at, std::uintptr_t to) {
        return renium_panels::isAsKnown(
            image, {"", static_cast<std::uint32_t>(at - start), static_cast<std::uint32_t>(to - start)});
    };
    constexpr int kStep = 1;
#else
    const auto studio = renium_panels::program(0);
    const auto start = studio.start;
    const auto file = renium_panels::placesFile(studio);
    const auto isCall = [&](std::uintptr_t at, std::uintptr_t to) { return renium_panels::isAsKnown(studio, {"", at, to}); };
    constexpr int kStep = 4;
#endif
    fs::create_directories(file.parent_path());
    std::ofstream text(file);
    const auto leave = [&](const char* name, std::uintptr_t at, std::uintptr_t function) {
        text << name << ' ' << std::hex << at << ' ' << function - start << '\n';
    };
    const auto names = reinterpret_cast<std::uintptr_t>(studioNamesPlatform);
    leave("has-keyboard", offsetof(Service, keyboard), names);
    leave("has-mouse", offsetof(Service, mouse), names);
    const auto tells = reinterpret_cast<std::uintptr_t>(studioTells);
    const auto leaveCall = [&](const char* name, std::uintptr_t from) {
        for (auto at = from; at < from + 0x100; at += kStep)
            if (isCall(at, tells))
                return leave(name, at - start, tells), true;
        return false;
    };
    return leaveCall("keyboard", reinterpret_cast<std::uintptr_t>(studioNotesKeyboard))
        && leaveCall("mouse", reinterpret_cast<std::uintptr_t>(studioNotesMouse));
}

static bool installsAtOnce()
{
    constexpr int kThreads = 8;
    std::atomic<int> ready = 0, installed = 0;
    std::vector<std::thread> threads;
    for (int at = 0; at < kThreads; ++at)
        threads.emplace_back([&] {
            for (++ready; ready < kThreads;)
                std::this_thread::yield();
            installed += renium_player_input::install();
        });
    for (auto& thread : threads)
        thread.join();
    return installed == kThreads;
}

static std::string notes(int on, char has)
{
    platform = on;
    told.clear();
    studioNotesKeyboard(service, has);
    studioNotesMouse(service, has);
    return told + (service.keyboard ? " keyboard" : "") + (service.mouse ? " mouse" : "");
}
#endif

int main()
{
    int failed = 0;
#ifdef STUDIO
    const auto root = fs::temp_directory_path() / "renium-player-input-test";
#ifdef _WIN32
    SetEnvironmentVariableW(L"LOCALAPPDATA", root.c_str());
#else
    setenv("HOME", root.c_str(), 1);
#endif
    const auto check = [&](bool holds, const char* what) {
        if (!holds)
            std::printf("failed: %s\n", what), ++failed;
    };
    constexpr int kWindows = 0, kMac = 1, kPhone = 2, kLinux = 13;
    std::error_code error;
    fs::remove_all(root, error);
    check(!renium_player_input::install() && notes(kPhone, 1) == "km keyboard mouse", "a call was changed without a file");
    check(leavePlaces() && installsAtOnce(), "the calls of the file were not found by each thread");
    for (const int computer : {kWindows, kMac, kLinux})
        check(notes(computer, 1) == "km keyboard mouse", "a computer has a keyboard and a mouse");
    check(notes(kPhone, 0) == "km", "a phone loses what the computer before it had");
    check(notes(kPhone, 1).empty(), "a phone gets no keyboard and no mouse");
    fs::remove_all(root, error);
#endif
    return failed;
}
