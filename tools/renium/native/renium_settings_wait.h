#pragma once

#ifdef _WIN32
#include "renium_panels_windows.h"
#else
#include "renium_panels_macos.h"
#endif

// A test lets its player in once Studio knows the settings of the account. It
// asks whether they are there and waits otherwise, but is not told when Studio
// gets them, or gives up asking Roblox, while it waits, and the player never
// comes. Studio plays without them as well, as it does whenever Roblox does not
// answer, so the test always goes the way of a yes.
namespace renium_settings_wait
{
#if defined(_M_X64)
// Turns the branch at a place into a jump to one of its two ways.
static bool lead(const renium_panels::Call& branch)
{
    auto* image = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    BYTE* const at = image + branch.at;
    if (branch.at + 6ull > renium_panels::headerOf(image)->OptionalHeader.SizeOfImage)
        return false;
    const bool isShort = (at[0] & 0xfe) == 0x74;
    if (!isShort && (at[0] != 0x0f || (at[1] & 0xfe) != 0x84))
        return false;
    const std::size_t size = isShort ? 2 : 5;
    const auto distance = static_cast<std::int32_t>(branch.function - branch.at - size);
    BYTE jump[5] = {static_cast<BYTE>(isShort ? 0xeb : 0xe9)};
    std::memcpy(jump + 1, &distance, sizeof(distance));
    DWORD access = 0;
    if ((isShort && distance != static_cast<signed char>(distance))
        || !VirtualProtect(at, size, PAGE_EXECUTE_READWRITE, &access))
        return false;
    std::memcpy(at, jump, size);
    FlushInstructionCache(GetCurrentProcess(), at, size);
    return VirtualProtect(at, size, access, &access);
}

static std::vector<renium_panels::Call> places()
{
    return renium_panels::read(reinterpret_cast<const BYTE*>(GetModuleHandleW(nullptr)));
}
#elif defined(__arm64__)
// Turns the branch at a place into a jump to one of its two ways.
static bool lead(const renium_panels::Call& branch)
{
    std::string error;
    return (*reinterpret_cast<const std::uint32_t*>(branch.at) & 0x7c000000) == 0x34000000
        && renium_code_patch::PatchInstruction(
            branch.at, renium_panels::branch(0x14000000, branch.at, branch.function), error);
}

static std::vector<renium_panels::Call> places() { return renium_panels::read(renium_panels::program(0)); }
#endif

#if defined(_M_X64) || defined(__arm64__)
static bool install()
{
    static bool installed = false;
    if (!installed)
        for (const auto& place : places())
            if (place.name == "settings")
                installed = lead(place);
    return installed;
}
#endif
}
