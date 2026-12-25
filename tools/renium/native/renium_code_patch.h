#pragma once
#include <cstdint>
#include <cstring>
#include <stdexcept>
#include <string>
#include <vector>
#if defined(_WIN32)
#include <TlHelp32.h>
#else
#include <libkern/OSCacheControl.h>
#include <pthread.h>
#include <sys/mman.h>
#include <unistd.h>
#include "renium_signed_code_macos.h"
#endif

namespace renium_code {
struct Change {
    std::uintptr_t address;
    std::vector<unsigned char> bytes;
};

// Pause other threads only for the code replacement, after allocation, and
// restore protection before resuming.
class PausedThreads {
#if defined(_WIN32)
    std::vector<HANDLE> threads;
    // A worker can end after the snapshot named it. While it does, Windows
    // refuses to pause it and does not call it ended yet.
    static bool Ended(HANDLE thread) { return WaitForSingleObject(thread, 1'000) == WAIT_OBJECT_0; }
#else
    thread_act_array_t threads = nullptr;
    mach_msg_type_number_t count = 0;
    thread_t current = pthread_mach_thread_np(pthread_self());
    static bool RetireEnded(thread_t& thread, kern_return_t result) {
        mach_port_type_t type = 0;
        // These retained rights came from task_threads for our own task.
        // XNU returns INVALID_ARGUMENT once an ended pthread's control port
        // no longer converts to a thread, before it becomes a dead name.
        if (result != KERN_TERMINATED && result != KERN_INVALID_ARGUMENT
            && (mach_port_type(mach_task_self(), thread, &type) != KERN_SUCCESS
                || !(type & MACH_PORT_TYPE_DEAD_NAME))) return false;
        mach_port_deallocate(mach_task_self(), thread);
        thread = MACH_PORT_NULL;
        return true;
    }
#endif
    std::size_t paused = 0;
    bool inspectable = true;
public:
    PausedThreads() {
#if defined(_WIN32)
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
#else
        if (task_threads(mach_task_self(), &threads, &count) != KERN_SUCCESS)
            throw std::runtime_error("Cannot inspect Studio threads for code installation");
#endif
    }
    bool Pause(const std::vector<Change>& changes) {
        if (!inspectable) return false;
#if defined(_WIN32)
        for (; paused < threads.size(); ++paused)
            if (SuspendThread(threads[paused]) == static_cast<DWORD>(-1) && !Ended(threads[paused])) return false;
#else
        for (; paused < count; ++paused) {
            if (!threads[paused] || threads[paused] == current) continue;
            const auto result = thread_suspend(threads[paused]);
            // A worker can finish after task_threads retained its port. Only
            // a kernel-confirmed ended thread may be omitted from the pause.
            if (result != KERN_SUCCESS && !RetireEnded(threads[paused], result)) return false;
        }
#endif
        for (std::size_t i = 0; i < paused; ++i) {
            std::uintptr_t pc = 0;
#if defined(_WIN32)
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
#elif defined(__aarch64__)
            if (!threads[i] || threads[i] == current) continue;
            arm_thread_state64_t context{};
            mach_msg_type_number_t words = ARM_THREAD_STATE64_COUNT;
            const auto result = thread_get_state(threads[i], ARM_THREAD_STATE64, reinterpret_cast<thread_state_t>(&context), &words);
            if (result != KERN_SUCCESS) {
                if (RetireEnded(threads[i], result)) continue;
                return false;
            }
            pc = arm_thread_state64_get_pc(context);
#else
            if (!threads[i] || threads[i] == current) continue;
            x86_thread_state64_t context{};
            mach_msg_type_number_t words = x86_THREAD_STATE64_COUNT;
            const auto result = thread_get_state(threads[i], x86_THREAD_STATE64, reinterpret_cast<thread_state_t>(&context), &words);
            if (result != KERN_SUCCESS) {
                if (RetireEnded(threads[i], result)) continue;
                return false;
            }
            pc = context.__rip;
#endif
            for (const auto& [address, bytes] : changes)
                if (pc >= address && pc - address < bytes.size()) return false;
        }
        return true;
    }
    void Resume() {
        while (paused) {
            --paused;
#if defined(_WIN32)
            ResumeThread(threads[paused]);
#else
            if (threads[paused] && threads[paused] != current) thread_resume(threads[paused]);
#endif
        }
    }
    ~PausedThreads() {
        Resume();
#if defined(_WIN32)
        for (auto thread : threads) CloseHandle(thread);
#else
        for (mach_msg_type_number_t i = 0; i < count; ++i)
            if (threads[i]) mach_port_deallocate(mach_task_self(), threads[i]);
        if (threads) vm_deallocate(mach_task_self(), reinterpret_cast<vm_address_t>(threads), count * sizeof(thread_t));
#endif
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
#if defined(_WIN32)
    void* memory = VirtualAlloc(nullptr, bytes.size(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (!memory) throw std::runtime_error("Cannot allocate Studio code trampoline");
    std::memcpy(memory, bytes.data(), bytes.size());
    DWORD previous = 0;
    if (!VirtualProtect(memory, bytes.size(), PAGE_EXECUTE_READ, &previous)) {
        VirtualFree(memory, 0, MEM_RELEASE);
        throw std::runtime_error("Cannot protect Studio code trampoline");
    }
    FlushInstructionCache(GetCurrentProcess(), memory, bytes.size());
#else
    ReniumSignedCode signedCode(bytes);
    void* memory = signedCode.Map(nullptr);
    if (memory == MAP_FAILED) throw std::runtime_error("Cannot allocate Studio code trampoline");
    sys_icache_invalidate(memory, bytes.size());
#endif
    return memory;
}

// All changes or none in one pause: it takes several calls for every thread,
// each of which Wine sends to the one server of all its programs.
static void ReplaceCode(const std::vector<Change>& changes) {
#if defined(_WIN32)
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
#else
    for (const auto& change : changes) {
        const auto& [address, bytes] = change;
        const auto pageSize = static_cast<std::uintptr_t>(sysconf(_SC_PAGESIZE));
        const auto page = address & ~(pageSize - 1);
        const auto size = ((address + bytes.size() + pageSize - 1) & ~(pageSize - 1)) - page;
        std::vector<unsigned char> replacement(size);
        std::memcpy(replacement.data(), reinterpret_cast<const void*>(page), size);
        std::memcpy(replacement.data() + address - page, bytes.data(), bytes.size());
        ReniumSignedCode signedCode(replacement);
        PausedThreads threads;
        bool wrote = false;
        const bool paused = threads.Pause({change});
        int mappingError = 0;
        if (paused) {
            wrote = signedCode.Map(reinterpret_cast<void*>(page)) != MAP_FAILED;
            if (!wrote) mappingError = errno;
            if (wrote) sys_icache_invalidate(reinterpret_cast<void*>(page), size);
        }
        threads.Resume();
        if (!paused) throw std::runtime_error("Cannot pause live Studio threads for native code replacement");
        if (!wrote) throw std::runtime_error("Cannot map signed Studio code page: " + std::to_string(mappingError));
    }
#endif
}
}
