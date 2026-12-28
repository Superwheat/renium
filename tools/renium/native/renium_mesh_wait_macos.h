#pragma once

#include "renium_mesh_wait.h"
#include "renium_panels_macos.h"

namespace renium_mesh_wait
{
#if defined(__aarch64__)
struct Content
{
    void* kind;
    std::string uri;
};

// Has a destructor as what Studio's function returns, so that it comes the same way.
struct Found
{
    void *content, *owner;
    ~Found() {}
};

// Studio's function that looks for content once. More is passed on than it takes.
using Fetch = Found (*)(void* provider, const Content* content, void*, void*, int* status, void*, void*, void*,
    double priority, void*, void*, void*, void*);
static Fetch fetch = nullptr;

static Found onFetch(void* provider, const Content* content, void* a, void* b, int* status, void* c, void* d, void* e,
    double priority, void* f, void* g, void* h, void* i)
{
    const Found found = fetch(provider, content, a, b, status, c, d, e, priority, f, g, h, i);
    looked(content->uri, *status);
    return found;
}

static bool install()
{
    static bool installed = false;
    if (installed)
        return true;
    const auto calls = renium_panels::read(renium_panels::program(0));
    for (const auto& call : calls)
        if (call.name == "tasks")
            tasks = {reinterpret_cast<const char*>(call.at), reinterpret_cast<const char*>(call.function)};
    const renium_panels::Part parts[] = {
        {"fetch", reinterpret_cast<void**>(&fetch), reinterpret_cast<const void*>(onFetch)}};
    return installed = tasks.from && renium_panels::redirect(parts, calls);
}
#endif
}
