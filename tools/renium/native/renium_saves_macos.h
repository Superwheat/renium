// A test with its own saves in Studio on a Mac. Which requests that takes
// stands in `renium_saves.h`.
#pragma once

#include <sstream>

#include "renium_panels_macos.h"
#include "renium_saves.h"

namespace renium_saves
{
#if defined(__arm64__)
// The processes of a test take the order over from their editor.
constexpr const char* kOrder = "RENIUM_SAVES";

// An instruction that refuses a place without an id, and the one that lets it pass.
struct Check
{
    std::uintptr_t at;
    std::uint32_t refuses, passes;
};

static std::atomic<const Target*> target = nullptr;
static std::vector<Check> passed;
static int (*setOptions)(void* handle, int option, char* arguments) = nullptr;

// What a call hands over beyond the named arguments lies in memory on a Mac.
static int onSetOptions(void* handle, int option, char* arguments)
{
    const auto* now = target.load();
    if (!now)
        return setOptions(handle, option, arguments);
    return SetOption(*now, option, *reinterpret_cast<void**>(arguments),
        [&](int name, void* value) { return setOptions(handle, name, reinterpret_cast<char*>(&value)); });
}

static const char* stop()
{
    std::string error;
    for (; !passed.empty(); passed.pop_back())
        if (!renium_code_patch::PatchInstruction(passed.back().at, passed.back().refuses, error))
            return "Studio's own save checks could not be put back";
    target = nullptr;
    unsetenv(kOrder);
    return nullptr;
}

static const char* start(const std::string& order)
{
    const auto studio = renium_panels::program(0);
    renium_panels::Call request{"request", 0, 0};
    std::string id, token, closed;
    std::uint16_t port = 0;
    std::vector<Check> checks;
    std::istringstream words(order);
    words >> id >> port >> token >> closed >> std::hex >> request.at >> request.function;
    for (Check check; words >> check.at >> check.refuses >> check.passes;)
        checks.push_back({check.at + studio.start, check.refuses, check.passes});
    if (id != studio.id || !port || checks.empty())
        return "Invalid saves request";
    request.at += studio.start;
    request.function += studio.start;

    static bool led = false;
    const renium_panels::Part parts[] = {
        {"request", reinterpret_cast<void**>(&setOptions), reinterpret_cast<const void*>(onSetOptions)}};
    led = led || renium_panels::redirect(parts, {request});
    if (!led)
        return "Studio's request code was changed by something else";
    target = new Target(TargetOf(port, token, closed == "-" ? "" : closed));
    if (!passed.empty())
        checks.clear();
    for (const auto& check : checks)
    {
        std::string error;
        if (*reinterpret_cast<const std::uint32_t*>(check.at) != check.refuses
            || !renium_code_patch::PatchInstruction(check.at, check.passes, error))
        {
            stop();
            return "Studio's save checks were changed by something else";
        }
        passed.push_back(check);
    }
    setenv(kOrder, order.c_str(), 1);
    return nullptr;
}
#endif
}
