// One leased subscription to a place's own signal of changes replaces an
// attribute listener per instance. It observes; other subscribers and Studio's
// own events are left alone.
#pragma once
#include <memory>
#include <stdexcept>
#include <utility>
#include <vector>

namespace renium_attribute_observation {
struct Shared { void* instance; void* owner; };
struct Request {
    std::uintptr_t signal, connect, assign, attributes; // the place's signal, and the member that is observed
    std::uintptr_t event, fire;                         // the signal of the relay
    std::uintptr_t count;                               // of the services that follow
};
static_assert(sizeof(Request) == 56);
// The engine returns one by address, as every class with a destructor.
struct Connection {
    void* slot = nullptr;
    ~Connection() {}
};

class Observation {
    Request request{};
    std::vector<std::uintptr_t> services;
    std::uintptr_t relay = 0, parentOffset = 0;
    std::unique_ptr<renium_history::WeakOwner> owner;
    std::shared_ptr<void> (*retain)(void*) = nullptr;
    Connection connection;
    // The signal holds a plain pointer. A place that closes takes its signal
    // along and leaves this small object behind.
    std::shared_ptr<Observation> connected;

    void Fire(const Shared& value) const {
        if (const auto held = retain(owner->owner))
            reinterpret_cast<void (*)(void*, const Shared*)>(request.fire)(reinterpret_cast<void*>(request.event), &value);
    }

    static void Changed(Observation* self, const Shared* changed, std::uintptr_t member) {
        auto instance = reinterpret_cast<std::uintptr_t>(changed->instance);
        if (member != self->request.attributes || instance == self->relay) return;
        for (; instance; instance = *reinterpret_cast<const std::uintptr_t*>(instance + self->parentOffset))
            for (const auto service : self->services)
                if (instance == service) return self->Fire(*changed);
    }

public:
    // On the place's own queue, with the relay already verified. The relay
    // hears of itself once it is connected, and of nothing at the end.
    template<class Read>
    static void Begin(const std::shared_ptr<Observation>& self, std::string_view input, std::uintptr_t relay, void* owner,
        std::uintptr_t parentOffset, std::uintptr_t model, Read read, std::shared_ptr<void> (*retain)(void*)) {
        auto& request = self->request;
        if (input.size() < sizeof(request)) throw std::runtime_error("Attribute observation request is truncated");
        std::memcpy(&request, input.data(), sizeof(request));
        input.remove_prefix(sizeof(request));
        if (!request.count || request.count > 256 || input.size() != request.count * 8)
            throw std::runtime_error("Invalid attribute observation services");
        self->services.resize(request.count);
        std::memcpy(self->services.data(), input.data(), input.size());
        for (const auto service : self->services) {
            std::uintptr_t parent = 0;
            if (!read(service + parentOffset, &parent, sizeof(parent)) || parent != model)
                throw std::runtime_error("An observed service was removed");
        }
        self->relay = relay;
        self->parentOffset = parentOffset;
        self->owner = std::make_unique<renium_history::WeakOwner>(owner);
        self->retain = retain;
        struct { void (*function)(Observation*, const Shared*, std::uintptr_t); std::uintptr_t adjustment; Observation* object; }
            listener{Changed, 0, self.get()};
        self->connected = self;
        new (&self->connection) Connection(reinterpret_cast<Connection (*)(void*, const void*)>(request.connect)(
            reinterpret_cast<void*>(request.signal), &listener));
        self->Fire({reinterpret_cast<void*>(relay), owner});
    }

    // On the place's own queue. The caller holds the observation.
    void Finish() {
        if (!connected) return;
        Fire({});
        const Connection none;
        reinterpret_cast<void (*)(Connection*, const Connection*)>(request.assign)(&connection, &none);
        connected.reset();
    }
};
}
