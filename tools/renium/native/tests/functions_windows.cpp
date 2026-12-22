#include <array>
#include <chrono>
#include <cstdint>
#include <cstdlib>
#include <cstdio>
#include <cstring>
#include <functional>
#include <limits>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>
#include <thread>
#include "../renium_studio_functions.h"
#include "../renium_main_thread_release.h"

// Checks must execute in release/NDEBUG builds too.
static void CheckImpl(bool condition, unsigned line) { if (!condition) { std::fprintf(stderr, "check failed at line %u\n", line); std::fflush(stderr); std::abort(); } }
#define Check(condition) CheckImpl((condition), __LINE__)

// Independent raw engine-side ABI. No C++ Callback methods or engine pointers.
struct RawCallback { std::uint64_t capture[3]; std::uintptr_t tagged; };
static RawCallback pending[2]{};
static unsigned calls;
static void KeepCallback(RawCallback* input, RawCallback& copy) {
    Check((input->tagged & 7) == 6);
    const auto table = reinterpret_cast<std::uintptr_t*>(input->tagged & ~std::uintptr_t{7});
    reinterpret_cast<void(*)(void*, const void*)>(table[1])(&copy, input);
    copy.tagged = input->tagged;
    RawCallback moved{};
    reinterpret_cast<void(*)(void*, void*)>(table[2])(&moved, &copy);
    reinterpret_cast<void(*)(void*)>(table[3])(&copy);
    std::memcpy(copy.capture, moved.capture, sizeof(copy.capture));
    reinterpret_cast<void(*)(void*)>(table[3])(input);
    input->tagged = 0;
}
// The engine's invoker and the one function that hands it an answer: the two
// return addresses a callback sees through them are the proved call site.
__declspec(noinline) static void Invoker(RawCallback& callback, const void* payload) {
    const auto table = reinterpret_cast<std::uintptr_t*>(callback.tagged & ~std::uintptr_t{7});
    reinterpret_cast<void(*)(void*, const void*)>(table[0])(&callback, payload);
    reinterpret_cast<void(*)(void*)>(table[3])(&callback);
}
__declspec(noinline) static void Answer(RawCallback& callback, const void* payload) {
    Invoker(callback, payload);
    callback.tagged = 0;
}
static void Deliver(RawCallback& callback, std::string text) { Answer(callback, &text); }
static renium_functions::Sites proved;
__declspec(noinline) static void ProbeInvoke(void*, const void*) {
    void* frames[2]{};
    Check(renium_functions::Callback::CaptureCallerPair(frames));
    proved = {{reinterpret_cast<std::uintptr_t>(frames[0]), reinterpret_cast<std::uintptr_t>(frames[1])}};
}
static void ProbeDestroy(void*) {}
static void Calibrate() {
    alignas(8) static const std::uintptr_t table[4]{reinterpret_cast<std::uintptr_t>(&ProbeInvoke), 0, 0,
        reinterpret_cast<std::uintptr_t>(&ProbeDestroy)};
    RawCallback probe{{}, reinterpret_cast<std::uintptr_t>(table) | 6};
    Answer(probe, nullptr);
    Check(proved.size() == 1 && proved[0][0] && proved[0][1] && proved[0][0] != proved[0][1]);
}
// The proved invoker entered from another function, and another invoker.
static unsigned strays;
__declspec(noinline) static void OtherCaller(RawCallback& callback, const void* payload) {
    Invoker(callback, payload);
    callback.tagged = 0; ++strays;
}
__declspec(noinline) static void OtherInvoker(RawCallback& callback, const void* payload) {
    const auto table = reinterpret_cast<std::uintptr_t*>(callback.tagged & ~std::uintptr_t{7});
    strays += 2;
    reinterpret_cast<void(*)(void*, const void*)>(table[0])(&callback, payload);
    reinterpret_cast<void(*)(void*)>(table[3])(&callback);
    callback.tagged = 0;
}
static void UnprovedSites() {
    const std::string text("answer");
    for (auto deliver : {&OtherCaller, &OtherInvoker}) {
        auto result = std::make_shared<renium_functions::Completion>();
        auto request = renium_functions::RegisterCompletion(result, {}, proved);
        renium_functions::Callback callback(request, true);
        deliver(*reinterpret_cast<RawCallback*>(&callback), &text);
        bool refused = false;
        try { result->Wait(std::chrono::milliseconds(0)); }
        catch (const renium_functions::Failure& error) {
            refused = error.code == renium_functions::PayloadCode && error.sent == 1 && std::strstr(error.what(), "yield-callback-site detector") != nullptr;
        }
        Check(refused && renium_functions::completions.empty());
    }
    Check(strays == 3);
}
static void Get(void* target, std::string url, int priority, int request, RawCallback* success, RawCallback* failure) {
    Check(target == &calls && url == std::string(2048, 'u') && priority == 1 && request == 2);
    ++calls; KeepCallback(success, pending[0]); KeepCallback(failure, pending[1]);
}
static void Post(void* target, std::string url, std::string body, int priority, int content, int request, RawCallback* success, RawCallback* failure) {
    Check(body == std::string(4096, 'b') && content == 3);
    Get(target, std::move(url), priority, request, success, failure);
}
static void Upload(void* target, std::string url, std::string body, std::string type, int request, RawCallback* success, RawCallback* failure) {
    Check(body == std::string(200000, 'b') && type == "multipart/form-data; boundary=x" && request == 0);
    Get(target, std::move(url), 1, 2, success, failure);
}
static void GuardedPayloads() {
    auto rejected = [](const void* payload) {
        auto result = std::make_shared<renium_functions::Completion>();
        auto request = renium_functions::RegisterCompletion(result, {}, proved);
        renium_functions::Callback callback(request, true);
        Answer(*reinterpret_cast<RawCallback*>(&callback), payload);
        bool refused = false;
        try { result->Wait(std::chrono::milliseconds(0)); }
        catch (const renium_functions::Failure& error) {
            refused = error.code == renium_functions::PayloadCode && error.sent == 1 && std::strstr(error.what(), "yield-callback-string detector") != nullptr;
        }
        Check(refused);
    };
    rejected(nullptr);
    rejected(reinterpret_cast<void*>(1)); // Changed callback: scalar in RDX.
    std::array<unsigned char, sizeof(std::string)> bytes{};
    rejected(bytes.data()); // A readable tuple is not a valid small string.
    std::string source(80, 'x'); source.reserve(256);
    std::memcpy(bytes.data(), &source, sizeof(source));
    source.resize(81);
    // Discover the helper's size field by changing only size, not by an offset.
    std::size_t fields = 0;
    for (std::size_t at = 0; at + sizeof(std::size_t) <= bytes.size(); at += sizeof(std::size_t)) {
        std::size_t before = 0, after = 0;
        std::memcpy(&before, bytes.data() + at, sizeof(before));
        std::memcpy(&after, reinterpret_cast<const char*>(&source) + at, sizeof(after));
        if (before != 80 || after != 81) continue;
        const auto invalid = source.capacity() + 1;
        std::memcpy(bytes.data() + at, &invalid, sizeof(invalid));
        ++fields;
    }
    Check(fields == 1);
    rejected(bytes.data());
    std::memcpy(bytes.data(), &source, sizeof(source));
    fields = 0;
    for (std::size_t at = 0; at + sizeof(void*) <= bytes.size(); at += sizeof(void*)) {
        const void* pointer = nullptr;
        std::memcpy(&pointer, bytes.data() + at, sizeof(pointer));
        if (pointer != source.data()) continue;
        pointer = reinterpret_cast<void*>(1);
        std::memcpy(bytes.data() + at, &pointer, sizeof(pointer));
        ++fields;
    }
    Check(fields == 1);
    rejected(bytes.data()); // Valid size/capacity, inaccessible heap data.
    for (const auto& text : {std::string(), std::string("HTTP 404"), std::string(65536, 'r')}) {
        std::string copy;
        std::size_t size = 0;
        const auto copied = renium_functions::CopyCallbackString(&text, copy, size);
        Check(copied == renium_functions::StringCopy::Copied && copy == text && size == text.size());
    }
    const std::string tooLarge(65537, 'r');
    auto result = std::make_shared<renium_functions::Completion>();
    auto request = renium_functions::RegisterCompletion(result, {}, proved);
    renium_functions::Callback callback(request, true);
    Answer(*reinterpret_cast<RawCallback*>(&callback), &tooLarge);
    bool sized = false;
    try { result->Wait(std::chrono::milliseconds(0)); }
    catch (const renium_functions::Failure& error) {
        sized = error.code == renium_functions::SizeCode && std::strstr(error.what(), "65537 bytes") != nullptr && std::strstr(error.what(), "too large") != nullptr;
    }
    Check(sized);
}

// How long a step that must happen is waited for: a loaded machine can keep
// a thread of this test from running for seconds.
static constexpr std::chrono::seconds Patience{30};
static void DestroyPending();
static void MainThreadRetirement() {
    const auto mainThread = GetCurrentThreadId();
    std::mutex mutex;
    std::condition_variable changed;
    std::vector<std::function<void()>> tasks;
    bool reject = false;
    renium_functions::MainThreadRelease queue([&](std::function<void()>* work) {
        std::lock_guard lock(mutex);
        if (reject) return false;
        tasks.push_back(*work); changed.notify_all(); return true;
    });
    auto drain = [&] {
        std::vector<std::function<void()>> ready;
        { std::lock_guard lock(mutex); ready.swap(tasks); }
        for (auto& work : ready) work();
    };
    struct Owner { unsigned references = 0; DWORD releasedOn = 0; Owner* parent = nullptr; } model, receiver;
    const auto add = +[](void* p) { ++static_cast<Owner*>(p)->references; return true; };
    const auto release = +[](void* p) {
        auto& owner = *static_cast<Owner*>(p);
        Check(!owner.parent || owner.parent->references != 0);
        --owner.references; owner.releasedOn = GetCurrentThreadId();
    };
    // Each submitting thread really exits before Studio runs its queued work.
    for (unsigned call = 0; call < 2; ++call) {
        model = {}; receiver = {}; receiver.parent = &model;
        std::thread worker([&] {
            auto modelHold = queue.Hold(&model, add, release);
            auto receiverHold = queue.Hold(&receiver, add, release, modelHold);
            auto result = std::make_shared<renium_functions::Completion>();
            auto request = renium_functions::RegisterCompletion(result, receiverHold);
            renium_functions::Callback success(request, true), error(request, false);
            KeepCallback(reinterpret_cast<RawCallback*>(&success), pending[0]);
            KeepCallback(reinterpret_cast<RawCallback*>(&error), pending[1]);
        });
        worker.join();
        Check(model.references == 1 && receiver.references == 1);
        std::thread engineFinished([&] {
            if (call == 0) Deliver(pending[0], "late completion");
            DestroyPending(); // Also exercise destruction without an answer.
        });
        engineFinished.join();
        Check(model.references == 1 && receiver.references == 1);
        const auto retireDeadline = std::chrono::steady_clock::now() + Patience;
        while (model.references || receiver.references) {
            Check(std::chrono::steady_clock::now() < retireDeadline);
            { std::unique_lock lock(mutex); changed.wait_for(lock, std::chrono::milliseconds(10), [&] { return !tasks.empty(); }); }
            drain();
        }
        Check(model.releasedOn == mainThread && receiver.releasedOn == mainThread);
    }
    // Pins retired from many threads at once all leave on the engine thread.
    std::array<Owner, 16> crowd{};
    { std::vector<std::thread> retiring;
      for (auto& owner : crowd) retiring.emplace_back([&] { auto hold = queue.Hold(&owner, add, release); });
      for (auto& thread : retiring) thread.join(); }
    const auto crowdDeadline = std::chrono::steady_clock::now() + Patience;
    auto held = [&] { unsigned total = 0; for (auto& owner : crowd) total += owner.references; return total; };
    Check(held() == crowd.size());
    while (held()) {
        Check(std::chrono::steady_clock::now() < crowdDeadline);
        { std::unique_lock lock(mutex); changed.wait_for(lock, std::chrono::milliseconds(10), [&] { return !tasks.empty(); }); }
        drain();
    }
    for (auto& owner : crowd) Check(owner.releasedOn == mainThread);
    // A closing/discarded queue cannot run a destructor on the worker. The next
    // valid engine task (even through another queue) drains the retained pins.
    { std::lock_guard lock(mutex); reject = true; }
    model = {};
    std::thread closing([&] { auto hold = queue.Hold(&model, add, release); });
    closing.join(); Check(model.references == 1 && model.releasedOn == 0);
    // A task that meets the pin while its refused submission is still running
    // leaves it for the next task.
    for (unsigned attempt = 0; model.references && attempt < 30000; ++attempt) {
        { renium_functions::MainThreadRelease::TaskScope nextEngineTask; }
        if (model.references) Sleep(1);
    }
    Check(model.references == 0 && model.releasedOn == mainThread);
    { std::lock_guard lock(mutex); reject = false; }
    // Cleanup may be dequeued before the submitter returns: do not destroy the
    // queue context underneath SubmitTask. A thread-pool wake only requeues.
    { std::lock_guard lock(mutex); tasks.clear(); }
    bool first = true, entered = false, ran = false; model = {};
    renium_functions::MainThreadRelease early([&](std::function<void()>* work) {
        std::unique_lock lock(mutex);
        const bool wait = first; first = false;
        tasks.push_back(*work);
        if (wait) entered = true;
        changed.notify_all();
        if (wait) changed.wait(lock, [&] { return ran; }); // The engine thread runs it first.
        return true;
    });
    std::thread racing([&] { auto hold = early.Hold(&model, add, release); });
    racing.join();
    { std::unique_lock lock(mutex); Check(changed.wait_for(lock, Patience, [&] { return entered; })); }
    drain();
    Check(model.references == 1 && model.releasedOn == 0);
    { std::lock_guard lock(mutex); ran = true; }
    changed.notify_all();
    const auto deadline = std::chrono::steady_clock::now() + Patience;
    while (model.references) {
        { std::unique_lock lock(mutex); Check(changed.wait_until(lock, deadline, [&] { return !tasks.empty(); })); }
        drain();
    }
    Check(model.releasedOn == mainThread);
}
static void DestroyPending() {
    for (auto& callback : pending) if (callback.tagged) {
        const auto table = reinterpret_cast<std::uintptr_t*>(callback.tagged & ~std::uintptr_t{7});
        reinterpret_cast<void(*)(void*)>(table[3])(&callback); callback.tagged = 0;
    }
}
static bool copyBeforeFault;
static void FaultGet(void*, std::string, int, int, RawCallback* success, RawCallback* failure) {
    if (copyBeforeFault) { KeepCallback(success, pending[0]); KeepCallback(failure, pending[1]); }
    RaiseException(EXCEPTION_ACCESS_VIOLATION, 0, 0, nullptr);
}
static std::string Request(renium_functions::Input input, const std::string& first = {}, const std::string& second = {}) {
    input.reserved = renium_functions::NativeStringContract() | 1u << renium_functions::LayoutBits;
    input.firstSize = static_cast<std::uint32_t>(first.size()); input.secondSize = static_cast<std::uint32_t>(second.size());
    std::string bytes(reinterpret_cast<const char*>(&input), sizeof(input));
    bytes += first; bytes += second;
    bytes.append(reinterpret_cast<const char*>(proved.data()), sizeof(proved[0]));
    return bytes;
}
static int YieldCalls() {
    Calibrate();
    MainThreadRetirement();
    GuardedPayloads();
    UnprovedSites();
    for (unsigned mode : {1u, 2u, 5u}) for (unsigned outcome = 0; outcome < 4; ++outcome) {
        const std::string url(2048, 'u'), body = mode == 2 ? std::string(4096, 'b') : mode == 5 ? "multipart/form-data; boundary=x" : "";
        const auto function = mode == 1 ? reinterpret_cast<std::uintptr_t>(&Get)
            : mode == 2 ? reinterpret_cast<std::uintptr_t>(&Post) : reinterpret_cast<std::uintptr_t>(&Upload);
        // Beside a post's function stands another field, not an adjustment.
        std::uint64_t descriptor[]{123, function, mode == 5 ? 77u : 0u};
        renium_functions::Input input{};
        input.descriptor = reinterpret_cast<std::uintptr_t>(descriptor); input.table = 123;
        input.field = 8; input.function = function; input.mode = mode;
        input.enums[0] = 1; input.enums[1] = mode == 1 ? 2 : 3; input.enums[2] = 2;
        auto owner = std::make_shared<int>(1); std::weak_ptr<int> weak = owner;
        // A post reaches its receiver from the instance through the live
        // DataModel reference, sixteen bytes under the instance here.
        std::uintptr_t live[2]{reinterpret_cast<std::uintptr_t>(&calls), reinterpret_cast<std::uintptr_t>(owner.get())};
        void* target = &calls;
        if (mode == 5) {
            const auto reference = reinterpret_cast<std::uintptr_t>(live);
            std::memcpy(input.enums, &reference, sizeof(reference)); input.enums[2] = 16;
            target = reinterpret_cast<char*>(&calls) + 16;
        }
        const auto bytes = Request(input, url, body);
        const auto readable = [&](std::uintptr_t at, void* out, std::size_t size) {
            const auto within = [&](std::uintptr_t from, std::size_t length) { return at >= from && at + size <= from + length; };
            if (!within(input.descriptor, sizeof(descriptor)) && !within(reinterpret_cast<std::uintptr_t>(live), sizeof(live))) return false;
            std::memcpy(out, reinterpret_cast<void*>(at), size); return true;
        };
        if (mode == 5 && !outcome) {
            // No body, a receiver that is not the live DataModel, another owner.
            for (unsigned wrong = 0; wrong < 3; ++wrong) {
                auto changed = input;
                if (wrong == 1) changed.enums[2] = 8;
                auto other = std::make_shared<int>(2);
                bool refused = false;
                try {
                    const auto request = Request(changed, url, body);
                    renium_functions::Begin(target, wrong == 2 ? other : owner, request.data(), request.size(), readable,
                        wrong ? std::string(200000, 'b') : std::string());
                } catch (const std::runtime_error&) { refused = true; }
                Check(refused && renium_functions::completions.empty() && !pending[0].tagged);
            }
        }
        auto result = renium_functions::Begin(target, owner, bytes.data(), bytes.size(), readable,
            mode == 5 ? std::string(200000, 'b') : std::string());
        owner.reset(); Check(!weak.expired()); // Engine copies, not Wait, own the pins.
        if (outcome < 2) {
            std::thread delivery([outcome] { Deliver(pending[outcome], outcome ? "HTTP 403 " + std::string(60000, 'e') : std::string(8192, 'r')); });
            if (!outcome) {
                const auto response = result->Wait(Patience);
                Check(response == std::string(8192, 'r'));
            } else {
                const auto response = result->Wait(Patience);
                Check(result->httpError && response == "HTTP 403 " + std::string(60000, 'e'));
            }
            delivery.join();
        } else if (outcome == 2) {
            bool timedOut = false;
            try { result->Wait(std::chrono::milliseconds(0)); }
            catch (const renium_functions::Failure& error) { timedOut = error.code == renium_functions::TimeoutCode; }
            Check(timedOut);
        } // outcome 3 deliberately skips Wait (submission-timeout race).
        result.reset();
        if (outcome >= 2) {
            Check(!weak.expired() && !renium_functions::completions.empty());
            if (outcome == 3) {
                Deliver(pending[0], "late answer after task disposal");
                Check(weak.expired() && renium_functions::completions.empty());
            }
            // Callback destruction without an answer is sufficient, even after
            // the deadline and after the transport task/result have disappeared.
            DestroyPending();
        } else DestroyPending();
        Check(weak.expired() && renium_functions::completions.empty());
    }
    for (bool copy : {false, true}) {
        copyBeforeFault = copy;
        std::uint64_t descriptor[]{123, reinterpret_cast<std::uintptr_t>(&FaultGet), 0};
        renium_functions::Input input{};
        input.descriptor = reinterpret_cast<std::uintptr_t>(descriptor); input.table = 123;
        input.field = 8; input.function = descriptor[1]; input.mode = 1;
        const auto bytes = Request(input);
        auto owner = std::make_shared<int>(1); std::weak_ptr<int> weak = owner;
        bool faulted = false;
        try {
            renium_functions::Begin(&calls, std::move(owner), bytes.data(), bytes.size(),
                [](std::uintptr_t at, void* out, std::size_t size) { std::memcpy(out, reinterpret_cast<void*>(at), size); return true; });
        } catch (const renium_functions::Failure& error) { faulted = error.code == renium_functions::InvocationCode && error.sent == 2; }
        Check(faulted && renium_functions::completions.empty());
        Check(weak.expired() != copy); // Engine copies still require their pins.
        DestroyPending(); Check(weak.expired());
    }
    std::vector<std::shared_ptr<renium_functions::RequestPins>> full;
    for (unsigned i = 0; i < 128; ++i) full.push_back(renium_functions::RegisterCompletion(std::make_shared<renium_functions::Completion>()));
    bool limited = false;
    try { renium_functions::RegisterCompletion(std::make_shared<renium_functions::Completion>()); }
    catch (const renium_functions::Failure& error) { limited = error.code == renium_functions::LimitCode && error.sent == 0; }
    Check(limited); full.clear(); Check(renium_functions::completions.empty());
    Check(calls == 12);
    return 0;
}

struct Receiver {
    std::array<std::uint64_t, 4> identity{11, 22, 33, 44};
    int lastDevice = 0;
    int lastKey = 0;
    int lastState = 0;
    float lastAxes[3]{};
    __declspec(noinline) std::string Documentation(std::string name) {
        return "https://developer.roblox.com/" + name;
    }
    __declspec(noinline) void GamepadConnect(int deviceId) {
        lastDevice = deviceId;
    }
    __declspec(noinline) void GamepadButton(int deviceId, int keyCode, int buttonState) {
        lastDevice = deviceId;
        lastKey = keyCode;
        lastState = buttonState;
    }
    __declspec(noinline) void GamepadAxis(int objectId, int keyCode, float x, float y, float z) {
        lastDevice = objectId;
        lastKey = keyCode;
        lastAxes[0] = x;
        lastAxes[1] = y;
        lastAxes[2] = z;
    }
    int events = 0;
    __declspec(noinline) void Key(bool down, int keyCode, bool repeated, std::shared_ptr<void> window) {
        Check(!repeated && !window);
        lastState = down;
        lastKey = keyCode;
        ++events;
    }
    __declspec(noinline) void MouseButton(int x, int y, int button, bool down, std::shared_ptr<void> window, int repeatCount) {
        Check(!window && repeatCount == 0);
        lastAxes[0] = static_cast<float>(x);
        lastAxes[1] = static_cast<float>(y);
        lastKey = button;
        lastState = down;
        ++events;
    }
};

static bool catches_package_getter_fault(unsigned char* cell, unsigned* reads, unsigned at) {
    const std::uintptr_t address = reinterpret_cast<std::uintptr_t>(cell);
    __try {
        renium_functions::ConfirmPackageFlag(address, [=] {
            if (++*reads == at) return *reinterpret_cast<volatile unsigned char*>(1) != 0;
            return *cell == 1;
        }, [](std::uintptr_t) { return true; });
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return GetExceptionCode() == EXCEPTION_ACCESS_VIOLATION;
    }
    return false;
}

bool package_flag_confirmation() {
    unsigned char cell = 0;
    const auto candidate = reinterpret_cast<std::uintptr_t>(&cell);
    auto writable = [](std::uintptr_t) { return true; };
    auto rejects = [&](auto get, auto allowed, const auto& inputs) {
        try { renium_functions::ConfirmPackageFlag(inputs, get, allowed); }
        catch (const std::runtime_error&) { return true; }
        return false;
    };
    unsigned reads = 0;
    if (!rejects([&] { ++reads; return false; }, writable, candidate) || cell != 0 || reads != 2) return false;
    reads = 0;
    if (!rejects([&]() -> bool { if (++reads == 2) throw std::runtime_error("getter refused"); return false; }, writable, candidate) || cell != 0) return false;
    reads = 0;
    if (!rejects([&] { ++reads; return false; }, [](std::uintptr_t) { return false; }, candidate) || cell != 0 || reads != 1) return false;
    reads = 0;
    cell = 1;
    if (!rejects([] { return false; }, writable, candidate) || cell != 1) return false;
    cell = 0;
    reads = 0;
    // One coincidental true answer must not confirm the candidate.
    if (!rejects([&] { return ++reads > 1; }, writable, candidate) || cell != 0 || reads != 3) return false;
    reads = 0;
    if (!rejects([&] { ++reads; return reads == 2; }, writable, candidate) || cell != 0 || reads != 4) return false;
    // A concurrent change must not be overwritten by restoration.
    reads = 0;
    if (!rejects([&] { if (++reads == 2) cell = 2; return false; }, writable, candidate) || cell != 2) return false;
    for (unsigned fault : {2, 3, 4}) {
        cell = 0; reads = 0;
        if (!catches_package_getter_fault(&cell, &reads, fault) || cell != 0 || reads != fault) return false;
    }
    cell = 0; reads = 0;
    if (!renium_functions::ConfirmPackageFlag(candidate, [&] { ++reads; return cell == 1; }, writable) || cell != 1 || reads != 4) return false;
    return true;
}

// What the helper reads from a request the daemon encoded.
static int Decode(const char* hex) {
    std::string bytes;
    for (; hex[0] && hex[1]; hex += 2) {
        unsigned value = 0;
        if (sscanf_s(hex, "%2x", &value) != 1) return 5;
        bytes.push_back(static_cast<char>(value));
    }
    renium_functions::Input input{};
    if (bytes.size() < sizeof(input)) return 5;
    std::memcpy(&input, bytes.data(), sizeof(input));
    try { renium_functions::ValidateCallContract(bytes.data(), bytes.size()); }
    catch (const std::exception&) { std::puts("refused"); return 0; }
    renium_functions::Sites sites;
    if (!renium_functions::ReadYieldSites(input, bytes.data(), bytes.size(), sites)) return 5;
    std::printf("mode=%u first=%.*s second=%.*s sites=", input.mode,
        static_cast<int>(input.firstSize), bytes.data() + sizeof(input),
        static_cast<int>(input.secondSize), bytes.data() + sizeof(input) + input.firstSize);
    for (const auto& site : sites) std::printf("%llx:%llx,", static_cast<unsigned long long>(site[0]), static_cast<unsigned long long>(site[1]));
    std::puts("");
    return 0;
}

int main(int argc, char** argv) {
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    _set_error_mode(_OUT_TO_STDERR);
    _set_abort_behavior(0, _CALL_REPORTFAULT);
    if (argc > 1 && !std::strcmp(argv[1], "--contract")) { std::printf("%u\n", renium_functions::NativeStringContract()); return 0; }
    if (argc > 2 && !std::strcmp(argv[1], "--decode")) return Decode(argv[2]);
    if (argc > 1) return YieldCalls();
    // Refuse even a stale/direct helper request before any engine memory read:
    // a wrong layout, and the right layout with no proved site or a missing one.
    const auto layout = renium_functions::NativeStringContract();
    for (unsigned mode : {1u, 2u, 5u}) for (auto contract : {0u, 2u, layout ^ (1u << 8), layout, layout | 1u << renium_functions::LayoutBits,
            (layout ^ (1u << 8)) | 1u << renium_functions::LayoutBits}) {
        renium_functions::Input input{};
        input.mode = mode;
        input.reserved = contract;
        input.function = 1;
        unsigned reads = 0;
        bool refused = false;
        try {
            renium_functions::Begin(nullptr, {}, reinterpret_cast<const char*>(&input), sizeof(input),
                [&](std::uintptr_t, void*, std::size_t) { ++reads; return false; });
        } catch (const std::runtime_error& error) {
            refused = std::strstr(error.what(), "yield-call-contract") != nullptr;
        }
        if (!refused || reads) return 4;
    }
    if (!package_flag_confirmation()) return 3;
    Receiver receiver;
    const auto identity = receiver.identity;
    auto member = &Receiver::Documentation;
    std::uint64_t address = 0;
    static_assert(sizeof(member) == sizeof(address));
    std::memcpy(&address, &member, sizeof(address));
    std::array<std::uint64_t, 128> descriptor{};
    descriptor[0] = 123;
    for (unsigned field : {16, 64, 768}) {
    descriptor[field / 8] = address;
    for (unsigned index = 0; index < 32; ++index) {
        const std::string name(index % 2 ? 100 : 3, 'x');
        renium_functions::Input input{};
        input.descriptor = reinterpret_cast<std::uintptr_t>(descriptor.data());
        input.table = descriptor[0];
        input.field = field;
        input.mode = 3;
        input.function = address;
        input.firstSize = static_cast<std::uint32_t>(name.size());
        std::vector<char> bytes(sizeof(input) + name.size());
        std::memcpy(bytes.data(), &input, sizeof(input));
        std::memcpy(bytes.data() + sizeof(input), name.data(), name.size());
        auto read = [&](std::uint64_t pointer, void* output, std::size_t size) {
                if (pointer < input.descriptor || pointer + size > input.descriptor + sizeof(descriptor)) return false;
                std::memcpy(output, reinterpret_cast<void*>(pointer), size);
                return true;
            };
        auto completion = renium_functions::Begin(&receiver, {}, bytes.data(), bytes.size(), read);
        if (completion->Wait(std::chrono::milliseconds(1)) != "https://developer.roblox.com/" + name
            || receiver.identity != identity) {
            std::fprintf(stderr, "Function return changed the receiver or response at call %u\n", index);
            return 1;
        }
        descriptor[field / 8 + 1] = 1;
        bool refused = false;
        try { renium_functions::Begin(&receiver, {}, bytes.data(), bytes.size(), read); }
        catch (const std::runtime_error&) { refused = true; }
        descriptor[field / 8 + 1] = 0;
        if (!refused || receiver.identity != identity) return 2;
    }
    }
    auto gamepadCall = [&](std::uint32_t mode, std::uint64_t fn, std::uint32_t a, std::uint32_t b, std::uint32_t c, const void* extra, std::size_t extraSize) {
        std::array<std::uint64_t, 16> desc{};
        desc[0] = 456;
        desc[2] = fn;
        renium_functions::Input input{};
        input.descriptor = reinterpret_cast<std::uintptr_t>(desc.data());
        input.table = desc[0];
        input.field = 16;
        input.mode = mode;
        input.function = fn;
        input.enums[0] = a;
        input.enums[1] = b;
        input.enums[2] = c;
        input.firstSize = static_cast<std::uint32_t>(extraSize);
        std::vector<char> bytes(sizeof(input) + extraSize);
        std::memcpy(bytes.data(), &input, sizeof(input));
        if (extraSize) std::memcpy(bytes.data() + sizeof(input), extra, extraSize);
        auto read = [&](std::uint64_t pointer, void* output, std::size_t size) {
            if (pointer < input.descriptor || pointer + size > input.descriptor + sizeof(desc)) return false;
            std::memcpy(output, reinterpret_cast<void*>(pointer), size);
            return true;
        };
        return renium_functions::Begin(&receiver, {}, bytes.data(), bytes.size(), read);
    };
    auto connectFn = &Receiver::GamepadConnect;
    auto buttonFn = &Receiver::GamepadButton;
    auto axisFn = &Receiver::GamepadAxis;
    std::uint64_t connectAddr = 0, buttonAddr = 0, axisAddr = 0;
    std::memcpy(&connectAddr, &connectFn, sizeof(connectAddr));
    std::memcpy(&buttonAddr, &buttonFn, sizeof(buttonAddr));
    std::memcpy(&axisAddr, &axisFn, sizeof(axisAddr));
    Check(gamepadCall(6, connectAddr, 12345, 0, 0, nullptr, 0)->Wait(std::chrono::milliseconds(1)) == "ok");
    Check(receiver.lastDevice == 12345 && receiver.identity == identity);
    Check(gamepadCall(7, connectAddr, 6789, 0, 0, nullptr, 0)->Wait(std::chrono::milliseconds(1)) == "ok");
    Check(receiver.lastDevice == 6789 && receiver.identity == identity);
    Check(gamepadCall(8, buttonAddr, 12345, 1002, 1, nullptr, 0)->Wait(std::chrono::milliseconds(1)) == "ok");
    Check(receiver.lastDevice == 12345 && receiver.lastKey == 1002 && receiver.lastState == 1 && receiver.identity == identity);
    const float axes[3]{0.5f, -1.0f, 0.7f};
    Check(gamepadCall(9, axisAddr, 12345, 1016, 0, axes, sizeof(axes))->Wait(std::chrono::milliseconds(1)) == "ok");
    Check(receiver.lastDevice == 12345 && receiver.lastKey == 1016 && receiver.lastAxes[0] == 0.5f && receiver.lastAxes[1] == -1.0f && receiver.lastAxes[2] == 0.7f && receiver.identity == identity);
    const float nanAxes[3]{std::numeric_limits<float>::quiet_NaN(), 0.0f, 0.0f};
    bool nanRefused = false;
    try { gamepadCall(9, axisAddr, 12345, 1016, 0, nanAxes, sizeof(nanAxes)); }
    catch (const std::runtime_error&) { nanRefused = true; }
    Check(nanRefused);
    auto keyFn = &Receiver::Key;
    auto mouseFn = &Receiver::MouseButton;
    std::uint64_t keyAddr = 0, mouseAddr = 0;
    std::memcpy(&keyAddr, &keyFn, sizeof(keyAddr));
    std::memcpy(&mouseAddr, &mouseFn, sizeof(mouseAddr));
    for (unsigned down : {1u, 0u}) {
        Check(gamepadCall(12, keyAddr, down, 49, 0, nullptr, 0)->Wait(std::chrono::milliseconds(1)) == "ok");
        Check(receiver.lastKey == 49 && receiver.lastState == static_cast<int>(down) && receiver.identity == identity);
        Check(gamepadCall(13, mouseAddr, 600, static_cast<unsigned>(-4), 2 << 1 | down, nullptr, 0)->Wait(std::chrono::milliseconds(1)) == "ok");
        Check(receiver.lastAxes[0] == 600.0f && receiver.lastAxes[1] == -4.0f && receiver.lastKey == 2
            && receiver.lastState == static_cast<int>(down) && receiver.identity == identity);
    }
    Check(receiver.events == 4);
    bool sizedRefused = false;
    try { gamepadCall(12, keyAddr, 1, 49, 0, axes, sizeof(axes)); }
    catch (const std::runtime_error&) { sizedRefused = true; }
    Check(sizedRefused && receiver.events == 4);
    {
        struct FakeBuffer {
            std::string content;
            virtual ~FakeBuffer() = default;
            virtual std::size_t Size() const { return content.size(); }
            virtual const char* Data() const { return content.data(); }
        };
        struct FakeHttpStatusError : std::runtime_error {
            std::shared_ptr<FakeBuffer> body;
            int status;
            FakeHttpStatusError(const std::string& msg, std::shared_ptr<FakeBuffer> b, int s)
                : std::runtime_error(msg), body(std::move(b)), status(s) {}
        };
        struct FakeHttp {
            std::string url;
            int reqType = -1;
            int extra = -1;
            bool constructed = false;
        };
        static bool lastCompress = true;
        static int dtorCalls = 0;
        static int scenario = 0;
        auto fakeCtor = +[](void* mem, const std::string* url, int reqType, int extra) {
            auto* h = new (mem) FakeHttp{};
            h->url = *url;
            h->reqType = reqType;
            h->extra = extra;
            h->constructed = true;
        };
        auto fakeDtor = +[](void* mem) {
            auto* h = static_cast<FakeHttp*>(mem);
            Check(h->constructed);
            h->~FakeHttp();
            ++dtorCalls;
        };
        auto fakePost = +[](void* mem, const std::string* body, const std::string* contentType,
                            bool compress, const renium_functions::PostCallback* cb, bool b1, bool b2) {
            auto* h = static_cast<FakeHttp*>(mem);
            Check(h->constructed && h->reqType == 0 && h->extra == 0);
            Check(*body == "png-payload" && *contentType == "multipart/form-data; boundary=x");
            Check(!b1 && b2);
            lastCompress = compress;
            Check((cb->tagged & 7) == 6);
            const auto* ops = reinterpret_cast<const renium_functions::PostCallback::Operations*>(cb->tagged & ~std::uintptr_t{7});
            if (scenario == 0) {
                auto buf = std::make_shared<FakeBuffer>();
                buf->content = "{\"path\":\"operations/99\"}";
                ops->invoke(cb, &buf, nullptr);
            } else if (scenario == 1) {
                auto buf = std::make_shared<FakeBuffer>();
                buf->content = "{\"code\":\"INVALID_ARGUMENT\",\"message\":\"Bad image\"}";
                FakeHttpStatusError err("HTTP 400 (Bad Request)", buf, 400);
                ops->invoke(cb, nullptr, &err);
            } else if (scenario == 2) {
                std::runtime_error err("HttpError: ConnectFail");
                ops->invoke(cb, nullptr, &err);
            } else {
                FakeHttpStatusError err("HTTP 500 (Internal Server Error)", nullptr, 500);
                ops->invoke(cb, nullptr, &err);
            }
        };
        FakeHttpStatusError proto("HTTP 400", nullptr, 400);
        const std::uintptr_t statusVtable = *reinterpret_cast<const std::uintptr_t*>(&proto);
        const std::uint32_t bodyOff = static_cast<std::uint32_t>(
            reinterpret_cast<const char*>(&proto.body) - reinterpret_cast<const char*>(&proto));
        renium_functions::PostPlan plan{
            reinterpret_cast<std::uint64_t>(fakeCtor),
            reinterpret_cast<std::uint64_t>(fakePost),
            reinterpret_cast<std::uint64_t>(fakeDtor),
            static_cast<std::uint64_t>(statusVtable),
            bodyOff, 8, 16, 8
        };
        std::array<std::uint64_t, 16> desc{};
        desc[0] = 777;
        desc[2] = 0x123456;
        auto owner = std::make_shared<int>(1);
        std::uintptr_t live[2]{reinterpret_cast<std::uintptr_t>(&receiver), reinterpret_cast<std::uintptr_t>(owner.get())};
        const std::string url = "https://apis.roblox.com/assets/user-auth/v1/assets";
        const std::string ct = "multipart/form-data; boundary=x";
        renium_functions::Input input{};
        input.descriptor = reinterpret_cast<std::uintptr_t>(desc.data());
        input.table = desc[0];
        input.field = 16;
        input.mode = 10;
        input.function = desc[2];
        const auto liveRef = reinterpret_cast<std::uintptr_t>(live);
        std::memcpy(input.enums, &liveRef, sizeof(liveRef));
        input.enums[2] = 0;
        input.firstSize = static_cast<std::uint32_t>(url.size());
        input.secondSize = static_cast<std::uint32_t>(ct.size());
        input.reserved = renium_functions::NativeStringContract();
        std::vector<char> bytes(sizeof(input) + url.size() + ct.size() + sizeof(plan));
        std::memcpy(bytes.data(), &input, sizeof(input));
        std::memcpy(bytes.data() + sizeof(input), url.data(), url.size());
        std::memcpy(bytes.data() + sizeof(input) + url.size(), ct.data(), ct.size());
        std::memcpy(bytes.data() + sizeof(input) + url.size() + ct.size(), &plan, sizeof(plan));
        auto read = [&](std::uint64_t pointer, void* output, std::size_t size) {
            std::memcpy(output, reinterpret_cast<const void*>(pointer), size);
            return true;
        };
        for (int s = 0; s < 4; ++s) {
            scenario = s;
            lastCompress = true;
            const int beforeDtor = dtorCalls;
            auto comp = renium_functions::Begin(&receiver, owner, bytes.data(), bytes.size(), read, "png-payload");
            const auto out = comp->Wait(std::chrono::milliseconds(100));
            Check(!lastCompress && dtorCalls == beforeDtor + 1);
            if (s == 0) Check(!comp->httpError && out == "{\"path\":\"operations/99\"}");
            else if (s == 1) Check(comp->httpError && out == "HTTP 400 (Bad Request): {\"code\":\"INVALID_ARGUMENT\",\"message\":\"Bad image\"}");
            else if (s == 2) Check(comp->httpError && out == "HttpError: ConnectFail");
            else Check(comp->httpError && out == "HTTP 500 (Internal Server Error)");
        }
    }
    {
        struct PublishReceiver {
            std::uint64_t magic = 0x5055424C49534821ull;
            std::int64_t universe = 0;
            std::int64_t place = 0;
            std::int64_t group = -1;
            bool isPublish = false;
            renium_functions::EmptyVariant variant{};
            bool willRetry = true;
            bool allowOpen = true;
            void PublishAs(
                std::int64_t universeId,
                std::int64_t placeId,
                std::int64_t groupId,
                bool publish,
                renium_functions::EmptyVariant publishParameters,
                bool retry,
                bool openNew) {
                universe = universeId;
                place = placeId;
                group = groupId;
                isPublish = publish;
                variant = publishParameters;
                willRetry = retry;
                allowOpen = openNew;
            }
            void FaultingPublishAs(
                std::int64_t, std::int64_t, std::int64_t, bool,
                renium_functions::EmptyVariant, bool, bool) {
                volatile int* bad = nullptr;
                *bad = 1;
            }
        };
        PublishReceiver pub{};
        auto callPublishAs = [&](std::uint64_t fn, std::uint32_t isPublish, std::uint32_t retry, std::uint32_t openNew,
                                 std::int64_t universeId, std::int64_t placeId, std::int64_t groupId,
                                 std::uint64_t voidType, std::uint32_t reserved = 0, std::size_t payloadSize = 32) {
            std::array<std::uint64_t, 16> desc{};
            desc[0] = 789;
            desc[2] = fn;
            renium_functions::Input input{};
            input.descriptor = reinterpret_cast<std::uintptr_t>(desc.data());
            input.table = desc[0];
            input.field = 16;
            input.mode = 11;
            input.function = fn;
            input.enums[0] = isPublish;
            input.enums[1] = retry;
            input.enums[2] = openNew;
            input.firstSize = static_cast<std::uint32_t>(payloadSize);
            input.reserved = reserved;
            std::vector<char> payload(32, 0);
            std::int64_t ids[3]{universeId, placeId, groupId};
            std::memcpy(payload.data(), ids, sizeof(ids));
            std::memcpy(payload.data() + sizeof(ids), &voidType, sizeof(voidType));
            std::vector<char> bytes(sizeof(input) + payloadSize);
            std::memcpy(bytes.data(), &input, sizeof(input));
            if (payloadSize) std::memcpy(bytes.data() + sizeof(input), payload.data(), payloadSize < 32 ? payloadSize : 32);
            auto read = [&](std::uint64_t pointer, void* output, std::size_t size) {
                if (pointer < input.descriptor || pointer + size > input.descriptor + sizeof(desc)) return false;
                std::memcpy(output, reinterpret_cast<void*>(pointer), size);
                return true;
            };
            return renium_functions::Begin(&pub, {}, bytes.data(), bytes.size(), read);
        };
        auto pubFn = &PublishReceiver::PublishAs;
        auto faultFn = &PublishReceiver::FaultingPublishAs;
        std::uint64_t pubAddr = 0, faultAddr = 0;
        std::memcpy(&pubAddr, &pubFn, sizeof(pubAddr));
        std::memcpy(&faultAddr, &faultFn, sizeof(faultAddr));
        const std::uint64_t fakeVoidType = 0x140001234ull;
        Check(callPublishAs(pubAddr, 1, 0, 0, 8420907710ll, 112966546347918ll, 0, fakeVoidType)
                  ->Wait(std::chrono::milliseconds(1)) == "ok");
        Check(pub.magic == 0x5055424C49534821ull
            && pub.universe == 8420907710ll
            && pub.place == 112966546347918ll
            && pub.group == 0
            && pub.isPublish
            && pub.variant.type == fakeVoidType
            && pub.variant.ops == 0
            && !pub.willRetry
            && !pub.allowOpen);
        for (std::uint64_t word : pub.variant.storage) Check(word == 0);

        Check(callPublishAs(pubAddr, 0, 0, 0, 42, 99, 0, fakeVoidType)
                  ->Wait(std::chrono::milliseconds(1)) == "ok");
        Check(pub.universe == 42 && pub.place == 99 && pub.group == 0 && !pub.isPublish && !pub.allowOpen);

        auto expectRefused = [&](auto&& fnCall) {
            bool refused = false;
            try { fnCall(); }
            catch (const std::runtime_error&) { refused = true; }
            Check(refused);
        };
        expectRefused([&] { callPublishAs(pubAddr, 1, 0, 0, 0, 99, 0, fakeVoidType); });
        expectRefused([&] { callPublishAs(pubAddr, 1, 0, 0, 42, 0, 0, fakeVoidType); });
        expectRefused([&] { callPublishAs(pubAddr, 1, 0, 0, 42, 99, -1, fakeVoidType); });
        expectRefused([&] { callPublishAs(pubAddr, 1, 0, 0, 42, 99, 0, 0); });
        expectRefused([&] { callPublishAs(pubAddr, 2, 0, 0, 42, 99, 0, fakeVoidType); });
        expectRefused([&] { callPublishAs(pubAddr, 1, 0, 0, 42, 99, 0, fakeVoidType, 1); });
        expectRefused([&] { callPublishAs(pubAddr, 1, 0, 0, 42, 99, 0, fakeVoidType, 0, 24); });

        bool faultCaught = false;
        try { callPublishAs(faultAddr, 1, 0, 0, 42, 99, 0, fakeVoidType); }
        catch (const renium_functions::Failure& failure) {
            faultCaught = failure.code == renium_functions::InvocationCode;
        }
        Check(faultCaught);
    }
    return 0;
}
