#pragma once

#ifdef _WIN32
#include "renium_panels_windows.h"
#else
#include "renium_panels_macos.h"
#endif

// A test lets its player in once Studio knows the settings of the account. When
// it begins while Studio still asks Roblox for them, it is not told of the
// answer, and the player never comes. Studio plays without them as well, as it
// does whenever Roblox does not answer, so the test goes on at once.
namespace renium_settings_wait
{
#if defined(_M_X64) || defined(__arm64__)
static void (*wait)(void* settings) = nullptr;

static void onWait(void*) {}

static bool install()
{
    static bool installed = false;
    const renium_panels::Part parts[] = {
        {"settings", reinterpret_cast<void**>(&wait), reinterpret_cast<void*>(onWait)}};
    return installed = installed || renium_panels::redirect(parts);
}
#endif
}
