#pragma once

#include <algorithm>
#include <iterator>
#include <string_view>

#ifdef _WIN32
#include <Windows.h>
#else
#include <execinfo.h>
#endif

// CreateMeshPartAsync goes on in a task of the test once its mesh is loaded.
// When the test ends, Studio runs what is left of its tasks, and that one then
// waits until the mesh is there. A mesh the game itself made comes with another
// task of the same test, which cannot run meanwhile, so Studio waits for good.
// Here such a wait learns that the mesh did not load, and the game gets the
// error it always gets then.
namespace renium_mesh_wait
{
constexpr int kPending = 0, kFailed = 2;

// From where to where the function goes that does a test's tasks one by one.
struct Range
{
    const char *from, *to;
};
static Range tasks{};

static bool isInTask()
{
    void* callers[512];
#ifdef _WIN32
    const auto count = RtlCaptureStackBackTrace(0, static_cast<DWORD>(std::size(callers)), callers, nullptr);
#else
    const auto count = backtrace(callers, static_cast<int>(std::size(callers)));
#endif
    return std::any_of(
        callers, callers + count, [](const void* caller) { return tasks.from < caller && caller <= tasks.to; });
}

// After each look for content, which leaves in `status` how it went.
[[maybe_unused]] static void looked(std::string_view uri, int& status)
{
    // Studio looks every 20 ms. What comes from elsewhere may still arrive.
    constexpr int kLooks = 10;
    static thread_local int looks = 0;
    if (status != kPending)
        looks = 0;
    else if (uri.starts_with("rbxruntime://") && isInTask() && ++looks >= kLooks)
        status = kFailed;
}
}
