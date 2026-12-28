// Plays Studio, which looks for a mesh until it is there, in and outside of a
// task of a test, and waits before it lets a player into one.
#include <cstdio>
#ifdef _M_X64
#include "../renium_mesh_wait_windows.h"
#include "../renium_settings_wait.h"
#define STUDIO __declspec(noinline)
static bool holdsForeground() { return false; }
#elif defined(__APPLE__) && defined(__aarch64__)
#include "../renium_mesh_wait_macos.h"
extern "C" bool ReniumStudioIsActive() { return false; }
#define STUDIO __attribute__((optnone, noinline))
#endif

#ifdef STUDIO
using namespace renium_mesh_wait;

static int failures = 0, looks = 0, comesAfter = 0;
static std::string_view asked;

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

static int look() { return ++looks == comesAfter ? 1 : kPending; }

#ifdef _WIN32
static STUDIO void* studioFetches(void* provider, void* found, const Content* content, double priority,
    void* a, void* b, int* status, void* c, void* d, void* e, void* f, void* g)
{
    check(provider == &failures && view(content->uri) == asked && priority == 0.5 && !a && b == &looks && c == found
            && !d && e == provider && !f && g == &comesAfter,
        "an argument is lost");
    *status = look();
    return found;
}

static bool fetches(const Content& content, int& status)
{
    void* found = nullptr;
    return studioFetches(&failures, &found, &content, 0.5, nullptr, &looks, &status, &found, nullptr, &failures, nullptr,
               &comesAfter)
        == &found;
}

static void name(Content& content, const char* const& uri)
{
    content.uri.size = std::strlen(uri);
    content.uri.capacity = std::max<std::size_t>(content.uri.size, 15);
    std::memcpy(content.uri.text, content.uri.capacity > 15 ? static_cast<const void*>(&uri) : uri,
        content.uri.capacity > 15 ? sizeof(uri) : content.uri.size);
}
#else
static STUDIO Found studioFetches(void* provider, const Content* content, void* a, void* b, int* status, void* c, void* d,
    void* e, double priority, void* f, void* g)
{
    check(provider == &failures && content->uri == asked && priority == 0.5 && !a && b == &looks && c == status && !d
            && e == provider && !f && g == &comesAfter,
        "an argument is lost");
    *status = look();
    return {provider, status};
}

static __attribute__((always_inline)) bool fetches(const Content& content, int& status)
{
    const Found found =
        studioFetches(&failures, &content, nullptr, &looks, &status, &status, nullptr, &failures, 0.5, nullptr, &comesAfter);
    return found.content == &failures && found.owner == &status;
}

static void name(Content& content, const char* uri) { content.uri = uri; }
#endif

// How often Studio looks until it knows how it went, which it leaves in `status`.
static STUDIO int studioWaits(const char* uri, int& status)
{
    constexpr int kForGood = 50;
    Content content{};
    name(content, uri);
    asked = uri;
    looks = 0;
    do
        check(fetches(content, status), "what the fetch returns is lost");
    while (!status && looks < kForGood);
    return looks;
}

static STUDIO int studioRunsTask(const char* uri, int& status)
{
    const int count = studioWaits(uri, status);
    check(count > 0, "a task did not look");
    return count;
}

#ifdef _WIN32
static STUDIO void studioWaitsForSettings(int* waits) { ++*waits; }

// The settings never come.
struct Account
{
    virtual bool knowsSettings() { return false; }
};
static Account account;
static Account* volatile signedIn = &account;

static STUDIO int studioLetsPlayerIn()
{
    int waits = 0;
    if (!signedIn->knowsSettings())
        studioWaitsForSettings(&waits);
    return waits;
}

static RUNTIME_FUNCTION rangeOf(const void* function)
{
    DWORD64 base = 0;
    return *RtlLookupFunctionEntry(reinterpret_cast<DWORD64>(function), &base, nullptr);
}

// Leaves what Renium finds in Studio's program where Studio looks for it.
static void leavePlaces(const BYTE* image)
{
    wchar_t folder[MAX_PATH]{};
    GetTempPathW(ARRAYSIZE(folder), folder);
    const auto place = std::filesystem::path(folder) / (L"renium-mesh-wait-" + std::to_wstring(GetCurrentProcessId()));
    SetEnvironmentVariableW(L"LOCALAPPDATA", place.c_str());
    std::filesystem::create_directories(place / L"Renium");
    const auto runs = rangeOf(reinterpret_cast<void*>(studioRunsTask));
    std::ofstream text(renium_panels::placesFile(image));
    text << std::hex << "track 1 2\n";
    const auto leave = [&](const char* name, void* by, void* function) {
        const auto within = rangeOf(by);
        const auto called = static_cast<std::uint32_t>(static_cast<const BYTE*>(function) - image);
        for (std::uint32_t at = within.BeginAddress; at + 5 <= within.EndAddress; ++at)
            if (renium_panels::isAsKnown(image, {name, at, called}))
                text << name << ' ' << at << ' ' << called << '\n';
    };
    leave("fetch", reinterpret_cast<void*>(studioWaits), reinterpret_cast<void*>(studioFetches));
    const auto asks = rangeOf(reinterpret_cast<void*>(studioLetsPlayerIn));
    for (std::uint32_t at = asks.BeginAddress; at + 8 <= asks.EndAddress; ++at)
    {
        // test al, al or test al, 1, and the branch on it
        const BYTE *const code = image + at, *const branch = code + 2;
        const bool isShort = (branch[0] & 0xfe) == 0x74;
        if ((std::memcmp(code, "\x84\xc0", 2) && std::memcmp(code, "\xa8\x01", 2))
            || (!isShort && (branch[0] != 0x0f || (branch[1] & 0xfe) != 0x84)))
            continue;
        std::int32_t distance = static_cast<signed char>(branch[1]);
        if (!isShort)
            std::memcpy(&distance, branch + 2, sizeof(distance));
        const std::uint32_t next = at + (isShort ? 4 : 8);
        text << "settings " << at + 2 << ' ' << next + (branch[!isShort] & 1 ? distance : 0) << '\n';
    }
    text << "tasks " << runs.BeginAddress << ' ' << runs.EndAddress << '\n';
}

static void change()
{
    const auto* image = reinterpret_cast<const BYTE*>(GetModuleHandleW(nullptr));
    install();
    check(!fetch && !renium_settings_wait::install() && studioLetsPlayerIn() == 1, "calls were changed without a file");
    leavePlaces(image);
    install();
    check(fetch && renium_settings_wait::install(), "the calls of the file were not found");
    check(studioLetsPlayerIn() == 0, "a test waits for the settings of the account");
    std::filesystem::remove_all(renium_panels::placesFile(image).parent_path().parent_path());
}
#else
static void leavePlaces(const renium_panels::Program& studio)
{
    std::filesystem::create_directories(renium_panels::placesFile(studio).parent_path());
    std::ofstream text(renium_panels::placesFile(studio));
    text << std::hex << "track 1 2\n";
    const auto fetches = reinterpret_cast<std::uintptr_t>(studioFetches), waits = reinterpret_cast<std::uintptr_t>(studioWaits);
    for (auto at = studio.code; at < studio.codeEnd; at += 4)
        if (renium_panels::isAsKnown(studio, {"fetch", at, fetches}))
            text << "fetch " << at - studio.start << ' ' << fetches - studio.start << '\n';
    const auto runs = reinterpret_cast<std::uintptr_t>(studioRunsTask);
    auto end = runs;
    while (!renium_panels::isAsKnown(studio, {"", end, waits}))
        end += 4;
    text << "tasks " << runs - studio.start << ' ' << end + 4 - studio.start << '\n';
}

static void change()
{
    char home[] = "/tmp/renium-mesh-wait-XXXXXX";
    check(mkdtemp(home), "no folder for the test");
    setenv("HOME", home, 1);
    check(!install() && !fetch, "calls were changed without a file");
    leavePlaces(renium_panels::program(0));
    check(install() && fetch, "the calls of the file were not found");
    std::filesystem::remove_all(home);
}
#endif

int main()
{
    constexpr char kOwn[] = "rbxruntime://RBX0123456789ABCDEF", kPublished[] = "rbxassetid://1234567890";
    int status = 0;
    change();
    check(studioWaits(kOwn, status) == 50 && !status, "a wait outside of a task ended");
    check(studioRunsTask(kPublished, status) == 50 && !status, "a wait for a published mesh ended");
    comesAfter = 4;
    check(studioRunsTask(kOwn, status) == 4 && status == 1, "a mesh that came was lost");
    comesAfter = 0;
    check(studioRunsTask(kOwn, status) == 10 && status == kFailed, "a wait in a task went on");
    check(studioRunsTask(kOwn, status) == 1 && status == kFailed, "the next wait began anew");
    return failures;
}
#else
int main() {}
#endif
