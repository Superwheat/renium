#pragma once
#include <chrono>
#include <cstdint>
#include <cstring>
#include <exception>
#include <stdexcept>
#include <string>
#include <vector>

// Fields of many instances in one engine task. Every target is checked where
// it stands before any is changed; each field is read, and set when it holds
// another text. The host resolved all addresses and reads back. The answer
// ends with the last field that fit in the task's share of a frame; the host
// asks for the rest.
namespace renium_property_many {
constexpr std::chrono::milliseconds kShare{10};
struct Header { std::uint32_t nodes, bindings, rows, reserved; };
// `parent` is the place of an earlier node plus one, 0 for the DataModel.
struct Node { std::uint64_t instance, owner, parent; };
// What an instance holds of itself.
struct Object { std::uint64_t classDescriptor, self, owner, parent; };
struct Binding { std::uint64_t classDescriptor, descriptor, table, getter, setter, getterSlot, setterSlot; };
// `size` bytes of text to set follow the rows, in their order.
struct Row { std::uint32_t node, binding, writes, size; };
// `size` bytes follow: what the field held, or why it failed.
struct Result { std::uint32_t failed, set, size; };

template <class T>
std::vector<T> Take(const std::string& input, std::size_t& at, std::size_t count) {
    if (count > (input.size() - at) / sizeof(T)) throw std::runtime_error("Truncated property batch");
    std::vector<T> values(count);
    if (count) std::memcpy(values.data(), input.data() + at, count * sizeof(T));
    at += count * sizeof(T);
    return values;
}

template <class Engine>
std::string Run(Engine& engine, const std::string& input) {
    std::size_t at = 0;
    const auto header = Take<Header>(input, at, 1)[0];
    const auto nodes = Take<Node>(input, at, header.nodes);
    const auto bindings = Take<Binding>(input, at, header.bindings);
    const auto rows = Take<Row>(input, at, header.rows);
    for (const auto& binding : bindings) engine.Check(binding);
    std::vector<std::uint64_t> classes;
    classes.reserve(nodes.size());
    for (const auto& node : nodes) {
        if (node.parent > classes.size()) throw std::runtime_error("Invalid property batch");
        const Object held = engine.Read(node.instance);
        if (held.parent != (node.parent ? nodes[node.parent - 1].instance : engine.model) ||
            held.self != node.instance || held.owner != node.owner)
            throw std::runtime_error("A property target was removed or moved");
        classes.push_back(held.classDescriptor);
    }
    for (const auto& row : rows)
        if (row.node >= nodes.size() || row.binding >= bindings.size() || (row.writes && !bindings[row.binding].setter) ||
            classes[row.node] != bindings[row.binding].classDescriptor)
            throw std::runtime_error("A property target or its descriptor was replaced");
    // The share is for the fields: the checks cost the same however few fit.
    const auto end = engine.Now() + kShare;
    std::string output;
    for (const auto& row : rows) {
        if (!output.empty() && engine.Now() >= end) break;
        const auto text = Take<char>(input, at, row.size);
        const auto& node = nodes[row.node];
        const auto& binding = bindings[row.binding];
        Result result{};
        std::string held;
        try {
            const auto owner = engine.Retain(node.owner);
            if (!owner) throw std::runtime_error("The property target expired");
            held = engine.Get(binding, node.instance);
            const std::string wanted(text.begin(), text.end());
            if (row.writes && held != wanted) {
                if (!engine.Set(binding, node.instance, wanted)) throw std::runtime_error("Studio rejected the property value");
                result.set = 1;
            }
            if (held.size() > 65536) throw std::runtime_error("The property value exceeds 64 KiB");
        }
        catch (const std::exception& error) { result.failed = 1; held = error.what(); }
        catch (...) { result.failed = 1; held = "Studio raised an unknown exception"; }
        result.size = static_cast<std::uint32_t>(held.size());
        output.append(reinterpret_cast<const char*>(&result), sizeof(result)).append(held);
    }
    return output;
}
}
