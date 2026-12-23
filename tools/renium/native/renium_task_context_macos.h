#pragma once
#include <cstdint>
#include <optional>
#include <set>

// The host finds in Studio's executable how a context queues work on its place.
// In a running Studio exactly one context must do that for this very place.
namespace renium_task_context {
struct Queue {
    std::uint64_t manager; // where a context holds its DataModelManager
    std::uint64_t method;  // the manager's method that queues, as loaded
    std::uint64_t slot;    // its place in the manager's method table
    std::uint64_t model;   // where the manager holds its place and that one's owner
};
template<class Read, class Object>
std::optional<std::uintptr_t> ContextForModel(std::uintptr_t instance, std::uintptr_t model, std::uintptr_t owner,
    std::size_t prefix, const Queue& queue, Read read, Object object) {
    if (prefix > 4096 || queue.manager < 8 || queue.manager > 4096 || queue.slot > 4096 || queue.model < 8 || queue.model > 4096)
        return {};
    std::set<std::uintptr_t> matches;
    for (std::size_t field = 24; field + 8 <= prefix; field += 8) {
        std::uintptr_t context = 0, manager = 0, table = 0, method = 0, boundModel = 0, boundOwner = 0;
        if (!read(instance + field, context)) continue;
        context &= ~std::uintptr_t{7};
        if (!object(context, "N3RBX13EngineContextE") || !read(context + queue.manager, manager) ||
            !object(manager, "N3RBX16DataModelManagerE") || !read(manager, table) ||
            !read(table + queue.slot, method) || method != queue.method ||
            !read(manager + queue.model, boundModel) || boundModel != model ||
            !read(manager + queue.model + 8, boundOwner) || boundOwner != owner) continue;
        matches.insert(context);
    }
    if (matches.size() != 1) return {};
    return *matches.begin();
}
}
