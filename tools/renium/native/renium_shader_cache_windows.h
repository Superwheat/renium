#pragma once

#include <Windows.h>
#include <Psapi.h>

#include <algorithm>
#include <cstdint>
#include <cwctype>
#include <string>
#include <vector>

// NVIDIA's driver maps its whole shader cache for Studio, a file that grows to
// many gigabytes over weeks, and reads most of it at start. Those pages stay in
// Studio's working set. They are copies of the file, so Windows takes them back
// as free memory, and one the driver uses again returns without a disk read.
// What AMD's and Intel's drivers do with their cache files is not documented.
namespace renium_shader_cache
{
constexpr SIZE_T kPage = 4096;
// A prime number of pages: a power of two could meet only the block headers.
constexpr SIZE_T kSampleStep = 1021 * kPage;
// No other thread can allocate, free or fault in memory during VirtualUnlock:
// a piece takes under a millisecond, and the pause after it lets them through.
constexpr SIZE_T kPiece = 8 << 20;
constexpr std::uint64_t kLarge = 256 << 20;
constexpr DWORD kFirstCheckMs = 30'000;
constexpr DWORD kLongestWaitMs = 32 * kFirstCheckMs;

// Read from outside by the native probe.
struct Report
{
    std::uint64_t waitMs, checks, mapped, resident, releases, released, tookMs;
};
extern "C" __declspec(dllexport) Report ReniumShaderCache{};

struct View
{
    char* base;
    SIZE_T size;
};
static std::vector<View> views;

static bool isCache(const MEMORY_BASIC_INFORMATION& region)
{
    if (region.Type != MEM_MAPPED)
        return false;
    wchar_t name[1024];
    std::wstring path(name, K32GetMappedFileNameW(GetCurrentProcess(), region.BaseAddress, name, ARRAYSIZE(name)));
    std::ranges::transform(path, path.begin(), std::towlower);
    return path.find(L"\\nvidia\\dxcache\\") != path.npos && path.ends_with(L".nvph");
}

static bool isMapped(const View& view)
{
    MEMORY_BASIC_INFORMATION region{};
    return VirtualQuery(view.base, &region, sizeof(region)) && region.RegionSize == view.size && isCache(region);
}

static void findViews()
{
    views.clear();
    MEMORY_BASIC_INFORMATION region{};
    for (char* at = nullptr; VirtualQuery(at, &region, sizeof(region)); at += region.RegionSize)
        if (isCache(region))
            views.push_back({at, region.RegionSize});
}

static std::uint64_t residentBytes()
{
    std::vector<PSAPI_WORKING_SET_EX_INFORMATION> pages;
    for (const View& view : views)
        for (SIZE_T at = 0; at < view.size; at += kSampleStep)
            pages.push_back({view.base + at, {}});
    K32QueryWorkingSetEx(GetCurrentProcess(), pages.data(), static_cast<DWORD>(pages.size() * sizeof(pages[0])));
    return kSampleStep * std::ranges::count_if(pages, [](const auto& page) { return page.VirtualAttributes.Valid; });
}

static void check()
{
    Report& report = ReniumShaderCache;
    if (views.empty() || !std::ranges::all_of(views, isMapped))
        findViews();
    report.mapped = 0;
    for (const View& view : views)
        report.mapped += view.size;
    std::uint64_t resident = residentBytes();
    const bool large = resident >= kLarge;
    if (large)
    {
        const ULONGLONG start = GetTickCount64();
        for (const View& view : views)
            for (SIZE_T at = 0; at < view.size; at += kPiece)
            {
                VirtualUnlock(view.base + at, (std::min)(kPiece, view.size - at));
                Sleep(1);
            }
        report.tookMs = GetTickCount64() - start;
        report.released = resident;
        resident = residentBytes();
        ++report.releases;
    }
    report.resident = resident;
    // What the driver uses comes back at once, so each release is rarer.
    if (large || views.empty())
        report.waitMs = (std::min<std::uint64_t>)(report.waitMs * 2, kLongestWaitMs);
    ++report.checks;
}

static DWORD WINAPI run(void*)
{
    for (;;)
    {
        Sleep(static_cast<DWORD>(ReniumShaderCache.waitMs));
        check();
    }
}

static void start()
{
    wchar_t off[2]{};
    if (ReniumShaderCache.waitMs
        || (GetEnvironmentVariableW(L"RENIUM_NO_STUDIO_PATCHES", off, ARRAYSIZE(off)) == 1 && off[0] == L'1'))
        return;
    ReniumShaderCache.waitMs = kFirstCheckMs;
    if (const HANDLE thread = CreateThread(nullptr, 0, run, nullptr, 0, nullptr))
        CloseHandle(thread);
}
}
