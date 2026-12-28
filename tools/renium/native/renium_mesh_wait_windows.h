#pragma once

#include "renium_mesh_wait.h"
#include "renium_panels_windows.h"

namespace renium_mesh_wait
{
#if defined(_M_X64)
struct Content
{
    void* kind;
    renium_panels::Name uri;
};

// Studio's function that looks for content once. More is passed on than it takes.
using Fetch = void* (*)(void* provider, void* found, const Content* content, double priority, void*, void*, int* status,
    void*, void*, void*, void*, void*, void*, void*, void*, void*);
static Fetch fetch = nullptr;

static void* onFetch(void* provider, void* found, const Content* content, double priority, void* a, void* b, int* status,
    void* c, void* d, void* e, void* f, void* g, void* h, void* i, void* j, void* k)
{
    void* const result = fetch(provider, found, content, priority, a, b, status, c, d, e, f, g, h, i, j, k);
    looked(view(content->uri), *status);
    return result;
}

static void install()
{
    static bool installed = false;
    if (installed)
        return;
    const auto* image = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
    const auto calls = renium_panels::read(image);
    for (const auto& call : calls)
        if (call.name == "tasks")
            tasks = {reinterpret_cast<const char*>(image + call.at), reinterpret_cast<const char*>(image + call.function)};
    const renium_panels::Part parts[] = {{"fetch", reinterpret_cast<void**>(&fetch), reinterpret_cast<void*>(onFetch)}};
    installed = tasks.from && renium_panels::redirect(calls, parts);
}
#endif
}
