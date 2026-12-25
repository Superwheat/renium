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
#include "renium_code_patch.h"
#if !defined(_WIN32)
#include <dlfcn.h>
#endif

namespace renium_history {
using namespace renium_code;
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
            originalVoxelUndo = reinterpret_cast<VoxelUndo>(Trampoline(binding.voxelUndo, binding.prefix, binding.prefixSize));
            ReplaceCode({{binding.voxelUndo, jump}});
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
