#pragma once

#include <Windows.h>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <string>
#include <thread>

#include "renium_layout_windows.h"
#include "renium_panels.h"

namespace renium_panels
{
#if defined(_M_X64)
// A std::string of Studio with room for its text in itself.
struct Name
{
    char text[16] = "LatePanels";
    std::size_t size = 10, capacity = 15;
};

static std::string_view view(const Name& name)
{
    return {name.capacity > 15 ? *reinterpret_cast<const char* const*>(name.text) : name.text, name.size};
}

struct Panel
{
    std::uint64_t kind;
    Name file;
};

static Made* (*make)(void* queue, Made* made, Name* name, Values* values) = nullptr;
static bool (*allows)(const Panel*, int) = nullptr;

static Made* onMake(void* queue, Made* made, Name* name, Values* values)
{
    onTask(queue, *values);
    return make(queue, made, name, values);
}

static void* makeTask(void* queue, Values values)
{
    Made made{};
    Name name;
    make(queue, &made, &name, &values);
    return made.task;
}

static bool onAllows(const Panel* panel, int kind)
{
    constexpr std::uint32_t kLastOwn = 1;
    return mayRun(view(panel->file), static_cast<std::uint32_t>(panel->kind) <= kLastOwn, allows(panel, kind));
}

static const IMAGE_NT_HEADERS* headerOf(const BYTE* image)
{
    return reinterpret_cast<const IMAGE_NT_HEADERS*>(image + reinterpret_cast<const IMAGE_DOS_HEADER*>(image)->e_lfanew);
}

static std::filesystem::path placesFile(const BYTE* image)
{
    const auto* header = headerOf(image);
    wchar_t folder[MAX_PATH]{}, name[64]{};
    GetEnvironmentVariableW(L"LOCALAPPDATA", folder, ARRAYSIZE(folder));
    std::swprintf(name, ARRAYSIZE(name), L"panels-%08lx%08lx%08lx.txt", header->FileHeader.TimeDateStamp,
        header->OptionalHeader.SizeOfImage, header->OptionalHeader.CheckSum);
    return std::filesystem::path(folder) / L"Renium" / name;
}

// A call in Studio's program, by its distance from the program's beginning.
struct Call
{
    std::string name;
    std::uint32_t at, function;
};

// Renium looks them up once per Studio and leaves them in a file.
static std::vector<Call> read(const BYTE* image)
{
    std::vector<Call> calls;
    std::ifstream text(placesFile(image));
    for (Call call; text >> call.name >> std::hex >> call.at >> call.function;)
        calls.push_back(call);
    return calls;
}

// A call, or a jump in place of a last one.
static bool isAsKnown(const BYTE* image, const Call& call)
{
    std::int32_t distance = 0;
    if (call.at + 5ull > headerOf(image)->OptionalHeader.SizeOfImage || (image[call.at] & 0xfe) != 0xe8)
        return false;
    std::memcpy(&distance, image + call.at + 1, sizeof(distance));
    return call.at + 5 + distance == call.function;
}

// Free memory that a call from anywhere in the program reaches.
static BYTE* placeNear(BYTE* image, std::size_t size)
{
    constexpr std::uintptr_t kReach = 0x60000000, kStep = 0x10000;
    const auto from = reinterpret_cast<std::uintptr_t>(image);
    for (std::uintptr_t at = from - kStep; at > kStep && from - at < kReach; at -= kStep)
        if (void* place = VirtualAlloc(reinterpret_cast<void*>(at), size, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE))
            return static_cast<BYTE*>(place);
    return nullptr;
}

// A function of Studio, and what its calls lead to instead.
struct Part
{
    const char* name;
    void** original;
    void* replacement;
};

// Changes the calls of these functions if every one of them is known.
template<std::size_t kCount>
static bool redirect(const Part (&parts)[kCount])
{
    auto* image = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    const auto calls = read(image);
    bool known = true;
    for (const auto& part : parts)
    {
        for (const auto& call : calls)
            if (call.name == part.name && (known = known && isAsKnown(image, call)))
                *part.original = image + call.function;
        known = known && *part.original;
    }
    constexpr BYTE kJump[] = {0xff, 0x25, 0, 0, 0, 0};
    constexpr std::size_t kSize = 16;
    constexpr std::size_t kSizes = kCount * kSize;
    BYTE* const jumps = known ? placeNear(image, kSizes) : nullptr;
    if (!jumps)
        return false;
    BYTE* jump = jumps;
    for (const auto& part : parts)
    {
        std::memcpy(jump, kJump, sizeof(kJump));
        std::memcpy(jump + sizeof(kJump), &part.replacement, sizeof(void*));
        for (const auto& call : calls)
        {
            DWORD access = 0;
            BYTE* place = image + call.at + 1;
            if (!part.replacement || call.name != part.name
                || !VirtualProtect(place, sizeof(std::int32_t), PAGE_EXECUTE_READWRITE, &access))
                continue;
            *reinterpret_cast<volatile std::int32_t*>(place) = static_cast<std::int32_t>(jump - (place + 4));
            FlushInstructionCache(GetCurrentProcess(), place, sizeof(std::int32_t));
            VirtualProtect(place, sizeof(std::int32_t), access, &access);
        }
        jump += kSize;
    }
    DWORD access = 0;
    VirtualProtect(jumps, kSizes, PAGE_EXECUTE_READ, &access);
    return true;
}

static bool install()
{
    static bool installed = false;
    const Part parts[] = {
        {"track", reinterpret_cast<void**>(&track), nullptr},
        {"end", reinterpret_cast<void**>(&end), reinterpret_cast<void*>(onEnd)},
        {"make", reinterpret_cast<void**>(&make), reinterpret_cast<void*>(onMake)},
        {"load", reinterpret_cast<void**>(&load), reinterpret_cast<void*>(onLoad)},
        {"batch", reinterpret_cast<void**>(&batch), reinterpret_cast<void*>(onBatch)},
        {"allows", reinterpret_cast<void**>(&allows), reinterpret_cast<void*>(onAllows)},
    };
    return installed = installed || redirect(parts);
}

static bool hasInput()
{
    constexpr DWORD kNow = 1000;
    LASTINPUTINFO input{sizeof(input)};
    return GetLastInputInfo(&input) && GetTickCount() - input.dwTime < kNow;
}

// Somebody types or points into this window.
static bool isInHands() { return ::holdsForeground() && hasInput(); }

struct Look
{
    POINT pointer{};
    int times = 0;
};

// Somebody uses this window: it has the focus or the pointer moves over it, and
// not only in passing.
static bool isUsed(Look& last)
{
    constexpr int kStays = 3;
    POINT pointer{};
    GetCursorPos(&pointer);
    const POINT before = std::exchange(last.pointer, pointer);
    bool uses = hasInput();
    if (uses && !::holdsForeground())
    {
        DWORD process = 0;
        GetWindowThreadProcessId(WindowFromPoint(pointer), &process);
        uses = process == GetCurrentProcessId() && (pointer.x != before.x || pointer.y != before.y);
    }
    last.times = uses ? last.times + 1 : 0;
    return last.times >= kStays;
}

static bool isOnThisStack(const void* place)
{
    ULONG_PTR low = 0, high = 0;
    GetCurrentThreadStackLimits(&low, &high);
    const auto at = reinterpret_cast<ULONG_PTR>(place);
    return low <= at && at < high;
}

static bool isTold(const std::string& event)
{
    const HANDLE told = OpenEventA(SYNCHRONIZE, FALSE, event.c_str());
    return told && CloseHandle(told);
}

static std::string heldName(const std::string& pid) { return "Local\\renium-panels-held-" + pid; }

// Renium has this event while it starts a test in a Studio, and every window
// of such a test has its own for those that it opens.
static bool isHeld() { return isTold(heldName(std::to_string(GetCurrentProcessId()))); }

// Renium looks for the program that brings an agent Studio's own tools as long
// as a test lacks panels.
static bool hasTools() { return isTold("Local\\renium-studio-tools"); }

// An agent has asked for Studio's own windows in this process, and waits while
// the other event is there.
static bool isWanted() { return isTold("Local\\renium-panels-wanted-" + std::to_string(GetCurrentProcessId())); }
static std::string comingName() { return "Local\\renium-panels-coming-" + std::to_string(GetCurrentProcessId()); }

static void watch()
{
    static std::atomic<bool> watching = false;
    if (watching.exchange(true))
        return;
    std::thread([] {
        const HANDLE missing = CreateEventA(nullptr, TRUE, FALSE, "Local\\renium-panels-missing");
        const HANDLE coming = CreateEventA(nullptr, TRUE, FALSE, comingName().c_str());
        Look last;
        do
            Sleep(250);
        while (!complete(isUsed(last) || isWanted() || (lacksTools() && hasTools())));
        CloseHandle(missing);
        CloseHandle(coming);
        watching = false;
        if (!complete(false))
            watch();
    }).detach();
}

static void start(const std::string& task, const std::string& parent)
{
    if (install() && (task == "StartServer" || task == "StartClient") && isTold(heldName(parent)))
        CreateEventA(nullptr, TRUE, FALSE, heldName(std::to_string(GetCurrentProcessId())).c_str());
}
#endif
}
