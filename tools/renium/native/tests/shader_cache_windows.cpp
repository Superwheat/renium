#define NOMINMAX
#include "../renium_shader_cache_windows.h"

#include <winioctl.h>

#include <cstdio>
#include <filesystem>

using namespace renium_shader_cache;

static int failures = 0;
static void expect(bool passed, const char* name)
{
    if (passed)
        return;
    std::fprintf(stderr, "shader cache: %s\n", name);
    ++failures;
}

// A file as large as asked that takes little of the disk, mapped as the driver
// maps its cache.
struct Mapping
{
    static constexpr SIZE_T kMarkStep = 1 << 20;
    SIZE_T size;
    char* base;

    Mapping(const std::filesystem::path& path, SIZE_T size) : size(size)
    {
        const HANDLE file = CreateFileW(path.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr, CREATE_NEW, 0, nullptr);
        DWORD done = 0;
        DeviceIoControl(file, FSCTL_SET_SPARSE, nullptr, 0, nullptr, 0, &done, nullptr);
        for (std::uint64_t at = 0; at < size; at += kMarkStep)
        {
            OVERLAPPED place{};
            place.Offset = static_cast<DWORD>(at);
            const std::uint64_t mark = ~at;
            WriteFile(file, &mark, sizeof(mark), &done, &place);
        }
        const HANDLE section = CreateFileMappingW(file, nullptr, PAGE_READWRITE, 0, static_cast<DWORD>(size), nullptr);
        base = static_cast<char*>(MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, size));
        CloseHandle(section);
        CloseHandle(file);
    }
    ~Mapping() { UnmapViewOfFile(base); }

    bool readsRight() const
    {
        bool right = true;
        for (SIZE_T at = 0; at < size; at += kPage)
        {
            const auto value = *reinterpret_cast<const volatile std::uint64_t*>(base + at);
            right &= value == (at % kMarkStep ? 0 : ~static_cast<std::uint64_t>(at));
        }
        return right;
    }

    // Windows takes some out by itself when memory is short, a release takes all.
    SIZE_T residentPages() const
    {
        std::vector<PSAPI_WORKING_SET_EX_INFORMATION> pages(size / kPage);
        for (SIZE_T page = 0; page < pages.size(); ++page)
            pages[page].VirtualAddress = base + page * kPage;
        if (!K32QueryWorkingSetEx(GetCurrentProcess(), pages.data(), static_cast<DWORD>(pages.size() * sizeof(pages[0]))))
            return ~SIZE_T{};
        return std::ranges::count_if(pages, [](const auto& page) { return page.VirtualAttributes.Valid; });
    }
};

int main()
{
    constexpr SIZE_T kLargeFile = kLarge + (16 << 20), kSmallFile = 64 << 20;
    const auto root = std::filesystem::temp_directory_path()
        / ("renium-shader-cache-" + std::to_string(GetCurrentProcessId()));
    const auto cache = root / "NVIDIA" / "DXCache";
    std::filesystem::create_directories(cache);
    const Report& report = ReniumShaderCache;
    ReniumShaderCache.waitMs = kFirstCheckMs;
    {
        const Mapping other(cache / "0002a93c.bin", kLargeFile);
        expect(other.readsRight(), "another file reads right");
        check();
        expect(other.residentPages() != 0, "another file stays resident");
        expect(!report.mapped && !report.releases, "another file is no shader cache");
        expect(report.waitMs == 2 * kFirstCheckMs, "a search that found nothing makes the next one later");
    }
    {
        const Mapping cacheFile(cache / "0002a93c.nvph", kSmallFile);
        expect(cacheFile.readsRight(), "a small cache reads right");
        check();
        expect(report.mapped == kSmallFile, "a small cache is found");
        expect(cacheFile.residentPages() != 0 && !report.releases, "a small cache stays resident");
        expect(report.waitMs == 2 * kFirstCheckMs, "the interval stays while there is nothing to release");
    }
    {
        const Mapping cacheFile(cache / "fc52a93c.nvph", kLargeFile);
        for (std::uint64_t releases = 1; releases <= 2; ++releases)
        {
            expect(cacheFile.readsRight(), "a large cache reads right");
            expect(cacheFile.residentPages() != 0, "a large cache is resident once read");
            check();
            expect(report.mapped == kLargeFile, "a grown cache is found where it is mapped now");
            expect(cacheFile.residentPages() == 0, "a large cache leaves the working set");
            expect(report.releases == releases && report.released >= kLarge && !report.resident, "the report tells of it");
        }
        std::printf("%llu MB released in %llu ms\n", report.released >> 20, report.tookMs);
        expect(report.waitMs == 8 * kFirstCheckMs, "each release makes the next one later");
        expect(cacheFile.readsRight(), "a released cache reads right");
    }
    std::filesystem::remove_all(root);
    return failures;
}
