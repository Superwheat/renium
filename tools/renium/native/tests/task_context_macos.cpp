#include <cassert>
#include <cstring>
#include <map>
#include <string>
#include "../renium_task_context_macos.h"
#include "../renium_tagged_callback.h"

using namespace renium_task_context;
int main() {
    std::map<std::uintptr_t, std::uintptr_t> memory{{0x1050, 0x2003}, {0x2040, 0x3000}, {0x3000, 0x4000},
        {0x4080, 0x104b03e30}, {0x3020, 0x800}, {0x3028, 0x900}};
    std::map<std::uintptr_t, std::string> types{{0x2000, "N3RBX13EngineContextE"}, {0x3000, "N3RBX16DataModelManagerE"}};
    Queue queue{0x40, 0x104b03e30, 0x80, 0x20};
    const auto find = [&]() {
        return ContextForModel(0x1000, 0x800, 0x900, 0x70, queue,
            [&](auto at, auto& value) { auto i = memory.find(at); if (i == memory.end()) return false; value = i->second; return true; },
            [&](auto at, const char* type) { return types[at] == type; });
    };
    assert(find() == 0x2000);
    memory[0x3020] = 0x808; assert(!find()); // another DataModel/subobject
    memory[0x3020] = 0x800; memory[0x3028] = 0x908; assert(!find()); // stale/shared owner mismatch
    memory[0x3028] = 0x900; types[0x2000] = "secondary subobject"; assert(!find());
    types[0x2000] = "N3RBX13EngineContextE";
    memory[0x4080] = 0x104b03e34; assert(!find()); // another method queues, or it was replaced
    memory[0x4080] = queue.method;
    memory[0x1060] = 0x5000; memory[0x5040] = 0x3000; types[0x5000] = types[0x2000]; assert(!find());
    memory.erase(0x1050); assert(find() == 0x5000); // relocated field, no fixed 0x50 locator
    memory.erase(0x1060); memory[0x1070] = 0x5000; assert(!find()); // outside proven Instance prefix
    // Emulate Studio moving, invoking, then releasing an inline capture after
    // its initiating caller has returned (also covers cancellation/no invoke).
    for (bool invoke : {true, false}) {
        unsigned calls = 0; auto hold = std::make_shared<int>(7); std::weak_ptr<int> weak = hold;
        alignas(8) unsigned char queued[32]{};
        struct Table { void(*invoke)(void*); void(*copy)(void*, const void*); void(*move)(void*, void*); void(*destroy)(void*); };
        const Table* table = nullptr;
        {
            renium_tagged::Callback<> work{[hold, &calls] { ++calls; }}; hold.reset();
            auto raw = reinterpret_cast<unsigned char*>(&work);
            std::uintptr_t tag; std::memcpy(&tag, raw + 24, 8); assert((tag & 7) == 6);
            table = reinterpret_cast<const Table*>(tag & ~std::uintptr_t{7});
            table->move(queued, raw); table->destroy(raw); std::memset(raw + 24, 0, 8);
        }
        assert(!weak.expired()); if (invoke) table->invoke(queued); table->destroy(queued);
        assert(weak.expired() && calls == (invoke ? 1u : 0u));
    }
}
