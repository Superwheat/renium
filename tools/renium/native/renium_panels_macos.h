#pragma once

#import <AppKit/AppKit.h>
#include <array>
#include <atomic>
#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <libproc.h>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <map>
#include <set>
#include <string>
#include <thread>
#include <unistd.h>

#include "renium_code_patch_macos.h"
#include "renium_panels.h"

extern "C" bool ReniumStudioIsActive();

namespace renium_panels
{
struct Panel
{
    std::uint32_t kind;
    std::string file;
};

using Origin = std::shared_ptr<void>;
static Made (*make)(void* queue, std::string* name, Values* values, Origin* origin) = nullptr;
static bool (*allows)(const Panel*, int) = nullptr;
// What Studio's own task came from.
static Origin& lastOrigin = *new Origin;

static Made onMake(void* queue, std::string* name, Values* values, Origin* origin)
{
    {
        const std::lock_guard lock(mutex);
        lastOrigin = *origin;
    }
    onTask(queue, *values);
    return make(queue, name, values, origin);
}

static void* makeTask(void* queue, Values values)
{
    std::string name = "LatePanels";
    Origin origin = lastOrigin;
    return make(queue, &name, &values, &origin).task;
}

static bool onAllows(const Panel* panel, int kind)
{
    constexpr std::uint32_t kLastOwn = 1;
    return mayRun(panel->file, panel->kind <= kLastOwn, allows(panel, kind));
}

// Jumps to anywhere, which Studio's calls lead to instead.
struct Jump
{
    std::uint32_t code[2] = {0x58000050, 0xd61f0200}; // ldr x16, #8; br x16
    const void* to = nullptr;
};

// A function of Studio, and what its calls lead to instead.
struct Part
{
    const char* name;
    void** original;
    const void* replacement;
};

// Studio's program in memory.
struct Program
{
    std::uintptr_t start = 0, code = 0, codeEnd = 0;
    // Where nothing lies between the parts of its code segment.
    std::vector<std::uintptr_t> rooms;
    std::string id;
};

// The first `size` bytes there that nothing uses.
static void addRoom(Program& program, std::size_t size, std::uintptr_t from, std::uintptr_t to)
{
    for (from = (from + 15) & ~std::uintptr_t{15}; from + size <= to; from += 16)
    {
        const auto* bytes = reinterpret_cast<const char*>(from);
        // Code is replaced a page at a time.
        if (from % vm_page_size + size <= vm_page_size && std::all_of(bytes, bytes + size, [](char byte) { return !byte; }))
            return program.rooms.push_back(from);
    }
}

static Program program(std::size_t room)
{
    Program found;
    for (std::uint32_t index = 0; index < _dyld_image_count(); ++index)
    {
        const auto* header = reinterpret_cast<const mach_header_64*>(_dyld_get_image_header(index));
        if (!header || header->filetype != MH_EXECUTE)
            continue;
        const auto slide = static_cast<std::uintptr_t>(_dyld_get_image_vmaddr_slide(index));
        found.start = reinterpret_cast<std::uintptr_t>(header);
        const auto* command = reinterpret_cast<const load_command*>(header + 1);
        for (std::uint32_t left = header->ncmds; left; --left)
        {
            if (command->cmd == LC_UUID)
                for (const std::uint8_t byte : reinterpret_cast<const uuid_command*>(command)->uuid)
                {
                    char text[3];
                    std::snprintf(text, sizeof(text), "%02x", byte);
                    found.id += text;
                }
            const auto* segment = reinterpret_cast<const segment_command_64*>(command);
            if (command->cmd == LC_SEGMENT_64 && !std::strcmp(segment->segname, SEG_TEXT))
            {
                auto end = found.start + sizeof(*header) + header->sizeofcmds;
                const auto* section = reinterpret_cast<const section_64*>(segment + 1);
                for (std::uint32_t part = 0; part < segment->nsects; ++part, ++section)
                {
                    const auto start = slide + section->addr;
                    addRoom(found, room, end, start);
                    end = start + section->size;
                    if (!part)
                        found.code = start, found.codeEnd = end;
                }
                addRoom(found, room, end, slide + segment->vmaddr + segment->vmsize);
            }
            command = reinterpret_cast<const load_command*>(reinterpret_cast<const char*>(command) + command->cmdsize);
        }
        break;
    }
    return found;
}

static std::filesystem::path placesFile(const Program& studio)
{
    const std::string name = "panels-" + studio.id + ".txt";
    // The folder that Renium shares with a Studio without a window.
    if (const char* shared = getenv("RENIUM_NATIVE_DIR"))
        return std::filesystem::path(shared) / name;
    const char* home = getenv("HOME");
    return std::filesystem::path(home ? home : "") / "Library/Application Support/Renium" / name;
}

// A call in Studio's program, or a jump in place of a last one.
struct Call
{
    std::string name;
    std::uintptr_t at, function;
};

constexpr std::int64_t kReach = 1 << 27;

static std::uint32_t branch(std::uint32_t like, std::uintptr_t at, std::uintptr_t to)
{
    return (like & 0xfc000000) | (static_cast<std::uint32_t>((to - at) >> 2) & 0x03ffffff);
}

static bool reaches(std::uintptr_t at, std::uintptr_t to)
{
    const auto distance = static_cast<std::int64_t>(to - at);
    return -kReach <= distance && distance < kReach;
}

// Renium looks them up once per Studio and leaves them in a file.
static std::vector<Call> read(const Program& studio)
{
    std::vector<Call> calls;
    std::ifstream text(placesFile(studio));
    for (Call call; text >> call.name >> std::hex >> call.at >> call.function;)
    {
        call.at += studio.start;
        call.function += studio.start;
        calls.push_back(call);
    }
    return calls;
}

static bool isAsKnown(const Program& studio, const Call& call)
{
    if (call.at % 4 || call.at < studio.code || call.at >= studio.codeEnd)
        return false;
    const auto now = *reinterpret_cast<const std::uint32_t*>(call.at);
    return (now & 0x7c000000) == 0x14000000 && now == branch(now, call.at, call.function);
}

// Changes the calls of these functions if every one of them is known.
template<std::size_t kCount>
static bool redirect(const Part (&parts)[kCount], const std::vector<Call>& calls)
{
    std::array<Jump, kCount> jumps;
    const auto studio = program(sizeof(jumps));
    // The program is longer than a call reaches, so each leads to the jumps in
    // a room near it.
    std::map<std::uintptr_t, std::uintptr_t> led;
    std::set<std::uintptr_t> rooms;
    for (std::size_t part = 0; part < kCount; ++part)
    {
        jumps[part].to = parts[part].replacement;
        for (const auto& call : calls)
        {
            if (call.name != parts[part].name)
                continue;
            if (!isAsKnown(studio, call))
                return false;
            *parts[part].original = reinterpret_cast<void*>(call.function);
            if (!parts[part].replacement)
                continue;
            const auto room = std::find_if(studio.rooms.begin(), studio.rooms.end(),
                [&](auto at) { return reaches(call.at, at) && reaches(call.at, at + sizeof(jumps)); });
            if (room == studio.rooms.end())
                return false;
            rooms.insert(*room);
            led[call.at] = *room + part * sizeof(Jump);
        }
        if (!*parts[part].original)
            return false;
    }
    std::string error;
    for (const auto room : rooms)
        if (!renium_code_patch::Patch(room, &jumps, sizeof(jumps), error))
            return false;
    bool changed = true;
    for (const auto& [at, jump] : led)
    {
        const auto now = *reinterpret_cast<const std::uint32_t*>(at);
        changed = changed && renium_code_patch::PatchInstruction(at, branch(now, at, jump), error);
    }
    return changed;
}

static bool install()
{
    static bool installed = false;
    if (installed)
        return true;
    const Part parts[] = {
        {"track", reinterpret_cast<void**>(&track), nullptr},
        {"end", reinterpret_cast<void**>(&end), reinterpret_cast<const void*>(onEnd)},
        {"make", reinterpret_cast<void**>(&make), reinterpret_cast<const void*>(onMake)},
        {"load", reinterpret_cast<void**>(&load), reinterpret_cast<const void*>(onLoad)},
        {"batch", reinterpret_cast<void**>(&batch), reinterpret_cast<const void*>(onBatch)},
        {"allows", reinterpret_cast<void**>(&allows), reinterpret_cast<const void*>(onAllows)},
    };
    return installed = redirect(parts, read(program(0)));
}

static bool hasInput()
{
    return CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType) < 1;
}

// Somebody types or points into this window.
static bool isInHands() { return ReniumStudioIsActive() && hasInput(); }

struct Look
{
    CGPoint pointer{};
    int times = 0;
};

static bool liesOverUs(CGPoint point)
{
    bool ours = false;
    NSArray* windows = CFBridgingRelease(
        CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
    for (NSDictionary* window in windows)
    {
        CGRect place;
        if ([window[(id)kCGWindowLayer] intValue] >= CGWindowLevelForKey(kCGDockWindowLevelKey)
            || !CGRectMakeWithDictionaryRepresentation((CFDictionaryRef)window[(id)kCGWindowBounds], &place)
            || !CGRectContainsPoint(place, point))
            continue;
        ours = [window[(id)kCGWindowOwnerPID] intValue] == getpid();
        break;
    }
    return ours;
}

// Somebody uses this window: it has the focus or the pointer moves over it, and
// not only in passing.
static bool isUsed(Look& last)
{
    constexpr int kStays = 3;
    bool uses = hasInput();
    CGPoint pointer = last.pointer;
    if (CGEventRef now = CGEventCreate(nullptr))
    {
        pointer = CGEventGetLocation(now);
        CFRelease(now);
    }
    const CGPoint before = std::exchange(last.pointer, pointer);
    if (uses && !ReniumStudioIsActive())
        uses = !CGPointEqualToPoint(pointer, before) && liesOverUs(pointer);
    last.times = uses ? last.times + 1 : 0;
    return last.times >= kStays;
}

// The calls between a load and its choice of panels take far less room.
static bool isOnThisStack(const void* place)
{
    const auto now = reinterpret_cast<std::uintptr_t>(__builtin_frame_address(0));
    const auto at = reinterpret_cast<std::uintptr_t>(place);
    return now <= at && at < now + 0x10000;
}

// Set in a Studio while Renium starts a test there, and in every window of such
// a test for those that it opens.
constexpr const char* kHeld = "RENIUM_PANELS_WAIT";
static std::atomic<int> holds = 0;

static bool isHeld() { return holds > 0; }

static void hold()
{
    if (!holds++)
        setenv(kHeld, "1", 1);
}

static void release()
{
    if (!--holds)
        unsetenv(kHeld);
}

// Looks for the program that brings an agent Studio's own tools.
static bool hasTools()
{
    static std::atomic<std::uint64_t> next = 0;
    static std::atomic<bool> found = false;
    const auto now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    if (now < next)
        return found;
    std::vector<pid_t> processes(static_cast<std::size_t>(std::max(proc_listallpids(nullptr, 0), 0)) + 64);
    processes.resize(static_cast<std::size_t>(
        std::max(proc_listallpids(processes.data(), static_cast<int>(processes.size() * sizeof(pid_t))), 0)));
    found = std::any_of(processes.begin(), processes.end(), [](pid_t process) {
        char name[64]{};
        return proc_name(process, name, sizeof(name)) > 0 && !std::strcmp(name, "StudioMCP");
    });
    next = now + 4'000'000'000;
    return found;
}

// An agent has asked for Studio's own windows.
static std::atomic<bool> wanted = false;

static void watch()
{
    static std::atomic<bool> watching = false;
    if (watching.exchange(true))
        return;
    std::thread([] {
        Look last;
        bool whole = false;
        while (!whole)
        {
            usleep(250'000);
            @autoreleasepool
            {
                whole = complete(isUsed(last) || wanted || (lacksTools() && hasTools()));
            }
        }
        watching = false;
        if (!complete(false))
            watch();
    }).detach();
}

static void start(const std::string& task)
{
    install();
    if (!getenv(kHeld))
        return;
    if (task == "StartServer" || task == "StartClient")
        hold();
    else
        unsetenv(kHeld);
}

static void releaseAfter(int connection)
{
    std::thread([connection] {
        char none;
        ssize_t got;
        do
            got = ::read(connection, &none, 1);
        while (got > 0 || (got < 0 && (errno == EAGAIN || errno == EINTR)));
        close(connection);
        release();
    }).detach();
}
}
