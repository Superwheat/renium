#if defined(_WIN32)
#include <Windows.h>
#else
#include <mach/mach.h>
#include <pthread.h>
#endif
#include <cassert>
#include "../renium_studio_terrain.h"

struct Terrain {
    std::string smooth, physics, acquisition = "Custom";
    unsigned physicsReadsBeforeSet = 0;
    bool physicsSetCalled = false;
};
using Field = std::string Terrain::*;
#if defined(_WIN32)
static void* Read(void* field, void* output, void* terrain) {
    auto& state = *static_cast<Terrain*>(terrain);
    const auto member = *static_cast<Field*>(field);
    if (member == &Terrain::physics && !state.physicsSetCalled) ++state.physicsReadsBeforeSet;
    return new (output) std::string(state.*member);
}
#else
static std::string Read(void* field, void* terrain) {
    auto& state = *static_cast<Terrain*>(terrain);
    const auto member = *static_cast<Field*>(field);
    if (member == &Terrain::physics && !state.physicsSetCalled) ++state.physicsReadsBeforeSet;
    return state.*member;
}
#endif
static void Set(void* field, void* target, const std::string* value) {
    auto& terrain = *static_cast<Terrain*>(target);
    const auto member = *static_cast<Field*>(field);
    if (member == &Terrain::physics) terrain.physicsSetCalled = true;
    terrain.*member = *value;
    if (member == &Terrain::smooth) terrain.acquisition = "Legacy";
}
static bool SetAcquisition(void* field, void* terrain, const std::string* value) {
    Set(field, terrain, value); return true;
}
static void Clear(void* terrain) { static_cast<Terrain*>(terrain)->smooth.clear(); }

static renium_terrain::Binding Bind(Field* field, std::uintptr_t setter) {
    return {reinterpret_cast<std::uintptr_t>(field), 0, reinterpret_cast<std::uintptr_t>(&Read), setter, 0, 0};
}
static std::string Grid(unsigned char material) {
    auto cells = std::make_unique<renium_terrain::Cells>();
    (*cells)[0] = material; (*cells)[1] = 255;
    std::string result("\1\5", 2);
    renium_terrain::Coordinate previous{};
    renium_terrain::Append(result, {}, previous, renium_terrain::Encode(*cells));
    return result;
}
static bool Rejected(const std::function<void()>& operation) {
    try { operation(); } catch (const std::runtime_error&) { return true; }
    return false;
}

static std::uint32_t currentAuthor = 2, heardFrom = 0;
static std::uint32_t* Author() { return &currentAuthor; }
static std::function<void()> look;
static void Hear(void*, void* change, void*, void*, void*, void* last) {
    if (!change || change != last) throw std::runtime_error("Studio rejected this change");
    heardFrom = currentAuthor;
    look();
}

int main() {
    Field smooth = &Terrain::smooth, physics = &Terrain::physics, acquisition = &Terrain::acquisition;
    Terrain terrain;
    auto write = std::make_shared<renium_terrain::Write>();
    write->terrain = &terrain;
    write->smooth = Bind(&smooth, reinterpret_cast<std::uintptr_t>(&Set));
    write->physics = Bind(&physics, reinterpret_cast<std::uintptr_t>(&Set));
    write->acquisition = Bind(&acquisition, reinterpret_cast<std::uintptr_t>(&SetAcquisition));
    write->clear.function = reinterpret_cast<std::uintptr_t>(&Clear);
    write->beforeSmooth = Grid(1); write->writtenSmooth = Grid(2);
    write->beforePhysics = "original cache"; write->writtenPhysics = "imported cache";
    terrain.smooth = write->writtenSmooth; terrain.physics = write->writtenPhysics;
    write->Check();
    // Deferred cooking changes only the derived grid, without another voxel edit.
    terrain.physics = "rebuilt cache";
    write->Check();
    write->Rollback();
    assert(terrain.smooth == write->beforeSmooth && terrain.physics == write->beforePhysics);
    assert(terrain.acquisition == "Custom");

    // A physics-only write has no voxel rebuild to account for a changed cache.
    auto physicsOnly = *write;
    physicsOnly.writtenSmooth = physicsOnly.beforeSmooth;
    terrain.physics = physicsOnly.writtenPhysics;
    physicsOnly.Check();
    terrain.physics = "outside cache";
    assert(Rejected([&] { physicsOnly.Check(); }));
    physicsOnly.Rollback();
    assert(terrain.physics == "outside cache");

    // A concurrent voxel edit must reject commit and survive its cancellation.
    terrain.smooth = Grid(3); terrain.physics = "outside voxel cache";
    const auto outsideSmooth = terrain.smooth;
    assert(Rejected([&] { write->Check(); }));
    auto model = std::make_shared<int>(0);
    struct Shared { void* instance; void* owner; } shared{};
    static_assert(sizeof(shared) == sizeof(model));
    std::memcpy(&shared, &model, sizeof(shared));
    auto weak = std::make_shared<renium_history::WeakOwner>(shared.owner);
    int history = 0;
    std::string token = "terrain-test";
    unsigned rollbacks = 0;
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, reinterpret_cast<std::uintptr_t>(shared.instance), weak,
        {[&] { ++rollbacks; write->Rollback(); }}, [write] { write->Check(); }, true, {}});
    renium_history::originalFinish = [](void* target, std::string*, std::uint32_t, renium_history::Options*) {
        ++*static_cast<int*>(target);
    };
    renium_history::Options options;
    assert(Rejected([&] { renium_history::ReniumHistoryFinish(&history, &token, 1, &options); }));
    assert(history == 0 && rollbacks == 0 && renium_history::registrations.contains(token));
    renium_history::ReniumHistoryFinish(&history, &token, 0, &options);
    assert(history == 1 && rollbacks == 1 && !renium_history::registrations.contains(token));
    assert(terrain.smooth == outsideSmooth && terrain.physics == "outside voxel cache");

    terrain.smooth = write->writtenSmooth; terrain.physics = "rebuilt cache";
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, reinterpret_cast<std::uintptr_t>(shared.instance), weak,
        {[&] { ++rollbacks; write->Rollback(); }}, [write] { write->Check(); }, true, {}});
    renium_history::ReniumHistoryFinish(&history, &token, 1, &options);
    assert(history == 2 && rollbacks == 1 && !renium_history::registrations.contains(token));
    assert(terrain.smooth == write->writtenSmooth && terrain.physics == "rebuilt cache");

    // Restoring the written PhysicsGrid at commit writes directly without
    // reading the invalidated cache first, then verifies the accepted bytes.
    write->restorePhysicsOnCommit = true;
    terrain.smooth = write->writtenSmooth;
    terrain.physics = "dirty cache";
    terrain.physicsReadsBeforeSet = 0;
    terrain.physicsSetCalled = false;
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, reinterpret_cast<std::uintptr_t>(shared.instance), weak,
        {[&] { ++rollbacks; write->Rollback(); }}, [write] { write->Check(); }, true, {}});
    renium_history::ReniumHistoryFinish(&history, &token, 1, &options);
    assert(history == 3 && rollbacks == 1 && !renium_history::registrations.contains(token));
    assert(terrain.physicsSetCalled && terrain.physicsReadsBeforeSet == 0);
    assert(terrain.physics == write->writtenPhysics);

    // Two Terrain writes under one token with a physics cache rebuild between
    // them: the second write's pre-check restores the first write's PhysicsGrid
    // before reading its baseline, so the second write matches the first write's
    // fingerprint and rolling back restores the restored grid and then the
    // original pre-transaction state.
    struct FakeVtable { std::uintptr_t getter; std::uintptr_t setter; };
    struct FakeProp { FakeVtable* vtable; Field member; };
    struct FakeClearObj { FakeClearObj* vtable; std::uintptr_t clear; };
#if defined(_WIN32)
    auto fakeRead = +[](void* obj, void* output, void* target) -> void* {
        return Read(&static_cast<FakeProp*>(obj)->member, output, target);
    };
#else
    auto fakeRead = +[](void* obj, void* target) -> std::string {
        return Read(&static_cast<FakeProp*>(obj)->member, target);
    };
#endif
    auto fakeSet = +[](void* obj, void* target, const std::string* value) {
        Set(&static_cast<FakeProp*>(obj)->member, target, value);
    };
    auto fakeSetAcq = +[](void* obj, void* target, const std::string* value) -> bool {
        return SetAcquisition(&static_cast<FakeProp*>(obj)->member, target, value);
    };
    FakeVtable smoothTable{reinterpret_cast<std::uintptr_t>(fakeRead), reinterpret_cast<std::uintptr_t>(fakeSet)};
    FakeVtable physicsTable{reinterpret_cast<std::uintptr_t>(fakeRead), reinterpret_cast<std::uintptr_t>(fakeSet)};
    FakeVtable acqTable{reinterpret_cast<std::uintptr_t>(fakeRead), reinterpret_cast<std::uintptr_t>(fakeSetAcq)};
    FakeProp smoothProp{&smoothTable, &Terrain::smooth};
    FakeProp physicsProp{&physicsTable, &Terrain::physics};
    FakeProp acqProp{&acqTable, &Terrain::acquisition};
    FakeClearObj clearObj{nullptr, reinterpret_cast<std::uintptr_t>(&Clear)};
    clearObj.vtable = &clearObj;
    const auto makeBinding = [](FakeProp* prop) {
        return renium_terrain::Binding{
            reinterpret_cast<std::uintptr_t>(prop),
            reinterpret_cast<std::uintptr_t>(prop->vtable),
            prop->vtable->getter,
            prop->vtable->setter,
            0,
            sizeof(std::uintptr_t),
        };
    };
    const auto makePayload = [&](const renium_terrain::Fingerprint& fp, std::uint32_t flags,
                                 const std::string& sm, const std::string& ph) {
        std::string buf;
        auto append = [&](const void* ptr, std::size_t n) {
            buf.append(reinterpret_cast<const char*>(ptr), n);
        };
        const auto sb = makeBinding(&smoothProp);
        const auto pb = makeBinding(&physicsProp);
        const auto cb = renium_terrain::ClearBinding{
            reinterpret_cast<std::uintptr_t>(&clearObj),
            reinterpret_cast<std::uintptr_t>(&clearObj),
            sizeof(std::uintptr_t),
            clearObj.clear,
        };
        const auto ab = makeBinding(&acqProp);
        append(&sb, sizeof(sb));
        append(&pb, sizeof(pb));
        append(&cb, sizeof(cb));
        append(&ab, sizeof(ab));
        append(fp.data(), fp.size());
        const std::uint32_t lens[4] = {
            static_cast<std::uint32_t>(token.size()),
            static_cast<std::uint32_t>(sm.size()),
            static_cast<std::uint32_t>(ph.size()),
            flags,
        };
        append(lens, sizeof(lens));
        buf.append(token);
        buf.append(sm);
        buf.append(ph);
        return buf;
    };
    const auto readMem = [](std::uintptr_t addr, void* out, std::size_t size) {
        std::memcpy(out, reinterpret_cast<const void*>(addr), size);
        return true;
    };
    terrain.smooth = Grid(1);
    terrain.physics = "pre-tx physics";
    terrain.acquisition = "Custom";
    const auto modelAddr = reinterpret_cast<std::uintptr_t>(shared.instance);
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, modelAddr, weak, {}, {}, false, {}});
    const auto baseProbe = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload({}, 4, "", ""), readMem);
    assert(!baseProbe.changed);
    const auto first = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload(baseProbe.fingerprint, 3, Grid(2), "first physics"), readMem);
    assert(first.changed && terrain.smooth == Grid(2) && terrain.physics == "first physics");
    // Studio's background voxel cook overwrites PhysicsGrid before the second write.
    terrain.physics = "rebuilt cache after first write";
    const auto second = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload(first.fingerprint, 3, Grid(3), "second physics"), readMem);
    assert(second.changed && terrain.smooth == Grid(3) && terrain.physics == "second physics");
    // Cancel the transaction: rollback unwinds write 2 (to write 1's restored
    // grid, not the rebuilt cache) and then write 1 (to the original state).
    renium_history::ReniumHistoryFinish(&history, &token, 0, &options);
    assert(history == 4 && !renium_history::registrations.contains(token));
    assert(terrain.smooth == Grid(1) && terrain.physics == "pre-tx physics");
    assert(terrain.acquisition == "Custom");

    // Also verify write 2's standalone rollback restores write 1's physics grid
    // (never the rebuilt cache) when write 1 has no prior rollback.
    terrain.smooth = Grid(1);
    terrain.physics = "pre-tx physics";
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, modelAddr, weak, {}, {}, false, {}});
    const auto base2 = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload({}, 4, "", ""), readMem);
    const auto w1 = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload(base2.fingerprint, 3, Grid(2), "first physics"), readMem);
    terrain.physics = "rebuilt cache after first write";
    // Strip write 1's rollback so cancelling runs ONLY write 2's rollback.
    renium_history::registrations.at(token).undo.clear();
    const auto w2 = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload(w1.fingerprint, 3, Grid(3), "second physics"), readMem);
    assert(w2.changed);
    renium_history::ReniumHistoryFinish(&history, &token, 0, &options);
    assert(terrain.smooth == Grid(2) && terrain.physics == "first physics");

    // A push that makes no step of its own is known by a token Studio never
    // sees. Cancelled, it sets back all it wrote, the last first, though one fails.
    std::string pushed = "__RTx:00000001", setBack;
    const auto keepUndo = [&](char name) {
        renium_history::KeepUndo(modelAddr, pushed, [&setBack, name] {
            setBack += name;
            if (name == 'b') throw std::runtime_error("not taken back");
        });
    };
    keepUndo('a');
    assert(renium_history::registrations.empty());
    renium_history::modelHistories[modelAddr] = {&history, weak};
    const auto engineCalls = history;
    for (const auto name : {'a', 'b', 'c'}) keepUndo(name);
    renium_history::ReniumHistoryFinish(&history, &pushed, 1, &options);
    keepUndo('a'); keepUndo('b'); keepUndo('c');
    assert(setBack.empty());
    assert(Rejected([&] { renium_history::ReniumHistoryFinish(&history, &pushed, 0, &options); }));
    renium_history::ReniumHistoryFinish(&history, &pushed, 0, &options);
    assert(setBack == "cba" && history == engineCalls && renium_history::registrations.empty());

    // The plugin ends a push's native read by the undo history and hears by
    // the error what was made. No read of that push begins afterwards.
    const auto ended = [&](std::size_t from) {
        std::string asked = "__ReniumEndRead:" + pushed + ":" + std::to_string(from);
        try { renium_history::ReniumHistoryFinish(&history, &asked, 0, &options); }
        catch (const std::runtime_error& answer) { return std::string(answer.what()); }
        return std::string();
    };
    const std::string made(900001, 'm');
    const auto read = [&]() -> const std::string& { return made; };
    renium_history::KeepRead(modelAddr, pushed, read);
    assert(ended(0) == "ReniumRead:" + made.substr(1) && ended(900000) == "ReniumRead:m" && ended(900001) == "ReniumRead:");
    assert(Rejected([&] { renium_history::KeepRead(modelAddr, pushed, read); }));
    renium_history::ReniumHistoryFinish(&history, &pushed, 0, &options);
    assert(ended(0) == "ReniumRead:" && Rejected([&] { renium_history::KeepRead(modelAddr, pushed, read); }));
    assert(history == engineCalls && renium_history::registrations.empty());
    renium_history::modelHistories.clear();

    // Lock-baseline + external chunk clear + post-clear write: no Clear/Set
    // when cleared grid already matches target, outside edits are rejected,
    // and rollback restores the pre-clear original smooth grid.
    auto makeMulti = [](std::initializer_list<std::pair<renium_terrain::Coordinate, unsigned char>> items) {
        std::string out("\1\5", 2);
        renium_terrain::Coordinate prev{};
        for (const auto& [coord, mat] : items) {
            auto c = std::make_unique<renium_terrain::Cells>();
            (*c)[0] = mat; (*c)[1] = 255;
            renium_terrain::Append(out, coord, prev, renium_terrain::Encode(*c));
        }
        return out;
    };
    const auto gOne = makeMulti({{{0, 0, 0}, 1}});
    const auto gTwo = makeMulti({{{0, 0, 0}, 1}, {{1, 0, 0}, 2}});
    const auto gOutside = makeMulti({{{0, 0, 0}, 3}});
    bool hasRemoved = false;
    assert(renium_terrain::BuildWriteDelta(gTwo, gOne, &hasRemoved).empty() && hasRemoved);
    assert(!renium_terrain::BuildWriteDelta(gOne, gTwo, &hasRemoved).empty() && !hasRemoved);
    assert(renium_terrain::CheckPostClear(gTwo, gOne, gOne));
    assert(!renium_terrain::CheckPostClear(gTwo, gOutside, gOne));

    terrain.smooth = gTwo;
    terrain.physics = "two physics";
    terrain.acquisition = "Custom";
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, modelAddr, weak, {}, {}, false, {}});
    const auto p3 = renium_terrain::Apply(&terrain, model, modelAddr, makePayload({}, 4, "", ""), readMem);
    renium_terrain::Apply(&terrain, model, modelAddr, makePayload(p3.fingerprint, 8, "", ""), readMem);
    // Simulate Luau FillRegion removing chunk (1,0,0).
    terrain.smooth = gOne;
    const auto post = renium_terrain::Apply(&terrain, model, modelAddr, makePayload({}, 16 | 3, gOne, "one physics"), readMem);
    assert(post.changed && terrain.smooth == gOne && terrain.physics == "one physics" && terrain.acquisition == "Custom");
    // Rollback must restore gTwo (original before lock_baseline), not gOne.
    renium_history::ReniumHistoryFinish(&history, &token, 0, &options);
    assert(terrain.smooth == gTwo && terrain.physics == "two physics");

    // Outside edit between lock_baseline and post_clear must be rejected.
    terrain.smooth = gTwo;
    terrain.physics = "two physics";
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, modelAddr, weak, {}, {}, false, {}});
    const auto p4 = renium_terrain::Apply(&terrain, model, modelAddr, makePayload({}, 4, "", ""), readMem);
    renium_terrain::Apply(&terrain, model, modelAddr, makePayload(p4.fingerprint, 8, "", ""), readMem);
    terrain.smooth = gOutside;
    assert(Rejected([&] {
        renium_terrain::Apply(&terrain, model, modelAddr, makePayload({}, 16 | 3, gOne, "one physics"), readMem);
    }));
    renium_history::ReniumHistoryFinish(&history, &token, 0, &options);

    // While Renium writes, Studio's history hears of changes as of a teammate's
    // and of nobody else's; the tokens for it never reach Studio.
    const auto check = [](bool ok) {
        if (!ok) std::abort();
    };
    const auto callsBefore = history;
    alignas(8) unsigned char fakeHistory[0x200]{};
    auto& steps = *new (fakeHistory + 0x140) renium_history::Steps{};
    renium_history::Step oldest, latest, undone;
    void* part = &terrain;
    const auto keep = [&](renium_history::Step& step, std::uint32_t state) -> renium_history::Kept& {
        auto& kept = step[part];
        kept.instance = {std::shared_ptr<void>{}, part};
        kept.state = state;
        return kept;
    };
    keep(oldest, 4);
    steps.all = {&oldest, &latest, &undone};
    steps.undone = std::prev(steps.all.end());
    std::uintptr_t tables[2][8];
    for (auto& table : tables)
        for (std::size_t word = 0; word < 8; ++word)
            table[word] = word < 2 ? word : reinterpret_cast<std::uintptr_t>(&Hear);
    const auto held = [&](std::size_t offset) -> std::uintptr_t& {
        return *reinterpret_cast<std::uintptr_t*>(fakeHistory + offset);
    };
    held(0) = reinterpret_cast<std::uintptr_t>(tables[0] + 2);
    held(0xc8) = reinterpret_cast<std::uintptr_t>(tables[1] + 2);
    std::uintptr_t descriptor[3]{123, reinterpret_cast<std::uintptr_t>(renium_history::originalFinish), 0};
    renium_history::Binding binding{};
    binding.descriptor = reinterpret_cast<std::uintptr_t>(descriptor);
    binding.table = descriptor[0];
    binding.memberOffset = 8;
    binding.finish = descriptor[1];
    binding.teammate = 9;
    binding.author = reinterpret_cast<std::uintptr_t>(&Author);
    binding.listeners[0] = {0, 6, {3, 4, 5}};
    binding.listeners[1] = {0xc8, 6, {2}};
    binding.steps = 0x140;
    binding.recording = 0xf8;
    renium_history::originalFinish = nullptr;
    renium_history::Register(binding, fakeHistory, modelAddr, shared.owner, renium_history::kInitToken, readMem);
    check(descriptor[1] == reinterpret_cast<std::uintptr_t>(&renium_history::ReniumHistoryFinish));
    check(renium_history::HistoryForModel(modelAddr) == fakeHistory);
    std::string size = "Size", parent = "Parent";
    void* properties[2][2]{{nullptr, &size}, {nullptr, &parent}};
    std::size_t applied = 0;
    renium_history::Step* into = nullptr;
    look = [&] {
        applied = steps.all.size();
        into = *reinterpret_cast<renium_history::Step**>(fakeHistory + 0xf8);
    };
    const auto tell = [&](std::size_t offset, std::size_t slot, void* change, int property = 0) {
        reinterpret_cast<decltype(&Hear)*>(held(offset))[slot](fakeHistory + offset, change, properties[property], nullptr, nullptr, change);
        return heardFrom;
    };
    const auto pause = [&](const char* name) {
        std::string pauseToken = name;
        renium_history::ReniumHistoryFinish(fakeHistory, &pauseToken, 0, &options);
        check(history == callsBefore && currentAuthor == 2);
    };
    const auto suppressed = [&] {
        const bool mine = tell(0, 3, &part) == 9;
        const std::size_t looked = mine ? 2 : 3;
        check(applied == looked && tell(0xc8, 2, &part) == (mine ? 9u : 2u) && applied == looked);
        check(tell(0, 5, &part) == (mine ? 9u : 2u) && applied == 3);
        check(tell(0, 2, &part) == 2 && tell(0xc8, 3, &part) == 2 && applied == 3);
        check(!into && currentAuthor == 2 && steps.undone == std::prev(steps.all.end()));
        check(Rejected([&] { tell(0, 4, nullptr); }) && currentAuthor == 2);
        return mine;
    };
    check(!suppressed());
    pause(renium_history::kPauseToken);
    check(suppressed());
    // A move goes into the last step that holds the parent, in the user's name.
    const auto moved = [&] {
        check(tell(0, 3, &part, 1) == 2 && !*reinterpret_cast<void**>(fakeHistory + 0xf8));
        return into;
    };
    keep(undone, 1);
    check(moved() == &oldest);
    keep(latest, 2).values[properties[0]];
    check(moved() == &oldest);
    latest[part].values[properties[1]];
    check(moved() == &latest);
    oldest.clear();
    latest.clear();
    check(tell(0, 3, &part, 1) == 9 && !into);
    pause(renium_history::kPauseToken);
    pause(renium_history::kResumeToken);
    check(suppressed());
    pause(renium_history::kResumeToken);
    check(!suppressed() && held(0) == reinterpret_cast<std::uintptr_t>(tables[0] + 2)
        && held(0xc8) == reinterpret_cast<std::uintptr_t>(tables[1] + 2));

    // Synthetic transaction token runs checkTerrain on Commit and rollbackTerrain
    // under suppression on Cancel, never forwarding to originalFinish.
    std::string synthToken = "__RTx:00000001";
    bool checked = false;
    bool rolledBack = false;
    bool rollbackSawSuppressed = false;
    renium_history::registrations.emplace(synthToken, renium_history::Registration{
        fakeHistory, modelAddr, weak,
        {[&] { rolledBack = true; }},
        [&] { checked = true; },
        true, {}});
    renium_history::ReniumHistoryFinish(fakeHistory, &synthToken, 1, &options);
    check(checked && !rolledBack && history == callsBefore && !renium_history::registrations.contains(synthToken));

    renium_history::registrations.emplace(synthToken, renium_history::Registration{
        fakeHistory, modelAddr, weak,
        {[&] { rolledBack = true; rollbackSawSuppressed = suppressed(); }},
        {},
        true, {}});
    renium_history::ReniumHistoryFinish(fakeHistory, &synthToken, 0, &options);
    check(rolledBack && rollbackSawSuppressed && !suppressed()
        && history == callsBefore && !renium_history::registrations.contains(synthToken));

    std::string unusedSynth = "__RTx:00000002";
    renium_history::ReniumHistoryFinish(fakeHistory, &unusedSynth, 1, &options);
    check(history == callsBefore);

    // A change that Renium takes back leaves a saved place saved and a changed
    // one changed.
    {
        std::array<unsigned char, 2048> place{};
        auto own = renium_history::modelHistories.extract(modelAddr);
        renium_history::modelHistories[reinterpret_cast<std::uintptr_t>(place.data())] = {fakeHistory, weak};
        const auto mark = [&](const char* what) -> std::string {
            auto asked = std::string(renium_history::kMarkPrefix) + what;
            try { renium_history::ReniumHistoryFinish(fakeHistory, &asked, 0, &options); }
            catch (const std::exception& error) { return error.what(); }
            return {};
        };
        const auto change = [&] { place[984] = 1; ++place[40]; };
        const auto learns = [&] {
            place[40] = 0;
            if (!mark("take").empty()) return false;
            change(), change();
            if (!mark("find").empty()) return false;
            change(), change();
            return mark("prove").empty();
        };
        const auto plays = [&] {
            auto asked = std::string(renium_history::kPlaysToken);
            try { renium_history::ReniumHistoryFinish(fakeHistory, &asked, 0, &options); }
            catch (const std::exception&) { return true; }
            return false;
        };
        static bool playing = false;
        check(plays());
        renium_history::somebodyPlays = [] { return playing; };
        check(!plays());
        playing = true;
        check(plays());
        place[7] = 1;
        place[984] = 1;
        check(mark("keep") == "unknown" && !learns() && place[984] == 1 && mark("keep") == "unknown");
        place[984] = 0;
        check(learns() && mark("ask") == "saved");
        check(mark("keep").empty() && (change(), mark("ask") == "changed") && mark("back").empty() && mark("ask") == "saved");
        change();
        check(mark("keep").empty() && (change(), mark("back").empty()) && mark("ask") == "changed" && place[7] == 1);
        renium_history::modelHistories.clear();
        renium_history::modelHistories.insert(std::move(own));
    }

    steps.undone = {};
    check(!renium_history::Understood(steps));
    steps.undone = steps.all.end();
    check(renium_history::Understood(steps));
    keep(oldest, 4).instance.reset();
    check(!renium_history::Understood(steps));
    steps.all.clear();
    check(renium_history::Understood(steps));
    steps.undone = {};
    check(!renium_history::Understood(steps));
    steps.~Steps();

    // A helper that suppressed in another way is still a predecessor.
    auto older = binding;
    older.teammate = 0; older.author = 0; older.playbackOffset = 0x168;
    check(renium_history::SameHookBinding(older, binding));
    ++older.finish;
    check(!renium_history::SameHookBinding(older, binding));

    // Target SmoothGrid containing all-zero chunks (left by FillBlock(..., Air)):
    // post-clear accepts cleared all-zero chunks and pruned readbacks, while
    // BuildWriteDelta treats non-empty -> all-zero as chunk removal.
    auto emptyCells = std::make_unique<renium_terrain::Cells>();
    emptyCells->fill(0);
    auto rockCells = std::make_unique<renium_terrain::Cells>();
    rockCells->fill(0);
    (*rockCells)[0] = 5; (*rockCells)[1] = 255;
    std::string gKeepWithEmpty("\1\5", 2);
    {
        renium_terrain::Coordinate prev{};
        auto c0 = std::make_unique<renium_terrain::Cells>();
        c0->fill(0);
        (*c0)[0] = 1; (*c0)[1] = 255;
        renium_terrain::Append(gKeepWithEmpty, {0, 0, 0}, prev, renium_terrain::Encode(*c0));
        renium_terrain::Append(gKeepWithEmpty, {1, 0, 0}, prev, renium_terrain::Encode(*emptyCells));
    }
    std::string gKeepWithRock("\1\5", 2);
    {
        renium_terrain::Coordinate prev{};
        auto c0 = std::make_unique<renium_terrain::Cells>();
        c0->fill(0);
        (*c0)[0] = 1; (*c0)[1] = 255;
        renium_terrain::Append(gKeepWithRock, {0, 0, 0}, prev, renium_terrain::Encode(*c0));
        renium_terrain::Append(gKeepWithRock, {1, 0, 0}, prev, renium_terrain::Encode(*rockCells));
    }
    check(renium_terrain::EqualVoxels(gOne, gKeepWithEmpty));
    check(!renium_terrain::EqualVoxels(gKeepWithRock, gKeepWithEmpty));
    bool hasRemovedEmpty = false;
    check(renium_terrain::BuildWriteDelta(gKeepWithRock, gKeepWithEmpty, &hasRemovedEmpty).empty());
    check(hasRemovedEmpty);
    check(renium_terrain::CheckPostClear(gKeepWithRock, gKeepWithEmpty, gKeepWithEmpty));
    check(renium_terrain::CheckPostClear(gKeepWithRock, gOne, gKeepWithEmpty));

    // Simulate Studio pruning all-zero chunks when SmoothGrid is written:
    // Apply must accept the pruned readback instead of throwing 0xE404.
    auto pruningSet = +[](void* obj, void* target, const std::string* value) {
        auto& st = *static_cast<Terrain*>(target);
        const auto member = static_cast<FakeProp*>(obj)->member;
        if (member == &Terrain::smooth) {
            std::string pruned("\1\5", 2);
            renium_terrain::Coordinate prev{};
            for (const auto& [coord, raw] : renium_terrain::Index(*value)) {
                if (!renium_terrain::IsEmptyChunk(raw)) {
                    renium_terrain::Append(pruned, coord, prev, raw);
                }
            }
            st.smooth = pruned;
            st.acquisition = "Legacy";
        } else {
            Set(&static_cast<FakeProp*>(obj)->member, target, value);
        }
    };
    const auto savedSmoothSetter = smoothTable.setter;
    smoothTable.setter = reinterpret_cast<std::uintptr_t>(pruningSet);
    terrain.smooth = gKeepWithRock;
    terrain.physics = "rock physics";
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, modelAddr, weak, {}, {}, false, {}});
    const auto p5 = renium_terrain::Apply(&terrain, model, modelAddr, makePayload({}, 4, "", ""), readMem);
    const auto prunedWrite = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload(p5.fingerprint, 3, gKeepWithEmpty, "air physics"), readMem);
    check(prunedWrite.changed && terrain.smooth == gOne && terrain.physics == "air physics");
    renium_history::ReniumHistoryFinish(&history, &token, 1, &options);

    // Post-clear path when FillRegion(..., Air) leaves all-zero chunks in Studio.
    terrain.smooth = gKeepWithRock;
    terrain.physics = "rock physics";
    renium_history::registrations.emplace(token, renium_history::Registration{
        &history, modelAddr, weak, {}, {}, false, {}});
    const auto p6 = renium_terrain::Apply(&terrain, model, modelAddr, makePayload({}, 4, "", ""), readMem);
    renium_terrain::Apply(&terrain, model, modelAddr, makePayload(p6.fingerprint, 8, "", ""), readMem);
    terrain.smooth = gKeepWithEmpty;
    const auto postClearEmpty = renium_terrain::Apply(
        &terrain, model, modelAddr, makePayload({}, 16 | 3, gKeepWithEmpty, "air physics"), readMem);
    check(postClearEmpty.changed && terrain.smooth == gKeepWithEmpty && terrain.physics == "air physics");
    renium_history::ReniumHistoryFinish(&history, &token, 1, &options);
    smoothTable.setter = savedSmoothSetter;
}
