#pragma once
#include <cstdint>
#include <cstring>
#include <stdexcept>
#include <string>
#include <vector>
#include <TlHelp32.h>

namespace renium_code {
struct Change {
    std::uintptr_t address;
    std::vector<unsigned char> bytes;
};

// Pause other threads only for the code replacement, after allocation, and
// restore protection before resuming.
class PausedThreads {
    std::vector<HANDLE> threads;
    // A worker can end after the snapshot named it. While it does, Windows
    // refuses to pause it and does not call it ended yet.
    static bool Ended(HANDLE thread) { return WaitForSingleObject(thread, 1'000) == WAIT_OBJECT_0; }
    std::size_t paused = 0;
    bool inspectable = true;
public:
    PausedThreads() {
        const auto snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if (snapshot == INVALID_HANDLE_VALUE) throw std::runtime_error("Cannot inspect Studio threads for code installation");
        THREADENTRY32 entry{};
        entry.dwSize = sizeof(entry);
        if (Thread32First(snapshot, &entry)) do {
            if (entry.th32OwnerProcessID == GetCurrentProcessId() && entry.th32ThreadID != GetCurrentThreadId()) {
                const auto thread = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | SYNCHRONIZE, FALSE, entry.th32ThreadID);
                if (thread) threads.push_back(thread);
                else if (GetLastError() != ERROR_INVALID_PARAMETER) inspectable = false;
            }
        } while (Thread32Next(snapshot, &entry));
        CloseHandle(snapshot);
    }
    bool Pause(const std::vector<Change>& changes) {
        if (!inspectable) return false;
        for (; paused < threads.size(); ++paused)
            if (SuspendThread(threads[paused]) == static_cast<DWORD>(-1) && !Ended(threads[paused])) return false;
        for (std::size_t i = 0; i < paused; ++i) {
            std::uintptr_t pc = 0;
            CONTEXT context{};
            context.ContextFlags = CONTEXT_CONTROL;
            if (!GetThreadContext(threads[i], &context)) {
                if (Ended(threads[i])) continue;
                return false;
            }
#if defined(_M_ARM64)
            pc = context.Pc;
#else
            pc = context.Rip;
#endif
            for (const auto& [address, bytes] : changes)
                if (pc >= address && pc - address < bytes.size()) return false;
        }
        return true;
    }
    void Resume() {
        while (paused) {
            --paused;
            ResumeThread(threads[paused]);
        }
    }
    ~PausedThreads() {
        Resume();
        for (auto thread : threads) CloseHandle(thread);
    }
};

static std::vector<unsigned char> Jump(std::uintptr_t destination) {
#if defined(__aarch64__) || defined(_M_ARM64)
    // ldr x16, [pc, #8]; br x16; .quad destination
    std::vector<unsigned char> bytes(16);
    const std::uint32_t words[] = {0x58000050, 0xd61f0200};
    std::memcpy(bytes.data(), words, sizeof(words));
    std::memcpy(bytes.data() + 8, &destination, sizeof(destination));
#else
    // jmp qword ptr [rip]; .quad destination. Preserve every argument register.
    std::vector<unsigned char> bytes(14);
    bytes[0] = 0xff; bytes[1] = 0x25;
    std::memcpy(bytes.data() + 6, &destination, sizeof(destination));
#endif
    return bytes;
}

static void* Trampoline(std::uintptr_t address, const unsigned char* prefix, std::size_t size) {
    auto bytes = std::vector<unsigned char>(prefix, prefix + size);
    const auto jump = Jump(address + size);
    bytes.insert(bytes.end(), jump.begin(), jump.end());
    void* memory = VirtualAlloc(nullptr, bytes.size(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (!memory) throw std::runtime_error("Cannot allocate Studio code trampoline");
    std::memcpy(memory, bytes.data(), bytes.size());
    DWORD previous = 0;
    if (!VirtualProtect(memory, bytes.size(), PAGE_EXECUTE_READ, &previous)) {
        VirtualFree(memory, 0, MEM_RELEASE);
        throw std::runtime_error("Cannot protect Studio code trampoline");
    }
    FlushInstructionCache(GetCurrentProcess(), memory, bytes.size());
    return memory;
}

// All changes or none in one pause: it takes several calls for every thread,
// each of which Wine sends to the one server of all its programs.
static void ReplaceCode(const std::vector<Change>& changes) {
    std::vector<DWORD> previous(changes.size());
    std::size_t writable = 0;
    DWORD ignored = 0;
    PausedThreads threads;
    if (threads.Pause(changes))
        while (writable < changes.size() && VirtualProtect(reinterpret_cast<void*>(changes[writable].address),
                changes[writable].bytes.size(), PAGE_EXECUTE_READWRITE, &previous[writable])) ++writable;
    const bool wrote = writable == changes.size();
    bool restored = true;
    while (writable) {
        const auto& [address, bytes] = changes[--writable];
        const auto destination = reinterpret_cast<void*>(address);
        if (wrote) std::memcpy(destination, bytes.data(), bytes.size());
        restored &= VirtualProtect(destination, bytes.size(), previous[writable], &ignored) != 0;
        FlushInstructionCache(GetCurrentProcess(), destination, bytes.size());
    }
    threads.Resume();
    if (!wrote || !restored) throw std::runtime_error("Cannot replace Studio code");
}
}
