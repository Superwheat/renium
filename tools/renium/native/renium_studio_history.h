// Registered Renium cancellations restore voxels explicitly. All other history
// operations, including another DataModel's undo during a callback, retain the
// engine's normal voxel playback. Studio can migrate a suspended history call
// to another thread; cancellation ownership belongs to that history object.
#pragma once
#include <array>
#include <atomic>
#include <cstring>
#include <functional>
#include <memory>
#include <mutex>
#include <optional>
#include <stdexcept>
#include <string>
#include <unordered_map>
#include <vector>
#if defined(_WIN32)
#include <TlHelp32.h>
#else
#include <libkern/OSCacheControl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <dlfcn.h>
#include "renium_signed_code_macos.h"
#endif

namespace renium_history {
struct Binding {
    std::uintptr_t descriptor, table, memberOffset, finish, voxelUndo;
    std::uint32_t prefixSize, playbackOffset;
    unsigned char prefix[32];
};
static_assert(sizeof(Binding) == 80);
inline constexpr const char* kInitToken = "__ReniumInit";
inline constexpr const char* kPauseToken = "__ReniumPause";
inline constexpr const char* kResumeToken = "__ReniumResume";
inline constexpr const char* kSyntheticPrefix = "__RTx:";
using Options = std::optional<std::shared_ptr<const void>>;
// Nontrivial by-value arguments are indirect on the supported native ABIs.
// Preserve those exact argument objects and their destruction responsibility:
// making a new helper-owned string changes the allocator seen by Studio.
using Finish = void (*)(void*, std::string*, std::uint32_t, Options*);
using VoxelUndo = void (*)(void*, bool);

// The engine uses MSVC/libc++ shared ownership on the respective platforms.
// Keep only its control block alive, so a registration cannot pin a closed place.
struct WeakOwner {
    void* owner;
    explicit WeakOwner(void* value) : owner(value) {
#if defined(_WIN32)
        InterlockedIncrement(reinterpret_cast<volatile long*>(static_cast<unsigned char*>(owner) + 12));
#else
        static_cast<std::__shared_weak_count*>(owner)->__add_weak();
#endif
    }
    bool Alive() const {
#if defined(_WIN32)
        return InterlockedCompareExchange(reinterpret_cast<volatile long*>(static_cast<unsigned char*>(owner) + 8), 0, 0) > 0;
#else
        return static_cast<std::__shared_weak_count*>(owner)->use_count() > 0;
#endif
    }
    ~WeakOwner() {
#if defined(_WIN32)
        if (InterlockedDecrement(reinterpret_cast<volatile long*>(static_cast<unsigned char*>(owner) + 12)) == 0)
            reinterpret_cast<void (*)(void*)>((*reinterpret_cast<void***>(owner))[1])(owner);
#else
        // libc++ also has a virtual deleter lookup. Use its release operation
        // instead of assuming a vtable slot for control-block destruction.
        static_cast<std::__shared_weak_count*>(owner)->__release_weak();
#endif
    }
};

struct Registration {
    void* history;
    std::uintptr_t model;
    std::shared_ptr<WeakOwner> modelOwner;
    // A successful native Terrain write supplies its exact restoration here.
    std::function<void()> rollbackTerrain;
    std::function<void()> checkTerrain;
    bool terrainWritten = false;
    std::shared_ptr<void> preparedTerrain;
};
struct SuppressState {
    std::size_t depth = 0;
    unsigned char savedPlayback = 0;
};
struct ModelHistory {
    void* history;
    std::shared_ptr<WeakOwner> modelOwner;
};
static std::mutex registrationsMutex;
static std::mutex installationMutex;
static std::mutex suppressMutex;
static std::unordered_map<std::string, Registration> registrations;
static std::unordered_map<std::uintptr_t, ModelHistory> modelHistories;
static std::unordered_map<void*, SuppressState> suppressedHistories;
#if defined(_WIN32)
#define RENIUM_HISTORY_EXPORT __declspec(dllexport)
#else
#define RENIUM_HISTORY_EXPORT __attribute__((visibility("default")))
#endif
// Read-only host probes can certify the exact generation and original engine
// binding even after the reflection slot points into this helper.
extern "C" RENIUM_HISTORY_EXPORT const std::uint32_t ReniumHistoryAbiVersion = 2;
extern "C" RENIUM_HISTORY_EXPORT Binding ReniumHistoryBinding{};
static Binding& installed = ReniumHistoryBinding;
static Finish originalFinish = nullptr;
static VoxelUndo originalVoxelUndo = nullptr;
static std::mutex playbackMutex;
static std::unordered_map<void*, std::size_t> cancellingHistories;

struct CancellationScope {
    void* history;
    explicit CancellationScope(void* current) : history(current) {
        if (history) { std::lock_guard lock(playbackMutex); ++cancellingHistories[history]; }
    }
    ~CancellationScope() {
        if (history) {
            std::lock_guard lock(playbackMutex);
            const auto found = cancellingHistories.find(history);
            if (--found->second == 0) cancellingHistories.erase(found);
        }
    }
};

static bool HasPlaybackOffset() {
    return installed.playbackOffset >= 0x80 && installed.playbackOffset < 0x800;
}

static void SuppressEnter(void* history) {
    if (!history || !HasPlaybackOffset()) return;
    std::lock_guard lock(suppressMutex);
    auto& state = suppressedHistories[history];
    if (state.depth == 0) {
        auto* flag = static_cast<unsigned char*>(history) + installed.playbackOffset;
        state.savedPlayback = *flag;
        *flag = 1;
    }
    ++state.depth;
}

static void SuppressExit(void* history) {
    if (!history || !HasPlaybackOffset()) return;
    std::lock_guard lock(suppressMutex);
    const auto found = suppressedHistories.find(history);
    if (found == suppressedHistories.end()) return;
    if (--found->second.depth == 0) {
        auto* flag = static_cast<unsigned char*>(history) + installed.playbackOffset;
        *flag = found->second.savedPlayback;
        suppressedHistories.erase(found);
    }
}

static void* HistoryForModel(std::uintptr_t model) {
    std::lock_guard lock(registrationsMutex);
    const auto found = modelHistories.find(model);
    if (found != modelHistories.end() && found->second.modelOwner->Alive())
        return found->second.history;
    return nullptr;
}

struct SuppressionGuard {
    void* history;
    explicit SuppressionGuard(void* value) : history(value) { SuppressEnter(history); }
    ~SuppressionGuard() { SuppressExit(history); }
    SuppressionGuard(const SuppressionGuard&) = delete;
    SuppressionGuard& operator=(const SuppressionGuard&) = delete;
};

static bool SameHookBinding(const Binding& left, const Binding& right) {
    return left.descriptor == right.descriptor
        && left.table == right.table
        && left.memberOffset == right.memberOffset
        && left.finish == right.finish
        && left.voxelUndo == right.voxelUndo
        && left.prefixSize == right.prefixSize
        && std::memcmp(left.prefix, right.prefix, sizeof(left.prefix)) == 0;
}

static void Prune() {
    std::vector<Registration> expired;
    std::vector<ModelHistory> expiredModels;
    std::vector<void*> deadHistories;
    {
        std::lock_guard lock(registrationsMutex);
        for (auto it = registrations.begin(); it != registrations.end();) {
            if (!it->second.modelOwner->Alive()) {
                expired.push_back(std::move(it->second));
                it = registrations.erase(it);
            } else ++it;
        }
        for (auto it = modelHistories.begin(); it != modelHistories.end();) {
            if (!it->second.modelOwner->Alive()) {
                deadHistories.push_back(it->second.history);
                expiredModels.push_back(std::move(it->second));
                it = modelHistories.erase(it);
            } else ++it;
        }
    }
    if (!deadHistories.empty()) {
        std::lock_guard lock(suppressMutex);
        for (void* history : deadHistories) suppressedHistories.erase(history);
    }
    // Releasing an engine object can run callbacks; never do it under our lock.
}

extern "C" RENIUM_HISTORY_EXPORT bool ReniumHistoryHasRegistrations() {
    Prune();
    std::lock_guard lock(registrationsMutex);
    return !registrations.empty();
}

static Finish CertifiedPredecessor(std::uintptr_t current, const Binding& binding) {
#if defined(_WIN32)
    HMODULE module = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(current), &module)) return nullptr;
    const auto symbol = [module](const char* name) { return reinterpret_cast<void*>(GetProcAddress(module, name)); };
#else
    Dl_info info{};
    if (!dladdr(reinterpret_cast<void*>(current), &info) || !info.dli_fname) return nullptr;
    void* module = dlopen(info.dli_fname, RTLD_LAZY | RTLD_NOLOAD);
    if (!module) return nullptr;
    struct Close { void* module; ~Close() { dlclose(module); } } close{module};
    const auto symbol = [module](const char* name) { return dlsym(module, name); };
#endif
    const auto version = static_cast<const std::uint32_t*>(symbol("ReniumHistoryAbiVersion"));
    const auto previous = static_cast<const Binding*>(symbol("ReniumHistoryBinding"));
    const auto hook = symbol("ReniumHistoryFinish");
    const auto active = reinterpret_cast<bool (*)()>(symbol("ReniumHistoryHasRegistrations"));
    if (!version || *version != 2 || !previous || !active || reinterpret_cast<std::uintptr_t>(hook) != current
        || !SameHookBinding(*previous, binding)) return nullptr;
    // Preserve pending older-generation Terrain rollbacks. An idle predecessor
    // can be bypassed immediately, so routine reconnects do not grow a chain.
    return reinterpret_cast<Finish>(active() ? current : binding.finish);
}

static Binding GetBinding() {
    Prune();
    std::lock_guard lock(installationMutex);
    return originalFinish ? installed : Binding{};
}

static void UndoVoxels(void* entry, bool backwards) {
    void* history = nullptr;
    std::memcpy(&history, entry, sizeof(history));
    {
        std::lock_guard lock(playbackMutex);
        if (cancellingHistories.contains(history)) return;
    }
    originalVoxelUndo(entry, backwards);
}

extern "C" RENIUM_HISTORY_EXPORT void ReniumHistoryFinish(void* history, std::string* engineToken, std::uint32_t operation, Options* options) {
    const bool noOptions = !options || !options->has_value();
    if (noOptions && engineToken) {
        if (*engineToken == kPauseToken) {
            SuppressEnter(history);
            return;
        }
        if (*engineToken == kResumeToken) {
            SuppressExit(history);
            return;
        }
    }
    const std::string token(*engineToken);
    const bool synthetic = noOptions && token.rfind(kSyntheticPrefix, 0) == 0;
    std::optional<Registration> registration;
    {
        std::lock_guard lock(registrationsMutex);
        const auto found = registrations.find(token);
        if (found != registrations.end() && found->second.history == history && found->second.modelOwner->Alive())
            registration = found->second;
    }
    // A rejected commit has not reached the engine. Retain the restoration
    // until the caller cancels the still-open recording.
    if (registration && operation != 0 && registration->terrainWritten && registration->checkTerrain)
        registration->checkTerrain();
    struct Erase {
        std::string token;
        bool armed;
        ~Erase() {
            if (!armed) return;
            std::lock_guard lock(registrationsMutex);
            registrations.erase(token);
        }
    } erase{token, registration.has_value()};
    if (synthetic) {
        if (registration && operation == 0 && registration->rollbackTerrain) {
            SuppressionGuard suppress(history);
            registration->rollbackTerrain();
        }
        return;
    }
    {
        // Skipping the engine's voxel playback is only an optimization; the
        // explicit restoration below is the final voxel state either way.
        CancellationScope scope(registration && operation == 0 && originalVoxelUndo ? history : nullptr);
        originalFinish(history, engineToken, operation, options);
    }
    if (registration && operation == 0 && registration->rollbackTerrain)
        registration->rollbackTerrain();
}

// Installation runs on the DataModel thread. Pause other threads only for the
// code replacement, after allocation, and restore protection before resuming.
class PausedThreads {
#if defined(_WIN32)
    std::vector<HANDLE> threads;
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
        if (snapshot == INVALID_HANDLE_VALUE) throw std::runtime_error("Cannot inspect Studio threads for history installation");
        THREADENTRY32 entry{};
        entry.dwSize = sizeof(entry);
        if (Thread32First(snapshot, &entry)) do {
            if (entry.th32OwnerProcessID == GetCurrentProcessId() && entry.th32ThreadID != GetCurrentThreadId()) {
                const auto thread = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, FALSE, entry.th32ThreadID);
                if (thread) threads.push_back(thread);
                else if (GetLastError() != ERROR_INVALID_PARAMETER) inspectable = false;
            }
        } while (Thread32Next(snapshot, &entry));
        CloseHandle(snapshot);
#else
        if (task_threads(mach_task_self(), &threads, &count) != KERN_SUCCESS)
            throw std::runtime_error("Cannot inspect Studio threads for history installation");
#endif
    }
    bool Pause(std::uintptr_t address, std::size_t size) {
        if (!inspectable) return false;
#if defined(_WIN32)
        for (; paused < threads.size(); ++paused)
            if (SuspendThread(threads[paused]) == static_cast<DWORD>(-1)) return false;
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
            if (!GetThreadContext(threads[i], &context)) return false;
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
            if (pc >= address && pc - address < size) return false;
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

static void* Trampoline(const Binding& binding) {
    auto bytes = std::vector<unsigned char>(binding.prefix, binding.prefix + binding.prefixSize);
    const auto jump = Jump(binding.voxelUndo + binding.prefixSize);
    bytes.insert(bytes.end(), jump.begin(), jump.end());
#if defined(_WIN32)
    void* memory = VirtualAlloc(nullptr, bytes.size(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    if (!memory) throw std::runtime_error("Cannot allocate Studio history trampoline");
    std::memcpy(memory, bytes.data(), bytes.size());
    DWORD previous = 0;
    if (!VirtualProtect(memory, bytes.size(), PAGE_EXECUTE_READ, &previous)) {
        VirtualFree(memory, 0, MEM_RELEASE);
        throw std::runtime_error("Cannot protect Studio history trampoline");
    }
    FlushInstructionCache(GetCurrentProcess(), memory, bytes.size());
#else
    ReniumSignedCode signedCode(bytes);
    void* memory = signedCode.Map(nullptr);
    if (memory == MAP_FAILED) throw std::runtime_error("Cannot allocate Studio history trampoline");
    sys_icache_invalidate(memory, bytes.size());
#endif
    return memory;
}

static void ReplaceCode(std::uintptr_t address, const std::vector<unsigned char>& bytes) {
#if defined(_WIN32)
    PausedThreads threads;
    const auto destination = reinterpret_cast<void*>(address);
    DWORD previous = 0, ignored = 0;
    bool wrote = false, restored = false;
    if (threads.Pause(address, bytes.size()) && VirtualProtect(destination, bytes.size(), PAGE_EXECUTE_READWRITE, &previous)) {
        std::memcpy(destination, bytes.data(), bytes.size());
        wrote = true;
        restored = VirtualProtect(destination, bytes.size(), previous, &ignored) != 0;
        FlushInstructionCache(GetCurrentProcess(), destination, bytes.size());
    }
#else
    const auto pageSize = static_cast<std::uintptr_t>(sysconf(_SC_PAGESIZE));
    const auto page = address & ~(pageSize - 1);
    const auto size = ((address + bytes.size() + pageSize - 1) & ~(pageSize - 1)) - page;
    std::vector<unsigned char> replacement(size);
    std::memcpy(replacement.data(), reinterpret_cast<const void*>(page), size);
    std::memcpy(replacement.data() + address - page, bytes.data(), bytes.size());
    ReniumSignedCode signedCode(replacement);
    PausedThreads threads;
    bool wrote = false;
    const bool paused = threads.Pause(address, bytes.size());
    int mappingError = 0;
    if (paused) {
        wrote = signedCode.Map(reinterpret_cast<void*>(page)) != MAP_FAILED;
        if (!wrote) mappingError = errno;
        if (wrote) sys_icache_invalidate(reinterpret_cast<void*>(page), size);
    }
    const bool restored = wrote;
    threads.Resume();
    if (!paused) throw std::runtime_error("Cannot pause live Studio threads for native code replacement");
    if (!wrote) throw std::runtime_error("Cannot map signed Studio code page: " + std::to_string(mappingError));
#endif
    threads.Resume();
    if (!wrote || !restored) throw std::runtime_error("Cannot install Studio Terrain history playback hook");
}

template<class Read>
static void Register(const Binding& binding, void* history, std::uintptr_t model, void* modelOwner, std::string token, Read read) {
    Prune();
    std::lock_guard installationLock(installationMutex);
    if (token.empty() || token.size() > 256 || binding.memberOffset < 8 || binding.memberOffset > 65520 ||
        binding.memberOffset % 8 ||
        (binding.playbackOffset && (binding.playbackOffset < 0x80 || binding.playbackOffset >= 0x800)) ||
        (binding.voxelUndo && (binding.prefixSize < Jump(0).size() || binding.prefixSize > sizeof(binding.prefix))))
        throw std::runtime_error("Invalid Studio history binding");
    if (!originalFinish) {
        std::uintptr_t value = 0;
        Finish forward = reinterpret_cast<Finish>(binding.finish);
        std::array<unsigned char, 32> prefix{};
        if (!read(binding.descriptor, &value, sizeof(value)) || value != binding.table ||
            !read(binding.descriptor + binding.memberOffset, &value, sizeof(value)) ||
            (value != binding.finish && !(forward = CertifiedPredecessor(value, binding))) ||
#if !defined(_WIN32)
            !read(binding.descriptor + binding.memberOffset + 8, &value, sizeof(value)) || value != 0 ||
#endif
            (binding.voxelUndo && (!read(binding.voxelUndo, prefix.data(), binding.prefixSize) ||
                                   std::memcmp(prefix.data(), binding.prefix, binding.prefixSize) != 0)))
            throw std::runtime_error("Studio history code changed before installation");
        installed = binding;
        if (binding.voxelUndo) {
            auto jump = Jump(reinterpret_cast<std::uintptr_t>(&UndoVoxels));
            // The resolver supplies whole, position-independent prologue instructions.
            jump.resize(binding.prefixSize, 0);
            originalVoxelUndo = reinterpret_cast<VoxelUndo>(Trampoline(binding));
            ReplaceCode(binding.voxelUndo, jump);
        }
        originalFinish = forward;
        std::atomic_ref<std::uintptr_t>(*reinterpret_cast<std::uintptr_t*>(binding.descriptor + binding.memberOffset))
            .store(reinterpret_cast<std::uintptr_t>(&ReniumHistoryFinish), std::memory_order_release);
    } else if (binding.descriptor != installed.descriptor || binding.voxelUndo != installed.voxelUndo) {
        throw std::runtime_error("Studio history registration targets another engine binding");
    } else if (!installed.playbackOffset && binding.playbackOffset) {
        installed.playbackOffset = binding.playbackOffset;
    }
    std::lock_guard lock(registrationsMutex);
    auto owner = std::make_shared<WeakOwner>(modelOwner);
    modelHistories[model] = ModelHistory{history, owner};
    if (token == kInitToken) return;
    const auto result = registrations.emplace(std::move(token), Registration{history, model, std::move(owner), {}, {}, false, {}});
    if (!result.second && result.first->second.history != history)
        throw std::runtime_error("Studio history token is already registered");
}
}
