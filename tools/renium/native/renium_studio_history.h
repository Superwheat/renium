// While Renium writes, Studio's history hears of every change as it hears of a
// teammate's: it learns the new instances and values, so that a person's own
// change to them can be undone, and makes no step.
#pragma once
#include <algorithm>
#include <array>
#include <atomic>
#include <cstring>
#include <exception>
#include <functional>
#include <list>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <stdexcept>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>
#if !defined(_WIN32)
#include <dlfcn.h>
#endif

namespace renium_history {
// A table through which Studio tells the history of changes: where the history
// holds it, its size, and the slots that ask whose a change is. Zero is none.
// The first slot of the first table hears of values, the second table of voxels.
struct Listener { std::uint16_t offset; std::uint8_t slots, told[5]; };
struct Binding {
    std::uintptr_t descriptor, table, memberOffset, finish;
    // Older helpers replace code here unless it is zero, and suppress through
    // the flag at playbackOffset.
    std::uintptr_t unused;
    std::uint32_t teammate, playbackOffset;
    // Answers with the place that says whose the changes of this thread are.
    std::uintptr_t author;
    Listener listeners[2];
    // Where the history has its steps, and the one an open recording fills.
    std::uint16_t steps, recording;
};
static_assert(sizeof(Binding) == 80);
inline constexpr const char* kInitToken = "__ReniumInit";
inline constexpr const char* kPauseToken = "__ReniumPause";
inline constexpr const char* kResumeToken = "__ReniumResume";
inline constexpr const char* kMarkPrefix = "__ReniumMark:";
// Refused while somebody plays in this Studio.
inline constexpr const char* kPlaysToken = "__ReniumPlays";
inline bool (*somebodyPlays)() = nullptr;
inline constexpr const char* kSyntheticPrefix = "__RTx:";
inline constexpr const char* kEndReadPrefix = "__ReniumEndRead:";
using Options = std::optional<std::shared_ptr<const void>>;
// Nontrivial by-value arguments are indirect on the supported native ABIs.
// Preserve those exact argument objects and their destruction responsibility:
// making a new helper-owned string changes the allocator seen by Studio.
using Finish = void (*)(void*, std::string*, std::uint32_t, Options*);
using Told = void (*)(void*, void*, void*, void*, void*, void*);

// What a step keeps of an instance. One that is new in it (1), or that was there
// before the first change (4), keeps its parent apart from its values.
struct Kept {
    void* history;
    std::shared_ptr<void> instance;
    std::uint32_t state;
    std::shared_ptr<void> parent;
    std::map<const void*, void*> values;
};
using Step = std::unordered_map<const void*, Kept>;
struct Steps {
    std::list<Step*> all;
    std::list<Step*>::iterator undone;
};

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
    // What Renium wrote itself is no part of the recording, so a cancelled one
    // sets it back through these, the last first.
    std::vector<std::function<void()>> undo;
    std::function<void()> checkTerrain;
    bool terrainWritten = false;
    std::shared_ptr<void> preparedTerrain;
    // Ends the native read of the push and tells what it has made.
    std::function<const std::string&()> endRead{};
};
// The engine's table and the copy that stands in for it, with the two words
// before a table that say its type.
struct Shadow {
    std::uintptr_t table = 0;
    std::vector<std::uintptr_t> entries;
};
struct ModelHistory {
    void* history;
    std::shared_ptr<WeakOwner> modelOwner;
};
static std::mutex registrationsMutex;
static std::mutex installationMutex;
static std::mutex suppressMutex;
static std::unordered_map<std::string, Registration> registrations;
static std::unordered_set<std::string> endedReads;
static std::unordered_map<std::uintptr_t, ModelHistory> modelHistories;
static std::unordered_map<void*, std::size_t> suppressedHistories;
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
static Shadow shadows[2];
static Told told[2][5]{};

template<class T>
struct Meanwhile {
    T& place;
    T own;
    Meanwhile(T& place, T value) : place(place), own(std::exchange(place, value)) {}
    ~Meanwhile() { place = own; }
};

// Studio looks for the last step that holds what changed. One the user has
// undone is no part of the place, so it is out of the list for that long.
struct AppliedSteps {
    Steps& steps;
    std::list<Step*> undone;
    explicit AppliedSteps(Steps& steps) : steps(steps) {
        undone.splice(undone.end(), steps.all, steps.undone, steps.all.end());
    }
    ~AppliedSteps() { steps.all.splice(steps.all.end(), undone); }
};

// Studio does not see that a step keeps a parent apart, so a teammate's move
// reaches none.
static Step* StepWithParent(Steps& steps, const void* instance, const void* property) {
    if (**reinterpret_cast<std::string* const*>(static_cast<const unsigned char*>(property) + 8) != "Parent") return nullptr;
    for (auto step = steps.all.rbegin(); step != steps.all.rend(); ++step) {
        const auto kept = (*step)->find(instance);
        if (kept != (*step)->end() && (kept->second.state == 1 || kept->second.state == 4 || kept->second.values.contains(property)))
            return *step;
    }
    return nullptr;
}

template<std::size_t Listener, std::size_t Index>
static void TellAsTeammate(void* self, void* a, void* b, void* c, void* d, void* e) {
    auto* history = static_cast<unsigned char*>(self) - installed.listeners[Listener].offset;
    auto& steps = *reinterpret_cast<Steps*>(history + installed.steps);
    std::optional<AppliedSteps> applied;
    if constexpr (Listener == 1 || Index == 0) applied.emplace(steps);
    if constexpr (Listener == 0 && Index == 0) {
        if (auto* step = StepWithParent(steps, *static_cast<void**>(a), b)) {
            Meanwhile recording(*reinterpret_cast<Step**>(history + installed.recording), step);
            return told[Listener][Index](self, a, b, c, d, e);
        }
    }
    Meanwhile author(*reinterpret_cast<std::uint32_t* (*)()>(installed.author)(), installed.teammate);
    told[Listener][Index](self, a, b, c, d, e);
}

template<std::size_t... Slot>
static constexpr std::array<Told, sizeof...(Slot)> Tellers(std::index_sequence<Slot...>) {
    return {&TellAsTeammate<Slot / 5, Slot % 5>...};
}
static constexpr auto tellers = Tellers(std::make_index_sequence<10>{});

// Whether the history keeps its steps the way Steps says. One that is switched
// off has none.
static bool Understood(const Steps& steps) {
    auto step = steps.all.begin();
    while (step != steps.all.end() && step != steps.undone) ++step;
    if (step != steps.undone) return false;
    if (steps.all.empty()) return true;
    const auto& first = *steps.all.front();
    return first.empty() || (first.begin()->second.instance.get() == first.begin()->first
        && first.begin()->second.state >= 1 && first.begin()->second.state <= 4);
}

static void UseShadows(void* history, bool use) {
    for (std::size_t index = 0; index < 2; ++index) {
        auto& shadow = shadows[index];
        if (!shadow.table) continue;
        const auto copy = reinterpret_cast<std::uintptr_t>(shadow.entries.data() + 2);
        auto* held = reinterpret_cast<std::uintptr_t*>(static_cast<unsigned char*>(history) + installed.listeners[index].offset);
        if (*held == (use ? shadow.table : copy)) *held = use ? copy : shadow.table;
    }
}

static void SuppressEnter(void* history) {
    if (!history) return;
    std::lock_guard lock(suppressMutex);
    if (++suppressedHistories[history] == 1) UseShadows(history, true);
}

static void SuppressExit(void* history) {
    if (!history) return;
    std::lock_guard lock(suppressMutex);
    const auto found = suppressedHistories.find(history);
    if (found == suppressedHistories.end() || --found->second) return;
    UseShadows(history, false);
    suppressedHistories.erase(found);
}

static void* HistoryForModel(std::uintptr_t model) {
    std::lock_guard lock(registrationsMutex);
    const auto found = modelHistories.find(model);
    if (found != modelHistories.end() && found->second.modelOwner->Alive())
        return found->second.history;
    return nullptr;
}

static Registration* Registered(std::uintptr_t model, const std::string& token) {
    auto found = registrations.find(token);
    if (found == registrations.end()) {
        const auto known = modelHistories.find(model);
        if (token.rfind(kSyntheticPrefix, 0) != 0 || known == modelHistories.end() || !known->second.modelOwner->Alive()) return nullptr;
        found = registrations.emplace(token,
            Registration{known->second.history, model, known->second.modelOwner, {}, {}, false, {}}).first;
    }
    return found->second.model == model ? &found->second : nullptr;
}

static void KeepUndo(std::uintptr_t model, const std::string& token, std::function<void()> undo) {
    std::lock_guard lock(registrationsMutex);
    if (auto* push = Registered(model, token)) push->undo.push_back(std::move(undo));
}

[[maybe_unused]] static void KeepRead(std::uintptr_t model, const std::string& token, std::function<const std::string&()> endRead) {
    std::lock_guard lock(registrationsMutex);
    auto* push = endedReads.contains(token) ? nullptr : Registered(model, token);
    if (!push) throw std::runtime_error("The push of this read has ended");
    push->endRead = std::move(endRead);
}

// Studio passes text on from here only as an error, and not more than a million
// characters of it, so the plugin asks for one part after the other.
[[noreturn]] static void EndRead(const std::string& asked) {
    const auto split = asked.rfind(':');
    const auto token = asked.substr(0, split);
    std::function<const std::string&()> endRead;
    {
        std::lock_guard lock(registrationsMutex);
        endedReads.insert(token);
        if (const auto found = registrations.find(token); found != registrations.end()) endRead = found->second.endRead;
    }
    const std::string nothing;
    const auto& made = endRead ? endRead() : nothing;
    throw std::runtime_error("ReniumRead:" + made.substr(std::min<std::size_t>(made.size(), std::stoull(asked.substr(split + 1))), 900000));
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
        && left.finish == right.finish;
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

// Studio asks whether to save a place by one byte of its model: 0 once it was
// saved, and 1 from the next change on. Which byte that is shows by itself, as
// two changes leave it at 1, where they would leave a count at 2. So a change
// that Renium takes back can leave the place as it was, saved or not.
struct Mark {
    std::array<unsigned char, 2048> before{};
    std::size_t found = 0, known = 0;
    bool changed = true;
};
static Mark mark;
static std::function<bool(std::uintptr_t, void*, std::size_t)> readModel;

// "take" and then "find" after two changes, "prove" after two more, "keep"
// before a change and "back" after it. "ask" tells as an error.
static void UseMark(void* history, const std::string& what) {
    std::uintptr_t model = 0;
    {
        std::lock_guard lock(registrationsMutex);
        for (const auto& [address, one] : modelHistories)
            if (one.history == history && one.modelOwner->Alive()) model = address;
    }
    if (!model) throw std::runtime_error("The place of this history is not known");
    auto* const bytes = reinterpret_cast<unsigned char*>(model);
    if (what == "take") {
        mark = {};
        if (!readModel(model, mark.before.data(), mark.before.size())) throw std::runtime_error("The place cannot be read");
    } else if (what == "find") {
        decltype(mark.before) now;
        if (!readModel(model, now.data(), now.size())) throw std::runtime_error("The place cannot be read");
        std::size_t fitting = 0;
        for (std::size_t at = 1; at < now.size(); ++at)
            if (!mark.before[at] && now[at] == 1) mark.found = at, ++fitting;
        if (fitting != 1) throw std::runtime_error(std::to_string(fitting) + " bytes could be the mark");
        bytes[mark.found] = 0;
    } else if (what == "prove") {
        if (!mark.found || bytes[mark.found] != 1) throw std::runtime_error("That byte is not the mark");
        bytes[mark.known = mark.found] = 0;
    } else if (!mark.known) {
        throw std::runtime_error("unknown");
    } else if (what == "keep") {
        mark.changed = bytes[mark.known];
    } else if (what == "back") {
        if (!mark.changed) bytes[mark.known] = 0;
    } else {
        throw std::runtime_error(bytes[mark.known] ? "changed" : "saved");
    }
}

static Binding GetBinding() {
    Prune();
    std::lock_guard lock(installationMutex);
    return originalFinish ? installed : Binding{};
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
        if (*engineToken == kPlaysToken) {
            if (!somebodyPlays || somebodyPlays()) throw std::runtime_error("somebody plays");
            return;
        }
        if (engineToken->rfind(kMarkPrefix, 0) == 0) return UseMark(history, engineToken->substr(std::strlen(kMarkPrefix)));
        if (engineToken->rfind(kEndReadPrefix, 0) == 0) EndRead(engineToken->substr(std::strlen(kEndReadPrefix)));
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
    if (!synthetic) originalFinish(history, engineToken, operation, options);
    if (!registration || operation != 0) return;
    SuppressionGuard suppress(history);
    std::exception_ptr failed;
    for (auto undo = registration->undo.rbegin(); undo != registration->undo.rend(); ++undo) {
        try { (*undo)(); }
        catch (...) { if (!failed) failed = std::current_exception(); }
    }
    if (failed) std::rethrow_exception(failed);
}

template<class Read>
static void Register(const Binding& binding, void* history, std::uintptr_t model, void* modelOwner, std::string token, Read read) {
    Prune();
    std::lock_guard installationLock(installationMutex);
    if (token.empty() || token.size() > 256 || binding.memberOffset < 8 || binding.memberOffset > 65520 ||
        binding.memberOffset % 8 || binding.unused || !binding.author)
        throw std::runtime_error("Invalid Studio history binding");
    if (!originalFinish) {
        std::uintptr_t value = 0;
        Finish forward = reinterpret_cast<Finish>(binding.finish);
        if (!read(binding.descriptor, &value, sizeof(value)) || value != binding.table ||
            !read(binding.descriptor + binding.memberOffset, &value, sizeof(value)) ||
            (value != binding.finish && !(forward = CertifiedPredecessor(value, binding)))
#if !defined(_WIN32)
            || !read(binding.descriptor + binding.memberOffset + 8, &value, sizeof(value)) || value != 0
#endif
            ) throw std::runtime_error("Studio history code changed before installation");
        if (!Understood(*reinterpret_cast<Steps*>(static_cast<unsigned char*>(history) + binding.steps)))
            throw std::runtime_error("Studio's history keeps its steps another way");
        for (std::size_t index = 0; index < 2; ++index) {
            const auto& listener = binding.listeners[index];
            if (!listener.slots) continue;
            auto& shadow = shadows[index];
            shadow.entries.resize(listener.slots + 2);
            if (listener.offset % 8 || !read(reinterpret_cast<std::uintptr_t>(history) + listener.offset, &value, sizeof(value)) ||
                !read(value - 16, shadow.entries.data(), shadow.entries.size() * 8))
                throw std::runtime_error("Cannot copy Studio's history listener");
            for (std::size_t slot = 0; slot < 5; ++slot) {
                if (!listener.told[slot]) continue;
                if (listener.told[slot] >= listener.slots) throw std::runtime_error("Invalid Studio history listener");
                auto& entry = shadow.entries[2 + listener.told[slot]];
                told[index][slot] = reinterpret_cast<Told>(entry);
                entry = reinterpret_cast<std::uintptr_t>(tellers[index * 5 + slot]);
            }
            shadow.table = value;
        }
        installed = binding;
        originalFinish = forward;
        std::atomic_ref<std::uintptr_t>(*reinterpret_cast<std::uintptr_t*>(binding.descriptor + binding.memberOffset))
            .store(reinterpret_cast<std::uintptr_t>(&ReniumHistoryFinish), std::memory_order_release);
    } else if (binding.descriptor != installed.descriptor) {
        throw std::runtime_error("Studio history registration targets another engine binding");
    }
    readModel = read;
    std::lock_guard lock(registrationsMutex);
    auto owner = std::make_shared<WeakOwner>(modelOwner);
    modelHistories[model] = ModelHistory{history, owner};
    if (token == kInitToken) return;
    const auto result = registrations.emplace(std::move(token), Registration{history, model, std::move(owner), {}, {}, false, {}});
    if (!result.second && result.first->second.history != history)
        throw std::runtime_error("Studio history token is already registered");
}
}
