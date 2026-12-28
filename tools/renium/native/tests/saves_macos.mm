// This program plays Studio: its own requests are led to the copy of the saves,
// and what goes through them otherwise stays as it was.
#include "../renium_saves_macos.h"

#include <cstdarg>

extern "C" bool ReniumStudioIsActive() { return false; }

#if defined(__arm64__)
using namespace renium_saves;

#define STUDIO __attribute__((noinline, used)) static

struct Call
{
    void* handle;
    int option;
    std::string text;
    long number;
};
static std::vector<Call> calls;
static int failures = 0;

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

STUDIO int studioSetOptions(void* handle, int option, va_list arguments)
{
    void* const value = va_arg(arguments, void*);
    calls.push_back({handle, option, option >= 10000 ? static_cast<const char*>(value) : "", reinterpret_cast<long>(value)});
    return option == 7 ? 43 : 0;
}

STUDIO int studioSetOption(void* handle, int option, ...)
{
    va_list arguments;
    va_start(arguments, option);
    const int failed = studioSetOptions(handle, option, arguments);
    va_end(arguments);
    return failed;
}

STUDIO bool studioSaves(long place)
{
    long may = 0;
    __asm__ volatile("cbz %1, 1f\n mov %0, #1\n1:" : "+r"(may) : "r"(place));
    return may;
}

static std::uintptr_t find(std::uintptr_t from, bool (*wanted)(std::uint32_t, std::uintptr_t))
{
    while (!wanted(*reinterpret_cast<const std::uint32_t*>(from), from))
        from += 4;
    return from;
}

static std::string sent(const char* url)
{
    calls.clear();
    check(studioSetOption(&calls, kUrl, url) == 0 && calls.back().handle == &calls, "a request lost a value");
    return calls.back().text;
}

int main()
{
    const auto studio = renium_panels::program(0);
    const auto request = find(reinterpret_cast<std::uintptr_t>(studioSetOption), [](std::uint32_t word, std::uintptr_t at) {
        return word == renium_panels::branch(0x94000000, at, reinterpret_cast<std::uintptr_t>(studioSetOptions));
    });
    const auto refusal = find(reinterpret_cast<std::uintptr_t>(studioSaves),
        [](std::uint32_t word, std::uintptr_t) { return (word & 0xff000000) == 0xb4000000; });
    const auto order = [&](const std::string& id, int port, const char* closed, std::uint32_t refuses) {
        std::ostringstream text;
        text << id << ' ' << port << " secret " << closed << std::hex << ' ' << request - studio.start << ' '
             << reinterpret_cast<std::uintptr_t>(studioSetOptions) - studio.start << ' ' << refusal - studio.start << ' '
             << refuses << " d503201f";
        return text.str();
    };
    const auto refuses = *reinterpret_cast<const std::uint32_t*>(refusal);
    const char* const save = "https://gamepersistence.roblox.com/v2/x?datastore=A";
    const std::string copy = "http://127.0.0.1:4321/secret/gamepersistence.roblox.com/v2/x?datastore=A";

    check(start(order("another Studio", 4321, "-", refuses)) && start(""), "an order for something else is taken");
    check(start(order(studio.id, 4321, "-", refuses + 1)) && !target && !getenv(kOrder), "a changed check is not seen");
    check(sent(save) == save && !studioSaves(0), "a refused order leaves something behind");

    const auto first = order(studio.id, 4321, "-", refuses);
    check(!start(first) && first == getenv(kOrder), "an order is not taken");
    check(sent(save) == copy && calls.size() == 3 && calls[0].text == "127.0.0.1" && calls[1].number == 2,
        "a save does not go to the copy");
    check(sent("https://example.com/x") == "http://127.0.0.1:4321/secret/web/https://example.com/x", "a request to another site goes there");
    check(sent("https://www.roblox.com/x") == "https://www.roblox.com/x" && calls.size() == 1, "another request goes to the copy");
    check(sent((std::string(save) + "&reniumreal=secret").c_str()) == save && calls[0].number == 1 && calls[1].text == "GET",
        "a real save is not read");
    check(studioSetOption(&calls, 7, 5L) == 43 && calls.back().option == 7 && calls.back().number == 5, "another option is changed");
    check(studioSaves(0) && studioSaves(1), "a place without an id cannot save");

    const char* const access = "https://develop.roblox.com/v1/universes/0/configuration";
    check(sent(access) == access, "an open experience is closed");
    check(!start(order(studio.id, 4322, "0", refuses)) && sent(access).starts_with("http://127.0.0.1:4322/secret/develop."),
        "a second order is not taken");
    check(!stop() && !target && !getenv(kOrder), "the saves stay separate");
    check(sent(save) == save && !studioSaves(0) && studioSaves(1), "Studio is not as it was");
    check(!start(first) && sent(save) == copy && studioSaves(0), "a later test has the real saves");
    return failures;
}
#else
int main() {}
#endif
