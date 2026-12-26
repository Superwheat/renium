#include <cassert>
#include <map>
#include <memory>
#include "../renium_property_many.h"

using namespace renium_property_many;

// What an instance holds of itself, and one text of it.
struct Instance { Object object; std::string value; };

struct Engine {
    std::uint64_t model = 1;
    unsigned sets = 0, reads = 0, time = 100, asked = 0;
    std::map<std::string, std::shared_ptr<std::vector<Held>>> recordings;
    // The share is over after `time` more looks at the clock.
    std::chrono::steady_clock::time_point Now() { return std::chrono::steady_clock::time_point{asked++ > time ? kShare : std::chrono::milliseconds{}}; }
    void Check(const Binding& binding) { if (binding.table != 7) throw std::runtime_error("descriptor"); }
    Object Read(std::uint64_t instance) { ++reads; if (asked) throw std::logic_error("checked in the share"); return reinterpret_cast<Instance*>(instance)->object; }
    std::shared_ptr<int> Retain(std::uint64_t owner) { return owner == 13 ? nullptr : std::make_shared<int>(); }
    std::string Get(const Binding&, std::uint64_t instance) {
        const auto& value = reinterpret_cast<Instance*>(instance)->value;
        if (value == "throws") throw std::runtime_error("no text");
        if (value == "odd") throw 5;
        return value;
    }
    bool Set(const Binding&, std::uint64_t instance, const std::string& text) {
        ++sets;
        if (text == "refused") return false;
        if (text != "ignored") reinterpret_cast<Instance*>(instance)->value = text;
        return true;
    }
    std::shared_ptr<std::vector<Held>> SetsBack(const std::string& recording) {
        return recordings[recording] = std::make_shared<std::vector<Held>>();
    }
};

struct Batch {
    Instance instances[3];
    std::vector<Node> nodes;
    std::vector<Binding> bindings{{42, 6, 7, 8, 9, 0, 0}};
    std::vector<std::pair<Row, std::string>> rows;
    Batch() {
        for (unsigned i = 0; i < 3; ++i) {
            const auto address = reinterpret_cast<std::uint64_t>(&instances[i]);
            instances[i] = {{42, address, 100 + i, i ? nodes[0].instance : 1}, "old"};
            nodes.push_back({address, 100 + i, i ? 1u : 0u});
        }
    }
    void Read(unsigned node) { rows.push_back({{node, 0, 0, 0}, ""}); }
    void Write(unsigned node, std::string text) { rows.push_back({{node, 0, 1, static_cast<std::uint32_t>(text.size())}, text}); }
    std::string Bytes(const std::string& recording = "") const {
        std::string bytes, texts;
        const auto add = [&](const auto& value) { bytes.append(reinterpret_cast<const char*>(&value), sizeof(value)); };
        add(Header{static_cast<std::uint32_t>(nodes.size()), static_cast<std::uint32_t>(bindings.size()), static_cast<std::uint32_t>(rows.size()), static_cast<std::uint32_t>(recording.size())});
        for (const auto& node : nodes) add(node);
        for (const auto& binding : bindings) add(binding);
        for (const auto& row : rows) { add(row.first); texts += row.second; }
        return bytes + recording + texts;
    }
};

static std::vector<std::string> Answers(const std::string& output) {
    std::vector<std::string> answers;
    for (std::size_t at = 0; at < output.size();) {
        const auto result = Take<Result>(output, at, 1)[0];
        answers.push_back((result.failed ? "failed " : result.set ? "set " : "") + output.substr(at, result.size));
        at += result.size;
    }
    return answers;
}

int main() {
    Batch batch;
    batch.instances[2].value = "throws";
    batch.Write(0, "new"); batch.Write(1, "old"); batch.Read(2); batch.Write(1, "ignored"); batch.Write(1, "refused"); batch.Read(1);
    Engine engine;
    assert((Answers(Run(engine, batch.Bytes())) == std::vector<std::string>{
        "set old", "old", "failed no text", "set old", "failed Studio rejected the property value", "old"}));
    assert(engine.sets == 3 && engine.reads == 3 && batch.instances[0].value == "new");
    batch.instances[2].value = "odd";
    Engine again;
    assert(Answers(Run(again, batch.Bytes()))[2] == "failed Studio raised an unknown exception");

    // What a recorded task set is set back once, to what stood before the first.
    batch.instances[2].value = "throws";
    Batch twice;
    twice.Write(0, "new"); twice.Write(1, "old"); twice.Write(0, "newer"); twice.Write(1, "refused");
    Engine recorded;
    Run(recorded, twice.Bytes("push"));
    assert(twice.instances[0].value == "newer" && recorded.recordings.size() == 1 && recorded.recordings["push"]->size() == 3);
    const auto get = [&](std::uint64_t, std::uint64_t, std::uint64_t instance) { return recorded.Get({}, instance); };
    const auto set = [&](std::uint64_t, std::uint64_t, std::uint64_t instance, const std::string& text) { return recorded.Set({}, instance, text); };
    SetBack(*recorded.recordings["push"], get, set);
    assert(twice.instances[0].value == "old" && twice.instances[1].value == "old" && recorded.sets == 5);

    // Nothing is set unless every target still stands where the host found it.
    const auto refused = [](auto change) {
        Batch batch;
        batch.Write(0, "new"); batch.Write(2, "new");
        change(batch);
        Engine engine;
        try { Run(engine, batch.Bytes()); }
        catch (const std::runtime_error&) { return engine.sets == 0; }
        return false;
    };
    assert(!refused([](Batch&) {}));
    assert(refused([](Batch& b) { b.instances[2].object.parent = 99; }));
    assert(refused([](Batch& b) { b.instances[0].object.parent = 99; }));
    assert(refused([](Batch& b) { b.instances[2].object.classDescriptor = 43; }));
    assert(refused([](Batch& b) { b.instances[2].object.self = 0; }));
    assert(refused([](Batch& b) { b.instances[2].object.owner = 5; }));
    assert(refused([](Batch& b) { b.bindings[0].table = 0; }));
    assert(refused([](Batch& b) { b.bindings[0].setter = 0; }));
    assert(refused([](Batch& b) { b.nodes[1].parent = 2; }));
    assert(refused([](Batch& b) { b.rows[1].first.node = 3; }));
    // A task whose share is over answers the fields it came to. The share starts after the checks.
    for (unsigned time : {0u, 2u}) {
        Batch batch;
        for (unsigned i = 0; i < 4; ++i) batch.Write(0, std::to_string(i));
        Engine engine;
        engine.time = time;
        assert(Answers(Run(engine, batch.Bytes())).size() == time + 1 && engine.sets == time + 1);
    }
    const auto bytes = batch.Bytes();
    for (std::size_t size : {std::size_t{0}, sizeof(Header), bytes.size() - 1}) {
        Engine engine;
        try { Run(engine, bytes.substr(0, size)); assert(false); }
        catch (const std::runtime_error&) {}
    }
    return 0;
}
