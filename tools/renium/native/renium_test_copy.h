#pragma once

#ifdef _WIN32
#include "renium_panels_windows.h"
#include "renium_players_windows.h"
#else
#ifdef __arm64__
#include "renium_panels_macos.h"
#endif
#include "renium_players_macos.h"
#include <dlfcn.h>
#endif
#include <cstdlib>
#include <thread>

// The server of a test opens a copy that Studio wrote of the place: a file for
// a server of its own, and a text in its memory in an ordinary Play. Where the
// test is to try other scripts, Renium left a folder for the Studio that starts
// it, and puts them into the copy before it is opened.
namespace renium_test_copy
{
using namespace std::chrono_literals;

static std::filesystem::path folderOf(const std::string& studio)
{
    return renium_players::file().parent_path() / ("test-copy-" + studio);
}

static void leave(const std::filesystem::path& file, std::string_view text)
{
    const auto part = file.parent_path() / "part";
    std::ofstream(part, std::ios::binary).write(text.data(), static_cast<std::streamsize>(text.size()));
    std::error_code error;
    std::filesystem::rename(part, file, error);
}

// Nobody takes the copy where the Renium that left the folder is gone.
template<class Done>
static void await(const std::filesystem::path& taken, Done done)
{
    const auto began = std::chrono::steady_clock::now();
    auto limit = 5s;
    std::error_code error;
    while (!done() && std::chrono::steady_clock::now() - began < limit)
    {
        if (std::filesystem::exists(taken, error))
            limit = 120s;
        std::this_thread::sleep_for(2ms);
    }
}

static void start(const renium_players::Arguments& server)
{
    const auto folder = folderOf(renium_players::value(server, "-parentPid"));
    std::error_code error;
    if (renium_players::value(server, "-task") != "StartServer" || !std::filesystem::exists(folder, error))
        return;
    const auto place = renium_players::written().u8string();
    leave(folder / "place", {reinterpret_cast<const char*>(place.data()), place.size()});
    await(folder / "taken", [&] { return !std::filesystem::exists(folder, error); });
    // The next server need not wait for nobody again.
    std::filesystem::remove_all(folder, error);
}

#if defined(_M_X64) || defined(__arm64__)
// Studio keeps its memory with a library, and as the system does without it.
template<class Function>
static Function* studios(const char* name, Function* otherwise)
{
#ifdef _WIN32
    const HMODULE library = GetModuleHandleW(L"mimalloc.dll");
    void* const found = library ? reinterpret_cast<void*>(GetProcAddress(library, name)) : nullptr;
#else
    void* const found = dlsym(RTLD_DEFAULT, name);
#endif
    return found ? reinterpret_cast<Function*>(found) : otherwise;
}

// A std::string of Studio that is too long to have its text in itself.
struct Text
{
    char* text;
#ifdef _WIN32
    void* unused;
    std::size_t size, last;

    bool isLong() const { return last > 15; }
    // Memory of a page or more begins further on, right behind its true place.
    static constexpr std::size_t kPage = 4096, kLine = 32;
    static Text of(std::size_t size)
    {
        const std::size_t room = std::max<std::size_t>(size + 1, kLine);
        auto* place = static_cast<char*>(studios("mi_malloc", std::malloc)(room + kLine + sizeof(void*)));
        if (place && room >= kPage)
        {
            const auto next = (reinterpret_cast<std::uintptr_t>(place) + sizeof(void*) + kLine - 1) & ~(kLine - 1);
            reinterpret_cast<void**>(next)[-1] = place;
            place = reinterpret_cast<char*>(next);
        }
        return {place, nullptr, size, room - 1};
    }
    void* memory() const { return last + 1 < kPage ? text : reinterpret_cast<void* const*>(text)[-1]; }
#else
    std::size_t size, room;

    static constexpr std::size_t kLong = std::size_t{1} << 63;
    bool isLong() const { return room & kLong; }
    static Text of(std::size_t size)
    {
        const std::size_t room = std::max<std::size_t>(size + 1, 32);
        return {static_cast<char*>(studios("mi_malloc", std::malloc)(room)), size, room | kLong};
    }
    void* memory() const { return text; }
#endif
    void free() const { studios("mi_free", std::free)(memory()); }
};
static_assert(sizeof(Text) == sizeof(std::string));

// Studio's function that writes a place into a text. More is passed on than it takes.
using Write = void* (*)(Text* copy, void*, void*, void*, void*, void*, void*, void*);
static Write write = nullptr;

static void change(Text& copy, const std::filesystem::path& folder)
{
    const auto ready = folder / "ready.rbxl";
    leave(folder / "place.rbxl", {copy.text, copy.size});
    std::error_code error;
    std::ifstream file;
    // Windows lets nobody read it before the rename that put it there is through.
    await(folder / "taken.rbxl", [&] {
        file.open(ready, std::ios::binary);
        return file.is_open() || !std::filesystem::exists(folder, error);
    });
    const auto size = std::filesystem::file_size(ready, error);
    if (file.is_open() && !error)
    {
        const Text changed = Text::of(size);
        const bool whole = changed.text && file.read(changed.text, static_cast<std::streamsize>(size));
        if (whole)
            changed.text[size] = 0;
        (whole ? std::exchange(copy, changed) : changed).free();
    }
    file.close();
    std::filesystem::remove_all(folder, error);
}

static void* onWrite(Text* copy, void* a, void* b, void* c, void* d, void* e, void* f, void* g)
{
    void* const result = write(copy, a, b, c, d, e, f, g);
    const auto folder = folderOf(std::to_string(renium_players::self()));
    std::error_code error;
    if (std::filesystem::exists(folder, error) && copy->isLong())
        change(*copy, folder);
    return result;
}

static bool install()
{
    static bool installed = false;
    if (installed)
        return true;
    const renium_panels::Part parts[] = {{"copy", reinterpret_cast<void**>(&write), reinterpret_cast<void*>(onWrite)}};
#ifdef _WIN32
    return installed = renium_panels::redirect(parts);
#else
    return installed = renium_panels::redirect(parts, renium_panels::read(renium_panels::program(0)));
#endif
}
#endif
}
