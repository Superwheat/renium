#pragma once

#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <iterator>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <vector>

// Studio loads its own panels into both sides of a test and into each window of
// one before anything runs there, which takes longer than the game does. In a
// test that Renium starts, those that only a person looks at stay out until one
// comes to the window. Studio then loads them by the task that loads the others
// in the first place. A panel that is not listed here loads as ever.
namespace renium_panels
{
constexpr std::string_view kForPeople[] = {
    "ActivityFeed",
    "AnimationGraphEditor",
    "AnnotationsEditor",
    "AssetAccess",
    "AssetExport",
    "AssetManager",
    "AssetQualityValidation",
    "Assistant",
    "AttenuationCurveEditor",
    "AudioActions",
    "AudioActivityMonitor",
    "AudioCompressorEditor",
    "AudioEqualizerEditor",
    "AudioPlayerEditor",
    "AudioViewportVisualizations",
    "AvatarSettings",
    "CollectionDebugger",
    "CollisionGroupsEditor",
    "CreatorConfig",
    "Debugger",
    "DirectionalCurveEditor",
    "ExplorerPlugin",
    "FindReplaceAll",
    "FlagEditor",
    "Footer",
    "MoveDragger",
    "MultitouchEmulator",
    "Notifications",
    "PartyEmulator",
    "PerformanceTools",
    "PlaceAnnotations",
    "PlaceVersionHistory",
    "PluginManagement",
    "PropertiesPlugin",
    "Reimport",
    "Ribbon",
    "RotateDragger",
    "ScaleDragger",
    "SceneAnalysis",
    "SelectDragger",
    "StartPage",
    "SystemMenu",
    "TeamCreateCollaborators",
    "TextDocumentAssetEditor",
    "TransformDragger",
    "Tutorials",
    "VisualizationModes",
};

// A panel's file is its name, with a number if Studio updated it by itself.
static std::string_view nameOf(std::string_view file) { return file.substr(0, file.find_first_of("_.")); }

// Whether an agent uses Studio's own tools, which the Assistant answers.
static bool hasTools();

static bool isForPeople(std::string_view name)
{
    return std::find(std::begin(kForPeople), std::end(kForPeople), name) != std::end(kForPeople)
        && (name != "Assistant" || !hasTools());
}

// What Studio's task to load panels keeps, the loader first.
struct Values
{
    void* loader;
    void* others[3];
};

// What Studio's making of a task answers.
struct Made
{
    void* task;
    std::shared_ptr<void> other;
};

struct Loader
{
    // Studio's own, while it lives.
    void* self;
    // Whether it leaves out panels until somebody comes.
    const bool held;
    bool came = false;
    // What runs its tasks. The loader of a window's own panels has none here.
    void* queue = nullptr;
    Values values{};
    bool ready = false, asked = false, borrowed = false;
    std::vector<std::string> missing{}, coming{};
};

// Studio's functions. More is passed on to `batch` than it takes, and what they
// answer is passed on where one system has an answer.
using Batch = void* (*)(void* loader, void*, void*, void*, void*, void*, void*, void*, void*, void*);
static void (*track)(void* loader, void* task) = nullptr;
static void (*load)(void* loader) = nullptr;
static Batch batch = nullptr;
static void* (*end)(void* loader) = nullptr;
// Has a loader's queue run Studio's task to load panels.
static void* makeTask(void* queue, Values values);

// These outlive this library: while a Studio exits, its loaders still end.
static std::mutex& mutex = *new std::mutex;
static std::condition_variable& rested = *new std::condition_variable;
// Those that ended stay, for a task may still name them.
static std::vector<std::unique_ptr<Loader>>& loaders = *new std::vector<std::unique_ptr<Loader>>;

// Whether Renium starts a test in this Studio, or this is a window of one.
static bool isHeld();
// Has the missing panels loaded once somebody comes.
static void watch();
// Whether somebody types or points into this window, and whether they use it.
static bool isInHands();
static bool isUsed(bool& wasFront);
// Whether this window came with a test.
static bool cameWithTest = false;

static bool isTestWindow(std::string_view task) { return task == "StartServer" || task == "StartClient"; }

// The Studio in which somebody works has its panels when they come there, but
// not before a test has started, which that would hold up. A window that came
// with a test gets them once it is used.
static bool isLookedAt(bool& wasFront) { return cameWithTest ? isUsed(wasFront) : !isHeld() && isInHands(); }
static bool isOnThisStack(const void* place);

// Panels of a loader on their way. Studio goes on with a load in another
// thread, but on the same stack, which is what tells the loads apart.
struct Turn
{
    static inline std::vector<const Turn*>& all = *new std::vector<const Turn*>;
    Loader& loader;
    const bool late;

    Turn(Loader& loader, bool late) : loader(loader), late(late)
    {
        const std::lock_guard lock(mutex);
        all.push_back(this);
    }
    Turn(const Turn&) = delete;
    ~Turn()
    {
        const std::lock_guard lock(mutex);
        all.erase(std::find(all.begin(), all.end(), this));
    }

    static const Turn* here()
    {
        const auto turn = std::find_if(all.begin(), all.end(), isOnThisStack);
        return turn == all.end() ? nullptr : *turn;
    }
};

static Loader* find(const void* self)
{
    const auto found = std::find_if(loaders.begin(), loaders.end(), [&](const auto& loader) { return loader->self == self; });
    return found == loaders.end() ? nullptr : found->get();
}

static Loader& known(void* self)
{
    if (Loader* loader = find(self))
        return *loader;
    return *loaders.emplace_back(std::make_unique<Loader>(Loader{self, isHeld()}));
}

// The late load brings what is missing and nothing else: a plugin of the user
// would run twice.
static bool mayRun(std::string_view file, bool studiosOwn, bool runs)
{
    const std::lock_guard lock(mutex);
    const Turn* turn = runs ? Turn::here() : nullptr;
    if (!turn)
        return runs;
    const auto name = nameOf(file);
    auto& loader = turn->loader;
    if (turn->late)
        return studiosOwn && std::find(loader.coming.begin(), loader.coming.end(), name) != loader.coming.end();
    if (loader.came || !studiosOwn || !isForPeople(name))
        return true;
    loader.missing.emplace_back(name);
    return false;
}

static void* onBatch(void* self, void* a, void* b, void* c, void* d, void* e, void* f, void* g, void* h, void* i)
{
    Loader* loader = nullptr;
    {
        const std::lock_guard lock(mutex);
        if (!Turn::here())
            loader = find(self);
    }
    if (!loader || !loader->held)
        return batch(self, a, b, c, d, e, f, g, h, i);
    void* result = nullptr;
    {
        const Turn turn(*loader, false);
        result = batch(self, a, b, c, d, e, f, g, h, i);
    }
    watch();
    return result;
}

// The loader whose missing panels the task of `owner` loads next.
static Loader* next(Loader& owner)
{
    const std::lock_guard lock(mutex);
    for (auto& loader : loaders)
        if (owner.self && loader->self && loader->came && !loader->missing.empty() && (loader.get() == &owner || !loader->queue))
        {
            loader->coming.swap(loader->missing);
            loader->borrowed = loader.get() != &owner;
            return loader.get();
        }
    owner.asked = false;
    return nullptr;
}

static void onLoad(void* self)
{
    Loader* late = nullptr;
    {
        const std::lock_guard lock(mutex);
        for (auto& loader : loaders)
            if (loader.get() == self)
                late = loader.get();
        if (!late)
            known(self);
    }
    if (!late)
    {
        load(self);
        const std::lock_guard lock(mutex);
        if (Loader* loader = find(self))
            loader->ready = true;
        return;
    }
    while (Loader* loader = next(*late))
    {
        {
            const Turn turn(*loader, true);
            load(loader->self);
        }
        const std::lock_guard lock(mutex);
        loader->coming.clear();
        loader->borrowed = false;
        rested.notify_all();
    }
}

// Studio makes the task that loads the panels of a loader.
static void onTask(void* queue, const Values& values)
{
    const std::lock_guard lock(mutex);
    auto& loader = known(values.loader);
    loader.queue = queue;
    loader.values = values;
}

// Studio's end of a loader waits for the loader's own tasks.
static void* onEnd(void* self)
{
    {
        std::unique_lock lock(mutex);
        if (Loader* loader = find(self))
        {
            rested.wait_for(lock, std::chrono::seconds(10), [&] { return !loader->borrowed; });
            loader->self = nullptr;
        }
    }
    return end(self);
}

static bool lacksTools()
{
    const std::lock_guard lock(mutex);
    return std::any_of(loaders.begin(), loaders.end(), [](const auto& loader) {
        return loader->self && std::find(loader->missing.begin(), loader->missing.end(), "Assistant") != loader->missing.end();
    });
}

// Whether all panels are there. If somebody came, has Studio load the others.
static bool complete(bool came)
{
    const std::lock_guard lock(mutex);
    bool lacks = false;
    for (auto& loader : loaders)
    {
        if (!loader->self || (loader->missing.empty() && loader->coming.empty()))
            continue;
        lacks = true;
        loader->came |= came;
        const auto owner = std::find_if(loaders.begin(), loaders.end(), [&](const auto& owner) {
            return owner->self && owner->queue && owner->ready && (owner == loader || !loader->queue);
        });
        if (!loader->came || owner == loaders.end() || (*owner)->asked)
            continue;
        Values values = (*owner)->values;
        values.loader = owner->get();
        (*owner)->asked = true;
        track((*owner)->self, makeTask((*owner)->queue, values));
    }
    return !lacks;
}
}
