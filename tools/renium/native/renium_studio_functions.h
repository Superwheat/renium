#include <array>
#include <cmath>
#include <condition_variable>
#include <mutex>
#include <unordered_map>
#include <vector>
#ifdef _WIN32
#include <Windows.h>
#include <intrin.h>
#endif

namespace renium_functions {
struct PackageFlagRefused : std::runtime_error { using std::runtime_error::runtime_error; };
struct StaleDataModel : std::runtime_error { using std::runtime_error::runtime_error; };
constexpr std::size_t MaxResponse = 65536; // Fixed property-response transport capacity.
constexpr std::uint32_t TimeoutCode = 0xE412, DetectorCode = 0xE413, SizeCode = 0xE414;
constexpr std::uint32_t PayloadCode = 0xE415, LimitCode = 0xE416, InvocationCode = 0xE417;
struct Failure : std::runtime_error {
    std::uint32_t code;
    std::uint32_t sent; // 0: not entered; 1: answer received; 2: unknown.
    Failure(std::uint32_t code, const std::string& text, std::uint32_t sent = 0) : std::runtime_error(text), code(code), sent(sent) {}
};
inline std::string TooLargeText(std::size_t size) {
    return "http-response-size: response too large (" + std::to_string(size) + " bytes; limit " + std::to_string(MaxResponse) + " bytes)";
}
// Modes: 1 and 2 are the HTTP service's yielding get and post, 3 a string
// getter, 4 the package flag, 5 DataModel.HttpPostAsync, 6 VirtualInputManager
// HandleGamepadConnect(int), 7 HandleGamepadDisconnect(int), 8
// HandleGamepadButtonInput(int, KeyCode, int), 9 HandleGamepadAxisInput(int,
// KeyCode, float, float, float) with 3 floats in the trailing payload, 10
// direct uncompressed Http::post, and 11 StudioPublishService::PublishAs(int64,
// int64, int64, bool, Variant, bool, bool) with [universeId, placeId, groupId,
// voidVariantType] in the trailing 32-byte payload and booleans in enums[0..3].
// Mode 5 names the address and the content type as its two strings and takes
// the body beside the request; `enums` then holds the live DataModel reference
// (8 bytes) and the receiver offset, and the request type is the engine's
// default.
struct Input {
    std::uint64_t descriptor, table;
    std::uint32_t field, mode;
    std::uint64_t function;
    std::uint32_t enums[3], firstSize, secondSize, reserved;
};
static_assert(sizeof(Input) == 56);
struct PostPlan {
    std::uint64_t httpCtor, httpPost, httpDtor, statusErrorVtable;
    std::uint32_t bodyOffset, sizeSlot, dataSlot, whatSlot;
};
static_assert(sizeof(PostPlan) == 48);
constexpr bool Yields(std::uint32_t mode) { return mode == 1 || mode == 2 || mode == 5 || mode == 10; }

inline std::uint32_t NativeStringContract() {
    const std::string inlineValue("abc"), heapValue(80, 'x');
    auto field = [&](const std::string& value, std::size_t at) {
        std::size_t out; std::memcpy(&out, reinterpret_cast<const char*>(&value) + at, sizeof(out)); return out;
    };
    std::size_t size = 64, capacity = 64;
    for (std::size_t at = 0; at + sizeof(std::size_t) <= sizeof(std::string); ++at) {
        if (field(inlineValue, at) == inlineValue.size() && field(heapValue, at) == heapValue.size()) {
            if (size != 64) return 0; size = at;
        }
        if (field(inlineValue, at) == inlineValue.capacity() && field(heapValue, at) == heapValue.capacity()) {
            if (capacity != 64) return 0; capacity = at;
        }
    }
    auto data = reinterpret_cast<std::uintptr_t>(inlineValue.data()) - reinterpret_cast<std::uintptr_t>(&inlineValue);
    if (data + sizeof(void*) > sizeof(std::string) || size >= 64 || capacity >= 64 || inlineValue.capacity() >= 64
        || field(heapValue, data) != reinterpret_cast<std::uintptr_t>(heapValue.data())) return 0;
    return 2 | static_cast<std::uint32_t>(size << 2 | capacity << 8 | data << 14 | inlineValue.capacity() << 20);
}

// A yield request carries the proved string layout in the low bits of
// `reserved` and, above them, the number of proved call sites that follow the
// arguments. A site is the return address into the engine's invoker, then the
// return address into the function that hands that invoker a fresh string.
constexpr std::uint32_t LayoutBits = 26;
using Sites = std::vector<std::array<std::uint64_t, 2>>;
inline bool ReadYieldSites(const Input& input, const char* bytes, std::size_t size, Sites& sites) {
    const std::uint64_t count = input.reserved >> LayoutBits;
    const auto arguments = sizeof(input) + std::uint64_t{input.firstSize} + input.secondSize;
    if (!count || size != arguments + count * sizeof(Sites::value_type)) return false;
    sites.resize(count);
    std::memcpy(sites.data(), bytes + arguments, count * sizeof(Sites::value_type));
    return true;
}

inline bool ReadPostPlan(const Input& input, const char* bytes, std::size_t size, PostPlan& plan) {
    const auto arguments = sizeof(input) + std::uint64_t{input.firstSize} + input.secondSize;
    if (size != arguments + sizeof(PostPlan)) return false;
    std::memcpy(&plan, bytes + arguments, sizeof(plan));
    return plan.httpCtor && plan.httpPost && plan.httpDtor
        && plan.bodyOffset <= 256 && plan.sizeSlot <= 64 && plan.dataSlot <= 64 && plan.whatSlot <= 64
        && !(plan.bodyOffset % 8) && !(plan.sizeSlot % 8) && !(plan.dataSlot % 8) && !(plan.whatSlot % 8);
}

// Called on the transport worker before queue submission, and again by Begin.
// No Studio pointers are read and no callbacks constructed for an unqualified
// yield ABI. Reflection's public signature and the queue's callable ABI do not
// establish the member's hidden continuations or required execution context.
inline void ValidateCallContract(const char* bytes, std::size_t size) {
    Input input{};
    if (size < sizeof(input)) throw std::runtime_error("Truncated function request");
    std::memcpy(&input, bytes, sizeof(input));
    if (Yields(input.mode)) {
#ifdef _WIN32
        if (input.mode == 10) {
            PostPlan plan{};
            if (input.reserved && input.reserved == NativeStringContract() && ReadPostPlan(input, bytes, size, plan)) return;
            throw Failure(DetectorCode, "post-call-contract: uncompressed Http::post plan unverified; no call executed");
        }
        Sites sites;
        const auto layout = input.reserved & ((1u << LayoutBits) - 1);
        if (layout && layout == NativeStringContract() && ReadYieldSites(input, bytes, size, sites)) return;
#endif
        throw Failure(DetectorCode, "yield-call-contract: hidden success/error continuation ABI, ownership and execution context unverified; no call executed");
    }
}

#ifdef _WIN32
// No C++ objects in this frame: /EHsc does not unwind their destructors on SEH.
// The finally block runs on a refused read, a C++ exception and a hardware fault.
__declspec(noinline) inline bool ConfirmPackageByte(volatile char* byte, bool(*get)(void*), void* context) {
    bool confirmed = false;
    char written = -1;
    __try {
        if (_InterlockedCompareExchange8(byte, 1, 0) != 0) __leave;
        written = 1;
        if (!get(context)) __leave;
        if (_InterlockedCompareExchange8(byte, 0, 1) != 1) __leave;
        written = 0;
        if (get(context)) __leave;
        if (_InterlockedCompareExchange8(byte, 1, 0) != 0) __leave;
        written = 1;
        confirmed = get(context);
    } __finally {
        if (!confirmed && written >= 0) _InterlockedCompareExchange8(byte, 0, written);
    }
    return confirmed;
}

// The worker derives one unique byte before submitting this synchronous task.
template<class Getter, class Writable>
bool ConfirmPackageFlag(std::uintptr_t address, Getter get, Writable writable) {
    if (get()) return true;
    if (!writable(address) || *reinterpret_cast<volatile unsigned char*>(address) != 0)
        throw PackageFlagRefused("Package flag candidate is not writable zero-valued image data; use the dialog watcher");
    if (ConfirmPackageByte(reinterpret_cast<volatile char*>(address),
            [](void* context) { return (*static_cast<Getter*>(context))(); }, &get)) return true;
    throw PackageFlagRefused("GetFastFlag did not confirm the package flag toggle; restored the byte, use the dialog watcher");
}

#endif

struct Completion {
    std::mutex mutex;
    std::condition_variable changed;
    bool done = false, httpError = false;
    std::uint32_t failure = 0;
    std::string value, error;
    void Complete(std::string result, bool http, std::uint32_t code) {
        std::lock_guard lock(mutex);
        if (done) return;
        failure = code;
        httpError = http;
        if (code) error = std::move(result);
        else value = std::move(result);
        done = true;
        changed.notify_all();
    }
    void Fail(std::string text, std::uint32_t code = PayloadCode) { Complete(std::move(text), false, code); }
    void Finish(std::string result, bool success) {
        if (result.size() > MaxResponse) Fail(TooLargeText(result.size()), SizeCode);
        else Complete(std::move(result), !success, 0);
    }

    std::string Wait(std::chrono::milliseconds timeout) {
        std::unique_lock lock(mutex);
        const auto deadline = std::chrono::steady_clock::now() + timeout;
        while (!done) {
            if (std::chrono::steady_clock::now() >= deadline)
                throw Failure(TimeoutCode, "Function response timed out; requestSent=unknown; inspect before retrying", 2);
            changed.wait_until(lock, deadline);
        }
        if (failure) throw Failure(failure, error, 1);
        return value;
    }
};

#ifdef _WIN32
// Read foreign bytes through Windows' fault-contained copy, never through a
// std::string method on the engine's pointer. Only helper-owned copies are read.
inline bool ReadCallbackBytes(const void* from, void* to, std::size_t size) noexcept {
    SIZE_T copied = 0;
    return ReadProcessMemory(GetCurrentProcess(), from, to, size, &copied) && copied == size;
}
__declspec(noinline) inline bool InspectCallbackString(const std::string* view,
    std::size_t* size, std::size_t* capacity, const char** data) noexcept {
    __try {
        *size = view->size(); *capacity = view->capacity(); *data = view->data();
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) { return false; }
}
enum class StringCopy { Copied, Invalid, TooLarge };
inline StringCopy CopyCallbackString(const void* source, std::string& result, std::size_t& actualSize) {
    // This is the helper toolchain's ABI, not an offset inferred from Studio.
    // The snapshot owns no engine allocation and is deliberately not destroyed.
    union Snapshot {
        std::string value;
        Snapshot() : value() {}
        ~Snapshot() {}
    } snapshot;
    static_assert(_ITERATOR_DEBUG_LEVEL == 0);
    const auto inlineCapacity = snapshot.value.capacity();
    const auto inlineData = snapshot.value.data();
    const auto maximum = snapshot.value.max_size();
    if (!ReadCallbackBytes(source, &snapshot.value, sizeof(snapshot.value))) return StringCopy::Invalid;
    std::size_t size = 0, capacity = 0;
    const char* data = nullptr;
    if (!InspectCallbackString(&snapshot.value, &size, &capacity, &data)
        || size > capacity || capacity > maximum) return StringCopy::Invalid;
    if (capacity <= inlineCapacity) {
        if (capacity != inlineCapacity || data != inlineData) return StringCopy::Invalid;
    } else {
        const auto pointer = reinterpret_cast<std::uintptr_t>(data);
        const auto object = reinterpret_cast<std::uintptr_t>(source);
        const auto local = reinterpret_cast<std::uintptr_t>(&snapshot.value);
        if (!pointer || pointer - object < sizeof(snapshot.value)
            || pointer - local < sizeof(snapshot.value)) return StringCopy::Invalid;
    }
    actualSize = size;
    if (size > MaxResponse) return StringCopy::TooLarge;
    result.resize(size + 1);
    if (!ReadCallbackBytes(data, result.data(), result.size()) || result[size] != '\0') return StringCopy::Invalid;
    result.resize(size);
    return StringCopy::Copied;
}

// The command result and engine lifetime are separate. Timeout/task disposal
// may destroy Completion, but every engine callback copy owns RequestPins.
struct RequestPins;
inline std::mutex completionsMutex;
inline std::unordered_map<std::uint64_t, std::weak_ptr<RequestPins>> completions;
inline std::uint64_t nextCompletion = 1;
struct RequestPins {
    std::uint64_t token = 0;
    std::mutex mutex;
    std::shared_ptr<void> receiverHold;
    std::weak_ptr<Completion> result;
    Sites sites;
    PostPlan plan{};
    bool Proved(void* const* frames) const {
        for (const auto& site : sites)
            if (site[0] == reinterpret_cast<std::uintptr_t>(frames[0]) && site[1] == reinterpret_cast<std::uintptr_t>(frames[1])) return true;
        return false;
    }
    void Unregister() {
        std::lock_guard lock(completionsMutex);
        completions.erase(token);
    }
    void Answered() {
        Unregister();
        std::lock_guard lock(mutex);
        receiverHold.reset();
    }
    ~RequestPins() { Unregister(); }
};
inline std::shared_ptr<RequestPins> RegisterCompletion(const std::shared_ptr<Completion>& result, std::shared_ptr<void> hold = {}, Sites sites = {}) {
    auto request = std::make_shared<RequestPins>();
    request->receiverHold = std::move(hold); request->result = result; request->sites = std::move(sites);
    std::lock_guard lock(completionsMutex);
    if (!nextCompletion || nextCompletion > UINT64_MAX / 2)
        throw Failure(LimitCode, "yield-completion-limit: token space exhausted; requestSent=false");
    if (completions.size() >= 128)
        throw Failure(LimitCode, "yield-completion-limit: 128 engine requests still pending; requestSent=false");
    request->token = nextCompletion++;
    completions.emplace(request->token, request);
    return request;
}
struct Callback {
    struct Capture { std::shared_ptr<RequestPins> request; std::uint64_t key; };
    alignas(Capture) unsigned char capture[24]{};
    std::uintptr_t tagged;
    struct alignas(8) Operations {
        void(*invoke)(const Callback*, const void*);
        void(*copy)(void*, const void*);
        void(*move)(void*, void*);
        void(*destroy)(void*);
    };
    static void Destroy(void* data) noexcept {
        std::uint64_t key = 0;
        std::memcpy(&key, static_cast<char*>(data) + offsetof(Capture, key), sizeof(key));
        if (key) { static_cast<Capture*>(data)->~Capture(); std::memset(data, 0, sizeof(Capture)); }
    }
    // The value is read as a string only when the engine came here through a
    // proved site; an answer from any other place is reported, never decoded.
    __declspec(noinline) static bool CaptureCallerPair(void* frames[2]) noexcept {
        CONTEXT context{};
        RtlCaptureContext(&context);
        auto step = [&]() -> bool {
#if defined(_M_ARM64)
            auto& pc = context.Pc;
#else
            auto& pc = context.Rip;
#endif
            DWORD64 imageBase = 0;
            const auto entry = RtlLookupFunctionEntry(pc, &imageBase, nullptr);
            if (entry) {
                void* handlerData = nullptr;
                DWORD64 establisherFrame = 0;
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, imageBase, pc, entry,
                    &context, &handlerData, &establisherFrame, nullptr);
            } else {
#if defined(_M_ARM64)
                if (!context.Lr || context.Lr == pc) return false;
                pc = context.Lr;
                context.Lr = 0;
#else
                if (!context.Rsp) return false;
                pc = *reinterpret_cast<const DWORD64*>(context.Rsp);
                context.Rsp += sizeof(DWORD64);
#endif
            }
            return pc != 0;
        };
        if (!step() || !step()) return false;
#if defined(_M_ARM64)
        frames[0] = reinterpret_cast<void*>(context.Pc);
#else
        frames[0] = reinterpret_cast<void*>(context.Rip);
#endif
        if (!step()) return false;
#if defined(_M_ARM64)
        frames[1] = reinterpret_cast<void*>(context.Pc);
#else
        frames[1] = reinterpret_cast<void*>(context.Rip);
#endif
        return true;
    }
    __declspec(noinline) static void Invoke(const Callback* data, const void* value) noexcept {
        void* frames[2]{};
        const bool located = CaptureCallerPair(frames) && frames[0] == _ReturnAddress();
        try {
            std::uint64_t key = 0;
            if (!ReadCallbackBytes(reinterpret_cast<const char*>(data) + offsetof(Capture, key), &key, sizeof(key))) return;
            std::shared_ptr<RequestPins> request;
            { std::lock_guard lock(completionsMutex);
              const auto it = completions.find(key >> 1);
              if (it != completions.end()) request = it->second.lock(); }
            if (!request) return;
            if (auto result = request->result.lock()) {
                if (!located || !request->Proved(frames)) {
                    result->Fail("yield-callback-site detector: requestSent=true; the answer came from a call site whose string argument is unproved");
                    request->Answered();
                    return;
                }
                std::string text;
                std::size_t actualSize = 0;
                const auto copied = CopyCallbackString(value, text, actualSize);
                if (copied == StringCopy::Invalid)
                    result->Fail("yield-callback-string detector: requestSent=true; invalid or unreadable string payload");
                else if (copied == StringCopy::TooLarge) result->Fail(TooLargeText(actualSize), SizeCode);
                else result->Finish(std::move(text), (key & 1) != 0);
            }
            request->Answered();
        } catch (...) { /* Engine copies still own the pins on allocation failure. */ }
    }
    inline static const Operations operations{
        Invoke,
        [](void* to, const void* from) { new(to) Capture(*static_cast<const Capture*>(from)); },
        [](void* to, void* from) { new(to) Capture(std::move(*static_cast<Capture*>(from))); },
        Destroy};
    Callback(const std::shared_ptr<RequestPins>& request, bool success) :
        tagged(reinterpret_cast<std::uintptr_t>(&operations) | 6) {
        new(capture) Capture{request, (request->token << 1) | std::uint64_t{success}};
    }
};
static_assert(sizeof(Callback) == 32 && sizeof(Callback::Capture) == 24);

__declspec(noinline) inline bool InspectEngineBuffer(
    const void* buffer, std::uint32_t sizeSlot, std::uint32_t dataSlot,
    std::size_t* outSize, const char** outData) noexcept {
    __try {
        const auto* vtable = *reinterpret_cast<const std::uintptr_t* const*>(buffer);
        if (!vtable) return false;
        using SizeFn = std::size_t(*)(const void*);
        using DataFn = const char*(*)(const void*);
        const auto sizeFn = reinterpret_cast<SizeFn>(vtable[sizeSlot / 8]);
        const auto dataFn = reinterpret_cast<DataFn>(vtable[dataSlot / 8]);
        if (!sizeFn || !dataFn) return false;
        const auto sz = sizeFn(buffer);
        *outSize = sz;
        *outData = sz ? dataFn(buffer) : nullptr;
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) { return false; }
}
__declspec(noinline) inline bool InspectExceptionWhat(
    const void* error, std::uint32_t whatSlot, std::uintptr_t* outVtable, const char** outWhat) noexcept {
    __try {
        const auto* vtable = *reinterpret_cast<const std::uintptr_t* const*>(error);
        if (!vtable) return false;
        *outVtable = reinterpret_cast<std::uintptr_t>(vtable);
        using WhatFn = const char*(*)(const void*);
        const auto whatFn = reinterpret_cast<WhatFn>(vtable[whatSlot / 8]);
        if (!whatFn) return false;
        *outWhat = whatFn(error);
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) { return false; }
}
inline StringCopy CopyEngineBuffer(const void* sharedPtr, const PostPlan& plan, std::string& result, std::size_t& actualSize) {
    const void* buffer = nullptr;
    if (!ReadCallbackBytes(sharedPtr, &buffer, sizeof(buffer))) return StringCopy::Invalid;
    if (!buffer) { actualSize = 0; result.clear(); return StringCopy::Copied; }
    std::size_t size = 0;
    const char* data = nullptr;
    if (!InspectEngineBuffer(buffer, plan.sizeSlot, plan.dataSlot, &size, &data)) return StringCopy::Invalid;
    actualSize = size;
    if (!size) { result.clear(); return StringCopy::Copied; }
    if (!data) return StringCopy::Invalid;
    if (size > MaxResponse) return StringCopy::TooLarge;
    result.resize(size);
    if (!ReadCallbackBytes(data, result.data(), size)) return StringCopy::Invalid;
    return StringCopy::Copied;
}
inline bool CopyBoundedCString(const char* source, std::string& result, std::size_t limit) {
    result.clear();
    if (!source) return false;
    char chunk[256];
    std::size_t offset = 0;
    while (offset < limit) {
        const std::size_t want = (limit - offset) < sizeof(chunk) ? (limit - offset) : sizeof(chunk);
        SIZE_T copied = 0;
        if (!ReadProcessMemory(GetCurrentProcess(), source + offset, chunk, 1, &copied) || copied != 1)
            return !result.empty();
        // Read up to page boundary safely so we never cross into an unmapped page.
        const std::uintptr_t addr = reinterpret_cast<std::uintptr_t>(source + offset);
        const std::size_t toPageEnd = 4096 - (addr & 4095);
        const std::size_t batch = want < toPageEnd ? want : toPageEnd;
        if (!ReadProcessMemory(GetCurrentProcess(), source + offset, chunk, batch, &copied) || copied != batch)
            return !result.empty();
        for (std::size_t i = 0; i < batch; ++i) {
            if (chunk[i] == '\0') return true;
            result.push_back(chunk[i]);
        }
        offset += batch;
    }
    return true;
}

struct PostCallback {
    struct Capture { std::shared_ptr<RequestPins> request; std::uint64_t key; };
    alignas(Capture) unsigned char capture[24]{};
    std::uintptr_t tagged;
    struct alignas(8) Operations {
        void(*invoke)(const PostCallback*, const void*, const void*);
        void(*copy)(void*, const void*);
        void(*move)(void*, void*);
        void(*destroy)(void*);
    };
    static void Destroy(void* data) noexcept {
        std::uint64_t key = 0;
        std::memcpy(&key, static_cast<char*>(data) + offsetof(Capture, key), sizeof(key));
        if (key) { static_cast<Capture*>(data)->~Capture(); std::memset(data, 0, sizeof(Capture)); }
    }
    __declspec(noinline) static void Invoke(const PostCallback* data, const void* responsePtr, const void* errorPtr) noexcept {
        try {
            std::uint64_t key = 0;
            if (!ReadCallbackBytes(reinterpret_cast<const char*>(data) + offsetof(Capture, key), &key, sizeof(key))) return;
            std::shared_ptr<RequestPins> request;
            { std::lock_guard lock(completionsMutex);
              const auto it = completions.find(key >> 1);
              if (it != completions.end()) request = it->second.lock(); }
            if (!request) return;
            if (auto result = request->result.lock()) {
                const auto& plan = request->plan;
                if (responsePtr) {
                    std::string text;
                    std::size_t actualSize = 0;
                    const auto copied = CopyEngineBuffer(responsePtr, plan, text, actualSize);
                    if (copied == StringCopy::Invalid)
                        result->Fail("http-post-response detector: requestSent=true; invalid or unreadable response buffer");
                    else if (copied == StringCopy::TooLarge) result->Fail(TooLargeText(actualSize), SizeCode);
                    else result->Finish(std::move(text), true);
                } else if (errorPtr) {
                    std::uintptr_t vtable = 0;
                    const char* whatPtr = nullptr;
                    std::string text;
                    if (!InspectExceptionWhat(errorPtr, plan.whatSlot, &vtable, &whatPtr)
                        || !CopyBoundedCString(whatPtr, text, 4096)) {
                        result->Fail("http-post-error detector: requestSent=true; unreadable HTTP error");
                    } else {
                        if (plan.statusErrorVtable && vtable == plan.statusErrorVtable) {
                            std::string body;
                            std::size_t bodySize = 0;
                            const auto* bodyField = reinterpret_cast<const char*>(errorPtr) + plan.bodyOffset;
                            const auto copied = CopyEngineBuffer(bodyField, plan, body, bodySize);
                            if (copied == StringCopy::Copied && !body.empty()) {
                                const std::string sep = ": ";
                                if (text.size() + sep.size() < MaxResponse) {
                                    const std::size_t room = MaxResponse - text.size() - sep.size();
                                    text += sep;
                                    text.append(body, 0, body.size() < room ? body.size() : room);
                                }
                            }
                        }
                        result->Finish(std::move(text), false);
                    }
                } else {
                    result->Fail("http-post-callback detector: requestSent=true; empty response and error");
                }
            }
            request->Answered();
        } catch (...) { /* Engine copies still own the pins on allocation failure. */ }
    }
    inline static const Operations operations{
        Invoke,
        [](void* to, const void* from) { new(to) Capture(*static_cast<const Capture*>(from)); },
        [](void* to, void* from) { new(to) Capture(std::move(*static_cast<Capture*>(from))); },
        Destroy};
    explicit PostCallback(const std::shared_ptr<RequestPins>& request) :
        tagged(reinterpret_cast<std::uintptr_t>(&operations) | 6) {
        new(capture) Capture{request, (request->token << 1) | 1};
    }
};
static_assert(sizeof(PostCallback) == 32 && sizeof(PostCallback::Capture) == 24);

struct PostInvocation {
    const PostPlan* plan;
    const std::string* url; const std::string* contentType; const std::string* body;
    PostCallback* callback;
};
inline void InvokePost(PostInvocation* call) {
    alignas(16) unsigned char httpStorage[4096]{};
    using HttpCtor = void(*)(void*, const std::string*, int, int);
    using HttpPost = void(*)(void*, const std::string*, const std::string*, bool, const PostCallback*, bool, bool);
    using HttpDtor = void(*)(void*);
    reinterpret_cast<HttpCtor>(call->plan->httpCtor)(httpStorage, call->url, 0, 0);
    struct HttpGuard {
        void* storage;
        HttpDtor dtor;
        ~HttpGuard() { dtor(storage); }
    } guard{httpStorage, reinterpret_cast<HttpDtor>(call->plan->httpDtor)};
    reinterpret_cast<HttpPost>(call->plan->httpPost)(
        httpStorage, call->body, call->contentType, false, call->callback, false, true);
}
__declspec(noinline) inline DWORD GuardPost(PostInvocation* call) {
    __try { InvokePost(call); return 0; }
    __except (GetExceptionCode() == 0xE06D7363 ? EXCEPTION_CONTINUE_SEARCH : EXCEPTION_EXECUTE_HANDLER) { return GetExceptionCode(); }
}

struct YieldInvocation {
    const Input* input; void* target;
    const std::string* first; const std::string* second; const std::string* third;
    Callback* success; Callback* error;
};
inline void InvokeYield(YieldInvocation* call) {
    const auto& input = *call->input;
    // MSVC passes these 32-byte, by-value aggregates indirectly. Pass our
    // explicit storage so engine destruction and fault cleanup share one copy.
    if (input.mode == 1) {
        using Function = void(*)(void*, std::string, int, int, Callback*, Callback*);
        reinterpret_cast<Function>(input.function)(call->target, *call->first, input.enums[0], input.enums[1], call->success, call->error);
    } else if (input.mode == 5) {
        using Function = void(*)(void*, std::string, std::string, std::string, int, Callback*, Callback*);
        reinterpret_cast<Function>(input.function)(call->target, *call->first, *call->third, *call->second, 0, call->success, call->error);
    } else {
        using Function = void(*)(void*, std::string, std::string, int, int, int, Callback*, Callback*);
        reinterpret_cast<Function>(input.function)(call->target, *call->first, *call->second, input.enums[0], input.enums[1], input.enums[2], call->success, call->error);
    }
}
__declspec(noinline) inline DWORD GuardYield(YieldInvocation* call) {
    // Keep SEH below every helper RAII owner. C++ exceptions unwind normally;
    // hardware faults return here, then become an ordinary helper exception.
    __try { InvokeYield(call); return 0; }
    __except (GetExceptionCode() == 0xE06D7363 ? EXCEPTION_CONTINUE_SEARCH : EXCEPTION_EXECUTE_HANDLER) { return GetExceptionCode(); }
}

struct EmptyVariant {
    std::uint64_t type;
    std::uint64_t ops;
    std::uint64_t storage[8];
};
static_assert(sizeof(EmptyVariant) == 80);

struct PublishAsInvocation {
    std::uint64_t function;
    void* target;
    std::int64_t universeId;
    std::int64_t placeId;
    std::int64_t groupId;
    bool isPublish;
    std::uint64_t voidType;
    bool willRetryOnConflict;
    bool allowOpeningNewPlace;
};

inline void InvokePublishAs(PublishAsInvocation* call) {
    struct Receiver {};
    using Function = void(Receiver::*)(
        std::int64_t,
        std::int64_t,
        std::int64_t,
        bool,
        EmptyVariant,
        bool,
        bool);
    Function member;
    static_assert(sizeof(member) == sizeof(call->function));
    std::memcpy(&member, &call->function, sizeof(member));
    EmptyVariant empty{};
    empty.type = call->voidType;
    (reinterpret_cast<Receiver*>(call->target)->*member)(
        call->universeId,
        call->placeId,
        call->groupId,
        call->isPublish,
        empty,
        call->willRetryOnConflict,
        call->allowOpeningNewPlace);
}

__declspec(noinline) inline DWORD GuardPublishAs(PublishAsInvocation* call) {
    __try { InvokePublishAs(call); return 0; }
    __except (GetExceptionCode() == 0xE06D7363 ? EXCEPTION_CONTINUE_SEARCH : EXCEPTION_EXECUTE_HANDLER) { return GetExceptionCode(); }
}
#endif

template<class Read>
std::shared_ptr<Completion> Begin(void* target, std::shared_ptr<void> hold,
    const char* bytes, std::size_t size, Read read, std::string third = {}) {
#ifndef _WIN32
    (void)third;
#endif
    ValidateCallContract(bytes, size);
    Input input{};
    if (size < sizeof(input)) throw std::runtime_error("Truncated function request");
    std::memcpy(&input, bytes, sizeof(input));
    Sites sites;
    PostPlan postPlan{};
    const bool yields = Yields(input.mode);
    const bool uncompressedPost = input.mode == 10;
    if (input.mode < 1 || input.mode > 11 || (input.reserved && (input.mode == 3 || (input.mode >= 6 && input.mode <= 9) || input.mode == 11)) || input.field < 8 || input.field > 65520
        || input.field % 8
        || (uncompressedPost ? !ReadPostPlan(input, bytes, size, postPlan)
            : yields ? !ReadYieldSites(input, bytes, size, sites)
            : size != sizeof(input) + static_cast<std::uint64_t>(input.firstSize) + input.secondSize))
        throw std::runtime_error("Invalid function request");
    std::uint64_t table = 0, function = 0;
#ifdef _WIN32
    std::int32_t adjustment = 0;
#else
    std::int64_t adjustment = 0;
#endif
    // A post's function is stored without a receiver adjustment beside it.
    const bool unadjusted = input.mode == 5 || input.mode == 10;
    if (!read(input.descriptor, &table, sizeof(table)) || table != input.table
        || !read(input.descriptor + input.field, &function, sizeof(function)) || function != input.function
        || (!unadjusted && (!read(input.descriptor + input.field + 8, &adjustment, sizeof(adjustment)) || adjustment != 0)))
        throw std::runtime_error("Function binding was replaced before execution");
    const std::string first(bytes + sizeof(input), input.firstSize);
    const std::string second(bytes + sizeof(input) + input.firstSize, input.secondSize);
    auto result = std::make_shared<Completion>();
    if (input.mode == 4) {
        if (first != "RemovePackageModificationPopupDialog"
            || (input.secondSize != 0 && input.secondSize != sizeof(std::uintptr_t)))
            throw PackageFlagRefused("Invalid internal package flag request");
        const auto instance = reinterpret_cast<std::uintptr_t>(target);
        if (input.reserved > instance) throw PackageFlagRefused("Invalid DataModel receiver");
        std::uintptr_t reference = 0, live[2]{};
        std::memcpy(&reference, input.enums, sizeof(reference));
        if (!read(reference, live, sizeof(live)) || live[0] != instance - input.reserved
            || live[1] != reinterpret_cast<std::uintptr_t>(hold.get()))
            throw StaleDataModel("Package flag DataModel is no longer live; retry");
        using Function = bool(*)(void*, std::string);
        const auto get = [&] { return reinterpret_cast<Function>(input.function)(
            reinterpret_cast<void*>(instance - input.reserved), first); };
        bool value;
        if (second.empty()) value = get();
        else {
#ifdef _WIN32
            std::uintptr_t candidate = 0;
            std::memcpy(&candidate, second.data(), sizeof(candidate));
            value = ConfirmPackageFlag(candidate, get, [](std::uintptr_t address) {
                MEMORY_BASIC_INFORMATION region{};
                return VirtualQuery(reinterpret_cast<void*>(address), &region, sizeof(region)) == sizeof(region)
                    && region.State == MEM_COMMIT && region.Type == MEM_IMAGE
                    && region.AllocationBase == GetModuleHandleW(nullptr)
                    && (region.Protect == PAGE_READWRITE || region.Protect == PAGE_WRITECOPY);
            });
#else
            throw std::runtime_error("Package flag candidate verification is unavailable on this platform");
#endif
        }
        result->Finish(value ? "true" : "false", true);
    }
#ifdef _WIN32
    else if (yields) {
        if (input.mode == 5 || input.mode == 10) {
            // The receiver is the selected DataModel, live as the task starts.
            const auto instance = reinterpret_cast<std::uintptr_t>(target);
            if (third.empty() || input.enums[2] > instance) throw std::runtime_error("Invalid DataModel post request");
            std::uintptr_t reference = 0, live[2]{};
            std::memcpy(&reference, input.enums, sizeof(reference));
            if (!read(reference, live, sizeof(live)) || live[0] != instance - input.enums[2]
                || live[1] != reinterpret_cast<std::uintptr_t>(hold.get()))
                throw StaleDataModel("The DataModel is no longer live; retry");
            target = reinterpret_cast<void*>(instance - input.enums[2]);
        }
        if (input.mode == 10) {
            auto request = RegisterCompletion(result, std::move(hold));
            request->plan = postPlan;
            PostCallback callback(request);
            struct Cleanup {
                PostCallback* callback;
                ~Cleanup() { PostCallback::Destroy(callback); }
            } cleanup{&callback};
            PostInvocation invocation{&postPlan, &first, &second, &third, &callback};
            try {
                if (GuardPost(&invocation))
                    throw Failure(InvocationCode, "post-invocation: engine fault; requestSent=unknown; inspect before retrying", 2);
            } catch (const Failure&) { request->Unregister(); throw; }
            catch (...) {
                request->Unregister();
                throw Failure(InvocationCode, "post-invocation: engine exception; requestSent=unknown; inspect before retrying", 2);
            }
        } else {
            auto request = RegisterCompletion(result, std::move(hold), std::move(sites));
            Callback success(request, true), error(request, false);
            struct Cleanup {
                Callback* success; Callback* error;
                ~Cleanup() { Callback::Destroy(success); Callback::Destroy(error); }
            } cleanup{&success, &error};
            YieldInvocation invocation{&input, target, &first, &second, &third, &success, &error};
            try {
                if (GuardYield(&invocation))
                    throw Failure(InvocationCode, "yield-invocation: engine fault; requestSent=unknown; inspect before retrying", 2);
            } catch (const Failure&) { request->Unregister(); throw; }
            catch (...) {
                request->Unregister();
                throw Failure(InvocationCode, "yield-invocation: engine exception; requestSent=unknown; inspect before retrying", 2);
            }
        }
    }
#endif
    else if (input.mode >= 6 && input.mode <= 9) {
#ifdef _WIN32
        struct Receiver {};
        if (input.mode == 6 || input.mode == 7) {
            if (input.firstSize != 0 || input.secondSize != 0)
                throw std::runtime_error("Invalid gamepad connection request");
            using Function = void(Receiver::*)(int);
            Function member;
            static_assert(sizeof(member) == sizeof(input.function));
            std::memcpy(&member, &input.function, sizeof(member));
            (reinterpret_cast<Receiver*>(target)->*member)(static_cast<int>(input.enums[0]));
        } else if (input.mode == 8) {
            if (input.firstSize != 0 || input.secondSize != 0)
                throw std::runtime_error("Invalid gamepad button request");
            using Function = void(Receiver::*)(int, int, int);
            Function member;
            static_assert(sizeof(member) == sizeof(input.function));
            std::memcpy(&member, &input.function, sizeof(member));
            (reinterpret_cast<Receiver*>(target)->*member)(
                static_cast<int>(input.enums[0]),
                static_cast<int>(input.enums[1]),
                static_cast<int>(input.enums[2]));
        } else {
            if (input.firstSize != 12 || input.secondSize != 0)
                throw std::runtime_error("Invalid gamepad axis request");
            float axes[3]{};
            std::memcpy(axes, bytes + sizeof(input), sizeof(axes));
            if (!std::isfinite(axes[0]) || !std::isfinite(axes[1]) || !std::isfinite(axes[2]))
                throw std::runtime_error("Gamepad axis values must be finite");
            using Function = void(Receiver::*)(int, int, float, float, float);
            Function member;
            static_assert(sizeof(member) == sizeof(input.function));
            std::memcpy(&member, &input.function, sizeof(member));
            (reinterpret_cast<Receiver*>(target)->*member)(
                static_cast<int>(input.enums[0]),
                static_cast<int>(input.enums[1]),
                axes[0],
                axes[1],
                axes[2]);
        }
        result->Finish("ok", true);
#else
        throw std::runtime_error("Native gamepad functions are unavailable on this platform");
#endif
    }
    else if (input.mode == 11) {
#ifdef _WIN32
        if (input.firstSize != 32 || input.secondSize != 0
            || input.enums[0] > 1 || input.enums[1] > 1 || input.enums[2] > 1)
            throw std::runtime_error("Invalid publish-as request");
        std::int64_t ids[3]{};
        std::uint64_t voidType = 0;
        std::memcpy(ids, bytes + sizeof(input), sizeof(ids));
        std::memcpy(&voidType, bytes + sizeof(input) + sizeof(ids), sizeof(voidType));
        if (ids[0] <= 0 || ids[1] <= 0 || ids[2] < 0 || !voidType)
            throw std::runtime_error("Invalid publish-as arguments");
        PublishAsInvocation invocation{
            input.function,
            target,
            ids[0],
            ids[1],
            ids[2],
            input.enums[0] != 0,
            voidType,
            input.enums[1] != 0,
            input.enums[2] != 0};
        if (GuardPublishAs(&invocation))
            throw Failure(InvocationCode, "publish-as-invocation: engine fault", 2);
        result->Finish("ok", true);
#else
        throw std::runtime_error("Native Studio PublishAs is unavailable on this platform");
#endif
    }
    else {
#ifdef _WIN32
        struct Receiver {};
        using Function = std::string(Receiver::*)(std::string);
        Function function;
        static_assert(sizeof(function) == sizeof(input.function));
        std::memcpy(&function, &input.function, sizeof(function));
        result->Finish((reinterpret_cast<Receiver*>(target)->*function)(first), true);
#else
        using Function = std::string(*)(void*, std::string);
        result->Finish(reinterpret_cast<Function>(input.function)(target, first), true);
#endif
    }
    return result;
}
}
