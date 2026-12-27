#pragma once

#include <mach-o/loader.h>

#include <cstdint>
#include <mutex>
#include <string>

#include "renium_code_patch_macos.h"
#include "renium_mesh_wait.h"

namespace renium_mesh_wait
{
#if defined(__aarch64__)
struct Content
{
    void* kind;
    std::string uri;
};

// Has a destructor as what Studio's function returns, so that it comes the same way.
struct Found
{
    void *content, *owner;
    ~Found() {}
};

// Studio's function that looks for content once. More is passed on than it takes.
using Fetch = Found (*)(void* provider, const Content* content, void*, void*, int* status, void*, void*, void*,
    double priority, void*, void*, void*, void*);
static Fetch fetch = nullptr;

static Found onFetch(void* provider, const Content* content, void* a, void* b, int* status, void* c, void* d, void* e,
    double priority, void* f, void* g, void* h, void* i)
{
    const Found found = fetch(provider, content, a, b, status, c, d, e, priority, f, g, h, i);
    looked(content->uri, *status);
    return found;
}

// A call of one instruction, which reaches 128 MB.
static std::uint32_t callOf(std::uintptr_t from, std::uintptr_t to)
{
    return 0x94000000u | (static_cast<std::uint32_t>((to - from) >> 2) & 0x03ffffffu);
}

// Where such a call gets to `target` from. macOS keeps all memory before a
// program locked and the program is longer than the reach, so the jump goes into
// the unused room behind its header.
static std::uintptr_t jumpNear(
    const mach_header_64* image, std::uintptr_t call, std::uintptr_t target, std::string& error)
{
    constexpr std::uintptr_t kReach = 0x8000000;
    const auto place = reinterpret_cast<std::uintptr_t>(image + 1) + image->sizeofcmds;
    const auto* room = reinterpret_cast<const std::uint32_t*>(place);
    // ldr x16, [pc, #8]; br x16
    const std::uint32_t jump[] = {
        0x58000050, 0xd61f0200, static_cast<std::uint32_t>(target), static_cast<std::uint32_t>(target >> 32)};
    if (call - place >= kReach || std::any_of(room, room + std::size(jump), [](std::uint32_t word) { return word; }))
    {
        error = "there is no room near Studio's wait for a mesh";
        return 0;
    }
    for (std::size_t at = 0; at < std::size(jump); ++at)
        if (!renium_code_patch::PatchInstruction(place + at * sizeof(*jump), jump[at], error))
            return 0;
    return place;
}

static bool install(
    const mach_header_64* image, std::uintptr_t call, std::uintptr_t function, Range doesTasks, std::string& error)
{
    static std::mutex mutex;
    static bool installed = false;
    const std::lock_guard lock(mutex);
    if (installed)
        return true;
    if (*reinterpret_cast<volatile std::uint32_t*>(call) != callOf(call, function))
    {
        error = "Studio's wait for a mesh is not what its lookup found";
        return false;
    }
    const auto place = jumpNear(image, call, reinterpret_cast<std::uintptr_t>(onFetch), error);
    if (!place)
        return false;
    fetch = reinterpret_cast<Fetch>(function);
    tasks = doesTasks;
    return installed = renium_code_patch::PatchInstruction(call, callOf(call, place), error);
}
#else
static bool install(const mach_header_64*, std::uintptr_t, std::uintptr_t, Range, std::string& error)
{
    error = "Studio's wait for a mesh is known on Apple silicon only";
    return false;
}
#endif
}
