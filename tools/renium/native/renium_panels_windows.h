#pragma once

#include <Windows.h>
#include <TlHelp32.h>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <optional>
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

struct Panel
{
    std::uint64_t kind;
    Name file;
};

static bool (*allows)(const Panel*, int) = nullptr;

static bool onAllows(const Panel* panel, int kind)
{
    constexpr std::uint32_t kLastOwn = 1;
    const bool runs = allows(panel, kind);
    if (static_cast<std::uint32_t>(panel->kind) > kLastOwn)
        return runs;
    const Name& file = panel->file;
    return mayRun({file.capacity > 15 ? *reinterpret_cast<const char* const*>(file.text) : file.text, file.size}, runs);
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
    const auto size = headerOf(image)->OptionalHeader.SizeOfImage;
    std::ifstream text(placesFile(image));
    for (Call call; text >> call.name >> std::hex >> call.at >> call.function;)
    {
        std::int32_t distance = 0;
        if (call.at + 5ull > size || image[call.at] != 0xe8)
            return {};
        std::memcpy(&distance, image + call.at + 1, sizeof(distance));
        if (call.at + 5 + distance != call.function)
            return {};
        calls.push_back(call);
    }
    return calls;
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

static bool install()
{
    static bool installed = false;
    if (installed)
        return true;
    struct Part
    {
        const char* name;
        void** original;
        void* replacement;
    };
    const Part parts[] = {
        {"track", reinterpret_cast<void**>(&track), nullptr},
        {"end", reinterpret_cast<void**>(&end), reinterpret_cast<void*>(onEnd)},
        {"make", reinterpret_cast<void**>(&make), reinterpret_cast<void*>(onMake)},
        {"load", reinterpret_cast<void**>(&load), reinterpret_cast<void*>(onLoad)},
        {"batch", reinterpret_cast<void**>(&batch), reinterpret_cast<void*>(onBatch)},
        {"allows", reinterpret_cast<void**>(&allows), reinterpret_cast<void*>(onAllows)},
    };
    auto* image = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    const auto calls = read(image);
    for (const auto& part : parts)
        for (const auto& call : calls)
            if (call.name == part.name)
                *part.original = image + call.function;
    constexpr BYTE kJump[] = {0xff, 0x25, 0, 0, 0, 0};
    constexpr std::size_t kSize = 16;
    constexpr std::size_t kSizes = std::size(parts) * kSize;
    BYTE* const jumps = track && end && make && load && batch && allows ? placeNear(image, kSizes) : nullptr;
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
    return installed = true;
}

static bool hasTools()
{
    PROCESSENTRY32W process{sizeof(process)};
    const HANDLE all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    bool has = false;
    for (BOOL more = Process32FirstW(all, &process); more && !has; more = Process32NextW(all, &process))
        has = !_wcsicmp(process.szExeFile, L"StudioMCP.exe");
    CloseHandle(all);
    return has;
}

struct Look
{
    POINT pointer;
    bool inFront;
};

// Somebody uses this window: it keeps the focus or the pointer moves over it.
static bool isUsed(std::optional<Look>& last)
{
    constexpr DWORD kNow = 1000;
    LASTINPUTINFO input{sizeof(input)};
    Look now{{}, ::holdsForeground()};
    GetCursorPos(&now.pointer);
    const auto before = std::exchange(last, now);
    if (!before || !GetLastInputInfo(&input) || GetTickCount() - input.dwTime > kNow)
        return false;
    if (before->inFront && now.inFront)
        return true;
    DWORD process = 0;
    GetWindowThreadProcessId(WindowFromPoint(now.pointer), &process);
    return process == GetCurrentProcessId() && (now.pointer.x != before->pointer.x || now.pointer.y != before->pointer.y);
}

static bool isOnThisStack(const void* place)
{
    ULONG_PTR low = 0, high = 0;
    GetCurrentThreadStackLimits(&low, &high);
    const auto at = reinterpret_cast<ULONG_PTR>(place);
    return low <= at && at < high;
}

static std::string eventName(const std::string& pid)
{
    return "Local\\renium-panels-held-" + pid;
}

// Renium has this event while it starts a test in a Studio, and every window
// of such a test has its own for those that it opens.
static bool isHeld(const std::string& pid)
{
    const HANDLE event = OpenEventA(SYNCHRONIZE, FALSE, eventName(pid).c_str());
    return event && CloseHandle(event);
}

static bool isHeld() { return isHeld(std::to_string(GetCurrentProcessId())); }

static void watch()
{
    static std::atomic<bool> watching = false;
    if (watching.exchange(true))
        return;
    std::thread([] {
        constexpr int kLook = 16;
        std::optional<Look> last;
        int looks = 0;
        do
            Sleep(250);
        while (!complete(isUsed(last) || (++looks % kLook == 0 && lacksTools() && hasTools()), Name{}));
        watching = false;
        if (!complete(false, Name{}))
            watch();
    }).detach();
}

static void start(const std::string& task, const std::string& parent)
{
    if (install() && (task == "StartServer" || task == "StartClient") && isHeld(parent))
        CreateEventA(nullptr, TRUE, FALSE, eventName(std::to_string(GetCurrentProcessId())).c_str());
}
#endif
}
