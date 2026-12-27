// Plays Studio, whose loaders ask for each panel whether it may run and load
// them in tasks that end with their loader.
#include "../renium_panels.h"

#include <cstdint>
#include <cstdio>
#include <deque>
#include <functional>
#include <string>
#include <thread>
#include <utility>
#include <vector>
#include <vector>
#ifdef _WIN32
#include <Windows.h>
#endif

using namespace renium_panels;

using Files = std::vector<const char*>;

struct StudioLoader
{
    Files files = {"Debugger.rbxm", "Ribbon.rbxm", "ExplorerPlugin_25302.rbxm", "NewPanel.rbxm"};
    std::string loaded;
    bool ended = false;
    std::deque<Values> tasks;
};

static bool held = true, tools = false;
static int failures = 0, watches = 0;
static std::function<void()> meanwhile;

static bool renium_panels::isHeld() { return held; }
static bool renium_panels::hasTools() { return tools; }
static void renium_panels::watch() { ++watches; }

static bool renium_panels::isOnThisStack(const void* place)
{
#ifdef _WIN32
    ULONG_PTR low = 0, high = 0;
    GetCurrentThreadStackLimits(&low, &high);
#else
    const auto low = reinterpret_cast<std::uintptr_t>(__builtin_frame_address(0)), high = low + 0x10000;
#endif
    const auto at = reinterpret_cast<std::uintptr_t>(place);
    return low <= at && at < high;
}

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

static void* studioBatches(void* self, void* files, void*, void*, void*, void*, void*, void*, void*, void*)
{
    auto& loader = *static_cast<StudioLoader*>(self);
    if (loader.ended)
        check(false, "a loader that ended loads");
    for (const char* file : *static_cast<const Files*>(files))
        if (mayRun(file, *file != 'u', true))
            loader.loaded += file[0];
    for (const char* file : {"StartPage.rbxm", "Settings.rbxm"})
        check(!mayRun(file, true, false), "a panel loads that Studio leaves out itself");
    if (meanwhile)
        std::exchange(meanwhile, nullptr)();
    return self;
}

static void loads(StudioLoader& loader, Files files)
{
    check(onBatch(&loader, &files, {}, {}, {}, {}, {}, {}, {}, {}) == &loader, "a load loses its result");
}

static void studioLoads(void* self)
{
    auto& loader = *static_cast<StudioLoader*>(self);
    loads(loader, loader.files);
}

// Studio learns of more panels of a window.
static void adds(StudioLoader& window, Files files)
{
    window.files.insert(window.files.end(), files.begin(), files.end());
    loads(window, files);
}

static void studioMakes(void* queue, void** task, void*, Values* values)
{
    auto& tasks = static_cast<StudioLoader*>(queue)->tasks;
    tasks.push_back(*values);
    *task = &tasks.back();
}

static void studioTracks(void* loader, void* task)
{
    check(&static_cast<StudioLoader*>(loader)->tasks.back() == task, "a task is not kept by its own loader");
}

static void studioEnds(void* self) { static_cast<StudioLoader*>(self)->ended = true; }

// A game's loader, which makes its task itself.
static void begin(StudioLoader& loader)
{
    void* task = nullptr;
    char name[32]{};
    Values values{&loader, {&loader, &loader, &loader}};
    onMake(&loader, &task, name, &values);
}

static void work(StudioLoader& loader)
{
    while (!loader.tasks.empty())
    {
        const Values values = loader.tasks.front();
        loader.tasks.pop_front();
        check(values.others[0] == &loader && values.others[2] == &loader, "a task lost what it keeps");
        onLoad(values.loader);
    }
}

static bool done(bool wanted) { return complete(wanted, 0); }

int main()
{
    make = studioMakes;
    track = studioTracks;
    load = studioLoads;
    batch = studioBatches;
    end = studioEnds;

    StudioLoader own;
    held = false;
    begin(own);
    work(own);
    check(own.loaded == "DREN" && !watches && done(false), "a test the user starts lacks a panel");
    onEnd(&own);

    held = true;
    StudioLoader window{{"Dialog.rbxm", "StartPage_25298.rbxm"}}, game;
    game.files.insert(game.files.end(), {"user_Own.rbxm"});
    onLoad(&window);
    begin(game);
    adds(window, {"Modes.rbxm", "Footer.rbxm"});
    work(game);
    check(window.loaded == "DM" && game.loaded == "DNu" && watches == 3, "a test has the panels for people");
    check(!done(false) && game.tasks.empty(), "panels load though nobody came");
    check(!done(true) && !done(true) && game.tasks.size() == 1, "panels are not asked for once");
    work(game);
    check(window.loaded == "DMSF" && game.loaded == "DNuRE" && done(true), "the missing panels do not come alone");
    adds(window, {"Ribbon.rbxm"});
    check(window.loaded == "DMSFR" && done(false), "a panel is missing though somebody is there");
    onEnd(&game);
    onEnd(&window);

    // Somebody comes before the game loads, which then ends before its task runs.
    StudioLoader left, brief;
    onLoad(&left);
    check(!done(true), "the panels of a window were given up");
    begin(brief);
    check(!done(true) && brief.tasks.size() == 1, "panels are asked for before the game loads");
    work(brief);
    check(brief.loaded == "DN" && !done(false) && brief.tasks.size() == 1, "the panels of a window are not asked for");
    const auto late = brief.tasks;
    onEnd(&brief);
    onLoad(late.front().loader);
    check(brief.loaded == "DN" && left.loaded == "DN", "a task of an ended game loads panels");

    // Another game's task loads the window's panels, and the window ends meanwhile.
    StudioLoader next;
    begin(next);
    work(next);
    check(!done(true), "the panels of the window were given up");
    std::thread ending;
    meanwhile = [&] {
        ending = std::thread([&] { onEnd(&left); });
        std::this_thread::sleep_for(std::chrono::milliseconds(50));
        check(!left.ended, "a window ends while its panels load");
    };
    work(next);
    ending.join();
    check(left.ended && left.loaded == "DNRE" && next.loaded == "DNRE" && done(true), "a window that ends waits on");
    onEnd(&next);

    // An agent uses Studio's own tools, or begins to while the test runs.
    StudioLoader answers{{"Assistant_1.rbxm", "Ribbon.rbxm"}}, silent = answers;
    onLoad(&silent);
    check(silent.loaded.empty() && lacksTools(), "the Assistant loads though nobody needs it");
    onEnd(&silent);
    tools = true;
    onLoad(&answers);
    check(answers.loaded == "A" && !lacksTools(), "Studio's own tools do not work in a test");
    onEnd(&answers);
    tools = false;

    // Studio asks about panels for something else meanwhile.
    StudioLoader aside;
    meanwhile = [] { std::thread([] { check(mayRun("Ribbon.rbxm", true, true), "another load lacks a panel"); }).join(); };
    onLoad(&aside);
    check(mayRun("Ribbon.rbxm", true, true) && aside.loaded == "DN", "a load leaves something behind");

#ifdef _WIN32
    // Studio goes on with a load in another thread.
    static StudioLoader moved;
    static void* back;
    back = ConvertThreadToFiber(nullptr);
    void* fiber = CreateFiber(0, [](void*) {
        onLoad(&moved);
        SwitchToFiber(back);
    }, nullptr);
    meanwhile = [] {
        SwitchToFiber(back);
        check(!mayRun("Ribbon.rbxm", true, true), "a load does not go on in another thread");
    };
    SwitchToFiber(fiber);
    check(mayRun("Ribbon.rbxm", true, true), "a thread keeps the load that left it");
    std::thread([&] {
        back = ConvertThreadToFiber(nullptr);
        SwitchToFiber(fiber);
        check(mayRun("Ribbon.rbxm", true, true), "a load that ended is not over");
    }).join();
    DeleteFiber(fiber);
#endif
    return failures;
}
