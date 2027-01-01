// This program plays Studio: its own calls are led to the rules for panels, and
// what goes through them stays as it was.
#include "../renium_connection_macos.h"
#include "../renium_settings_wait.h"

#include <sys/socket.h>

extern "C" bool ReniumStudioIsActive() { return false; }

#if defined(__arm64__)
using namespace renium_panels;

#define STUDIO __attribute__((noinline, used)) static

struct Game
{
    std::vector<Panel> files;
    std::string loaded;
    std::vector<Values> tasks;
    std::string names;
    long kept = 0;
    bool ended = false;
};

static int failures = 0;

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

STUDIO bool studioAllows(const Panel* panel, int kind) { return panel->file != "Off.rbxm" && kind < 4; }

STUDIO void studioBatch(Game* game, const std::vector<Panel>* files, const Panel* first, std::size_t count, bool whole,
    std::string* more, Origin* origin, int kind)
{
    check(first == files->data() && count == files->size() && whole && *more == "more" && origin->use_count() == 1 && kind == 3,
        "a load of panels lost a value");
    for (const auto& file : *files)
        if (studioAllows(&file, kind))
            game->loaded += file.file[0];
}

STUDIO void studioLoad(Game* game)
{
    std::string more = "more";
    Origin origin = std::make_shared<int>(1);
    studioBatch(game, &game->files, game->files.data(), game->files.size(), true, &more, &origin, 3);
    check(more == "more", "a load of panels changed a value");
}

STUDIO Made studioMake(Game* queue, std::string&& name, const Values& values, Origin&& origin)
{
    const auto from = std::move(origin);
    const auto text = std::move(name);
    queue->names += text + " ";
    queue->kept = from.use_count();
    queue->tasks.push_back(values);
    return {&queue->tasks.back(), std::make_shared<int>(7)};
}

STUDIO void studioTrack(Game* game, void* task) { check(task == &game->tasks.back(), "a loader keeps another task"); }

STUDIO Game* studioEnd(Game* game)
{
    game->ended = true;
    return game;
}

STUDIO void studioBegins(Game* game)
{
    const Values values{game, {game, game + 1, game}};
    const auto made = studioMake(game, "A name with more letters than fit", values, std::make_shared<int>(3));
    check(*static_cast<int*>(made.other.get()) == 7 && made.other.use_count() == 1, "a task's answer is lost");
    studioTrack(game, made.task);
}

STUDIO void studioWorks(Game* game)
{
    for (auto tasks = std::exchange(game->tasks, {}); const auto& values : tasks)
    {
        check(values.others[0] == game && values.others[1] == game + 1, "a task lost a value");
        studioLoad(static_cast<Game*>(values.loader));
    }
}

STUDIO bool studioEnds(Game* game) { return studioEnd(game) == game; }

STUDIO void studioWaits(int* waits) { ++*waits; }

// The settings never come.
struct Account
{
    virtual bool knowsSettings() { return false; }
};
static Account account;
static Account* volatile signedIn = &account;

STUDIO int studioLetsPlayerIn()
{
    int waits = 0;
    if (!signedIn->knowsSettings())
        studioWaits(&waits);
    return waits;
}

static void write(const Program& studio)
{
    const std::pair<const char*, std::uintptr_t> functions[] = {
        {"make", reinterpret_cast<std::uintptr_t>(studioMake)},
        {"track", reinterpret_cast<std::uintptr_t>(studioTrack)},
        {"load", reinterpret_cast<std::uintptr_t>(studioLoad)},
        {"batch", reinterpret_cast<std::uintptr_t>(studioBatch)},
        {"allows", reinterpret_cast<std::uintptr_t>(studioAllows)},
        {"end", reinterpret_cast<std::uintptr_t>(studioEnd)},
    };
    std::filesystem::create_directories(placesFile(studio).parent_path());
    std::ofstream file(placesFile(studio));
    for (auto at = studio.code; at < studio.codeEnd; at += 4)
    {
        const auto now = *reinterpret_cast<const std::uint32_t*>(at);
        for (const auto& [name, function] : functions)
            if ((now & 0x7c000000) == 0x14000000 && now == branch(now, at, function))
                file << name << std::hex << ' ' << at - studio.start << ' ' << function - studio.start << '\n';
    }
    // The branch on the first answer: cbz, cbnz, tbz or tbnz.
    auto at = reinterpret_cast<std::uintptr_t>(studioLetsPlayerIn);
    const auto word = [&] { return *reinterpret_cast<const std::uint32_t*>(at); };
    while ((word() & 0xfffffc1f) != 0xd63f0000)
        at += 4;
    while ((word() & 0x7c000000) != 0x34000000)
        at += 4;
    const bool isBit = word() & 0x02000000;
    const auto distance = static_cast<std::int32_t>(word() << (isBit ? 13 : 8)) >> (isBit ? 18 : 13);
    const auto yes = at + (word() & 0x01000000 ? distance * 4 : 4);
    file << "settings " << at - studio.start << ' ' << yes - studio.start << '\n';
}

static Panel panel(std::uint32_t kind, const char* file) { return {kind, file}; }

int main()
{
    char home[] = "/tmp/renium-panels-XXXXXX";
    check(mkdtemp(home), "no folder for the test");
    setenv("HOME", home, 1);
    const auto studio = program(sizeof(Jump));
    check(studio.id.size() == 32 && !studio.rooms.empty(), "a program is not read as it is");
    check(!install() && !renium_settings_wait::install() && studioLetsPlayerIn() == 1,
        "a Studio is changed before anybody knows where");
    write(studio);
    setenv(kHeld, "1", 1);
    start("EditFile");
    check(install() && !isHeld() && !getenv(kHeld), "only the windows of a test lack panels");
    check(renium_settings_wait::install() && studioLetsPlayerIn() == 0, "a test waits for the settings of the account");

    const std::vector<Panel> files = {panel(0, "DeviceEmulator.rbxm"), panel(1, "AssetQualityValidation_25302.rbxm"),
        panel(1, "Ribbon.rbxm"), panel(3, "Ribbon.rbxm"), panel(0, "Off.rbxm")};
    Game own[2]{{files}, {}}, held[2]{{files}, {}};
    studioBegins(own);
    studioWorks(own);
    check(own->loaded == "DARR" && own->kept == 2, "a test the user starts lacks a panel");
    check(studioEnds(own) && own->ended, "a loader does not end");

    int ends[2];
    check(!socketpair(AF_UNIX, SOCK_STREAM, 0, ends), "no connection for the test");
    hold();
    whenClosed(ends[0], release);
    check(isHeld() && getenv(kHeld), "a test does not lack panels");
    studioBegins(held);
    studioWorks(held);
    check(held->loaded == "DR", "a test has the panels for people");
    close(ends[1]);
    for (int wait = 0; wait < 200 && isHeld(); ++wait)
        usleep(10'000);
    check(!isHeld() && !getenv(kHeld), "panels stay out after the start of a test");
    check(!complete(true) && held->tasks.size() == 1, "the missing panels are not asked for");
    studioWorks(held);
    check(held->loaded == "DRAR" && complete(false), "the missing panels do not come alone");
    check(held->names == "A name with more letters than fit LatePanels ", "a task lost its name");
    check(studioEnds(held), "a loader does not end");
    hasTools();
    std::filesystem::remove_all(home);
    return failures;
}
#else
int main() {}
#endif
