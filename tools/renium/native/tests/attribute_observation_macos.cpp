#include <array>
#include <cassert>
#include <cstdint>
#include <cstring>
#include <functional>
#include <stdexcept>
#include <string_view>

struct Owner { bool alive = true; };
namespace renium_history {
struct WeakOwner {
    void* owner;
    explicit WeakOwner(void* value) : owner(value) {}
};
}
#include "../renium_attribute_observation_macos.h"
using namespace renium_attribute_observation;

struct Listener { void (*function)(void*, const Shared*, std::uintptr_t); std::uintptr_t adjustment; void* object; };
static Listener connected{};
static std::vector<void*> heard;
static Connection Connect(void* signal, const void* listener) {
    assert(signal == &connected);
    std::memcpy(&connected, listener, sizeof(connected));
    Connection made;
    made.slot = &connected;
    return made;
}
static void Assign(Connection* to, const Connection* from) {
    if (to->slot) connected = {};
    to->slot = from->slot;
}
static void Fire(void* event, const Shared* value) {
    assert(event == &heard);
    heard.push_back(value->instance);
}

int main() {
    constexpr std::uintptr_t attributes = 0x1230, parentOffset = 8;
    using Instance = std::array<void*, 2>;
    Instance model{}, service{nullptr, &model}, other{nullptr, &model}, folder{nullptr, &service}, part{nullptr, &folder},
        elsewhere{nullptr, &other}, relay{nullptr, &other};
    Owner owner;
    const auto address = [](const void* at) { return reinterpret_cast<std::uintptr_t>(at); };
    struct { Request request; std::uintptr_t services[1]; } input{
        {address(&connected), address(reinterpret_cast<void*>(&Connect)), address(reinterpret_cast<void*>(&Assign)), attributes,
            address(&heard), address(reinterpret_cast<void*>(&Fire)), 1}, {address(&service)}};
    const auto read = [](std::uintptr_t at, void* output, std::size_t size) {
        std::memcpy(output, reinterpret_cast<void*>(at), size); return true;
    };
    const auto begin = [&] {
        auto task = std::make_shared<Observation>();
        Observation::Begin(task, {reinterpret_cast<const char*>(&input), sizeof(input)}, address(&relay), &owner, parentOffset,
            address(&model), read, +[](void* held) { return std::shared_ptr<void>(static_cast<Owner*>(held)->alive ? held : nullptr, [](void*) {}); });
        return task;
    };
    const auto change = [&](Instance& instance, std::uintptr_t member) {
        const Shared shared{&instance, nullptr};
        heard.clear();
        connected.function(connected.object, &shared, member);
        return heard.size();
    };
    auto task = begin();
    const std::weak_ptr<Observation> left = task;
    assert(heard == std::vector<void*>{&relay});
    assert(change(part, attributes) == 1 && heard[0] == &part);
    assert(change(service, attributes) == 1);
    assert(!change(part, attributes + 8) && !change(elsewhere, attributes) && !change(relay, attributes) && !change(model, attributes));
    owner.alive = false;
    assert(!change(part, attributes));
    owner.alive = true;
    heard.clear();
    task->Finish();
    assert(!connected.function && heard == std::vector<void*>{nullptr});
    task->Finish();
    assert(heard.size() == 1);
    task.reset();
    assert(left.expired());

    service[1] = &other;
    bool refused = false;
    try { begin(); } catch (const std::runtime_error&) { refused = true; }
    assert(refused && !connected.function);
}
