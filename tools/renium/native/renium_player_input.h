#pragma once

#include <mutex>

#ifdef _WIN32
#include "renium_panels_windows.h"
#else
#include "renium_panels_macos.h"
#endif

// The game of a simulated phone or console begins without a keyboard and a
// mouse, as it does on a real one. Studio gives it both after some seconds, as
// its window comes to the game, and again with each key that is pressed there.
// Here it does so only for somebody who plays in that window: a key that
// Renium presses reaches the game all the same.
// Each connection of a Studio asks for this, on a thread of its own.
namespace renium_player_input
{
#if defined(_M_X64) || defined(__arm64__)
// Studio's function that tells a game which property of a service changed.
using Tell = void (*)(void* service, const void* property);

struct Device
{
    Tell tell = nullptr;
    // Where the service keeps whether there is one.
    std::size_t kept = 0;
};
static Device keyboard, mouse;
static int (*platform)(void* service) = nullptr;

static bool isComputer(void* service)
{
    enum { Windows = 0, OSX = 1, Linux = 13 };
    const int now = platform(service);
    return now == Windows || now == OSX || now == Linux;
}

template<Device& kDevice>
static void onTell(void* service, const void* property)
{
    char& kept = static_cast<char*>(service)[kDevice.kept];
    if (kept && !renium_panels::isInHands() && !isComputer(service))
        kept = 0;
    else
        kDevice.tell(service, property);
}

static bool install()
{
    static std::mutex turn;
    const std::lock_guard<std::mutex> lock(turn);
    static bool installed = false;
    if (installed)
        return true;
#ifdef _WIN32
    auto* const start = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    const auto calls = renium_panels::read(start);
    const auto function = [&](const renium_panels::Call& call) { return start + call.function; };
    const auto field = [](const renium_panels::Call& call) { return call.at; };
#else
    const auto start = renium_panels::program(0).start;
    const auto calls = renium_panels::read(renium_panels::program(0));
    const auto function = [](const renium_panels::Call& call) { return call.function; };
    const auto field = [&](const renium_panels::Call& call) { return call.at - start; };
#endif
    for (const auto& call : calls)
        if (call.name == "has-keyboard" || call.name == "has-mouse")
        {
            (call.name == "has-mouse" ? mouse : keyboard).kept = field(call);
            platform = reinterpret_cast<int (*)(void*)>(function(call));
        }
    const renium_panels::Part parts[] = {
        {"keyboard", reinterpret_cast<void**>(&keyboard.tell), reinterpret_cast<void*>(onTell<keyboard>)},
        {"mouse", reinterpret_cast<void**>(&mouse.tell), reinterpret_cast<void*>(onTell<mouse>)},
    };
#ifdef _WIN32
    return installed = keyboard.kept && mouse.kept && renium_panels::redirect(parts);
#else
    return installed = keyboard.kept && mouse.kept && renium_panels::redirect(parts, calls);
#endif
}
#endif
}
