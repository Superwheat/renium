#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <winsock2.h>
#include <windows.h>
#include <ws2tcpip.h>
#include <msxml6.h>
#include <Psapi.h>
#include <algorithm>
#include <atomic>
#include <charconv>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace {
struct Patch {
    std::uint64_t address;
    std::uint32_t size;
    unsigned char before[6], after[6];
};

struct Parameters {
    std::uint32_t size;
    std::uint16_t port, entry;
    std::uint64_t setopt;
    std::uint32_t prefixSize, patchCount;
    unsigned char prefix[32];
    char token[40];
    Patch patches[8];
    std::uint32_t status;
    char error[188], closed[24];
};
static_assert(sizeof(Patch) == 24 && sizeof(Parameters) == 504);

struct Target {
    std::string token, local, marker, access;
    std::uint16_t port;
};

struct Change {
    std::uintptr_t address;
    std::vector<unsigned char> before;
};

struct Import {
    void** slot;
    void* original;
    void* replacement;
};

enum class Route { Direct, Save, Web };

using Setopt = int (*)(void*, int, void*);
constexpr int kHttpGet = 80, kHttpVersion = 84, kUrl = 10002, kCustomRequest = 10036, kNoProxy = 10177;
constexpr int kOutOfMemory = 27;
#if defined(_M_ARM64)
constexpr std::uint32_t kWait = 0x14000000;
constexpr std::uintptr_t kReach = 0x7ff0000;
constexpr auto kEntry = &CONTEXT::X0, kNext = &CONTEXT::Pc;
#else
constexpr std::uint16_t kWait = 0xfeeb;
constexpr std::uintptr_t kReach = 0x7fff0000;
constexpr auto kEntry = &CONTEXT::Rcx, kNext = &CONTEXT::Rip;
#endif

std::mutex mutex;
std::atomic<const Target*> target{nullptr};
std::atomic<Setopt> originalSetopt{nullptr};
decltype(&CreateProcessW) originalCreateProcess = nullptr;
decltype(&CoCreateInstance) originalCreateInstance = nullptr;
bool complete = false;
std::vector<Change> changes;
std::vector<Import> imports;
}

extern "C" __declspec(dllexport) std::uint32_t ReniumSavesPort = 0;

namespace {
std::string PlainPath(std::string_view path) {
    std::string text;
    for (std::size_t i = 0; i < path.size(); ++i) {
        const auto code = path[i] == '%' ? path.substr(i + 1, 2) : std::string_view();
        unsigned char value = 0;
        if (code.size() == 2 && std::from_chars(code.data(), code.data() + 2, value, 16).ptr == code.data() + 2) {
            text += static_cast<char>(value);
            i += 2;
        } else {
            text += path[i];
        }
    }
    return text;
}

std::string Lower(std::string text) {
    for (auto& letter : text)
        if (letter >= 'A' && letter <= 'Z') letter += 32;
    return text;
}

std::string_view WithoutScheme(std::string_view url) {
    const auto scheme = url.find("://");
    return scheme == std::string_view::npos ? url : url.substr(scheme + 3);
}

Route RouteOf(std::string_view url) {
    const auto address = WithoutScheme(url.substr(0, url.find_first_of("?#")));
    const auto slash = std::min(address.find('/'), address.size());
    auto host = Lower(std::string(address.substr(0, slash)));
    host.erase(0, host.rfind('@') + 1);
    host.resize(host.starts_with('[') ? host.find(']') + 1 : std::min(host.find(':'), host.size()));
    if (host == "localhost" || host == "127.0.0.1" || host == "[::1]") return Route::Direct;
    const auto isPartOf = [&](std::string_view domain) {
        return host == domain || host.ends_with("." + std::string(domain));
    };
    constexpr std::string_view domains[] = {"roblox.com", "rbxcdn.com", "rbxinfra.com", "rbx.com", "robloxlabs.com",
        "roblox.cn", "robloxdev.cn", "roblox.qq.com"};
    if (std::ranges::none_of(domains, isPartOf)) return Route::Web;
    const auto text = host + Lower(PlainPath(address.substr(slash)));
    for (const char* part : {"persistence", "datastore", "data-store", "memorystore", "memory-store", "ums-service", "queue-api", "/award-badge"})
        if (text.find(part) != std::string::npos) return Route::Save;
    return Route::Direct;
}

bool HasNoRealAnswer(std::string_view url, std::string_view access) {
    const auto address = WithoutScheme(url);
    return !access.empty()
        && ((address.starts_with("develop.") && url.ends_with(access)) || address.starts_with("csm.roblox.com/v1/router"));
}

int SetoptHook(void* handle, int option, void* value) {
    const auto original = originalSetopt.load();
    if (option != kUrl || !value) return original(handle, option, value);
    try {
        const std::string_view url(static_cast<const char*>(value));
        const auto& current = *target.load();
        if (url.ends_with(current.marker)) {
            const std::string real(url.substr(0, url.size() - current.marker.size() - 1));
            if (const int failed = original(handle, kHttpGet, reinterpret_cast<void*>(1))) return failed;
            if (const int failed = original(handle, kCustomRequest, const_cast<char*>("GET"))) return failed;
            return original(handle, kUrl, const_cast<char*>(real.c_str()));
        }
        const auto route = HasNoRealAnswer(url, current.access) ? Route::Save : RouteOf(url);
        if (route == Route::Direct) return original(handle, option, value);
        const std::string local = current.local + (route == Route::Web ? "web/" + std::string(url) : std::string(WithoutScheme(url)));
        original(handle, kNoProxy, const_cast<char*>("127.0.0.1"));
        original(handle, kHttpVersion, reinterpret_cast<void*>(2));
        return original(handle, kUrl, const_cast<char*>(local.c_str()));
    } catch (...) {
        return kOutOfMemory;
    }
}

bool Cover(DWORD child) {
    WSADATA data{};
    if (WSAStartup(MAKEWORD(2, 2), &data)) return false;
    const auto& current = *target.load();
    const SOCKET connection = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_port = htons(current.port);
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    const DWORD timeout = 30'000;
    setsockopt(connection, SOL_SOCKET, SO_RCVTIMEO, reinterpret_cast<const char*>(&timeout), sizeof(timeout));
    const std::string request = "GET /" + current.token + "/child/" + std::to_string(child) + " HTTP/1.1\r\n\r\n";
    char reply[12]{};
    int size = 0;
    if (connect(connection, reinterpret_cast<const sockaddr*>(&address), sizeof(address)) == 0
        && send(connection, request.data(), static_cast<int>(request.size()), 0) == static_cast<int>(request.size())) {
        while (size < static_cast<int>(sizeof(reply))) {
            const int read = recv(connection, reply + size, static_cast<int>(sizeof(reply)) - size, 0);
            if (read <= 0) break;
            size += read;
        }
    }
    closesocket(connection);
    WSACleanup();
    return std::string_view(reply, size) == "HTTP/1.1 200";
}

bool IsSameProgram(HANDLE process) {
    wchar_t own[4096], other[4096];
    DWORD ownSize = 4096, otherSize = 4096;
    return !QueryFullProcessImageNameW(GetCurrentProcess(), 0, own, &ownSize)
        || !QueryFullProcessImageNameW(process, 0, other, &otherSize)
        || _wcsicmp(own, other) == 0;
}

bool LoadUpToEntry(const PROCESS_INFORMATION& child) {
    CONTEXT context{};
    context.ContextFlags = CONTEXT_CONTROL | CONTEXT_INTEGER;
    auto entry = kWait;
    if (!GetThreadContext(child.hThread, &context)) return false;
    const auto address = context.*kEntry;
    const auto code = reinterpret_cast<void*>(address);
    if (!ReadProcessMemory(child.hProcess, code, &entry, sizeof(entry), nullptr)
        || !WriteProcessMemory(child.hProcess, code, &kWait, sizeof(kWait), nullptr)) return false;
    FlushInstructionCache(child.hProcess, code, sizeof(kWait));
    const auto deadline = GetTickCount64() + 30'000;
    do {
        if (GetTickCount64() > deadline || ResumeThread(child.hThread) == static_cast<DWORD>(-1)) return false;
        Sleep(5);
        if (SuspendThread(child.hThread) == static_cast<DWORD>(-1) || !GetThreadContext(child.hThread, &context)) return false;
    } while (context.*kNext != address);
    return WriteProcessMemory(child.hProcess, code, &entry, sizeof(entry), nullptr)
        && FlushInstructionCache(child.hProcess, code, sizeof(entry));
}

BOOL WINAPI CreateProcessHook(LPCWSTR application, LPWSTR command, LPSECURITY_ATTRIBUTES process,
    LPSECURITY_ATTRIBUTES thread, BOOL inherit, DWORD flags, LPVOID environment, LPCWSTR directory,
    LPSTARTUPINFOW startup, LPPROCESS_INFORMATION created) {
    if (!originalCreateProcess(application, command, process, thread, inherit, flags | CREATE_SUSPENDED,
            environment, directory, startup, created)) return FALSE;
    if (IsSameProgram(created->hProcess) && !(LoadUpToEntry(*created) && Cover(created->dwProcessId))) {
        TerminateProcess(created->hProcess, 1);
        CloseHandle(created->hThread);
        CloseHandle(created->hProcess);
        SetLastError(ERROR_ACCESS_DENIED);
        return FALSE;
    }
    if (!(flags & CREATE_SUSPENDED)) ResumeThread(created->hThread);
    return TRUE;
}

HRESULT WINAPI CreateInstanceHook(REFCLSID type, LPUNKNOWN outer, DWORD context, REFIID wanted, LPVOID* created) {
    if (wanted != __uuidof(IXMLHTTPRequest2)) return originalCreateInstance(type, outer, context, wanted, created);
    if (created) *created = nullptr;
    return REGDB_E_CLASSNOTREG;
}

void SetSlot(void** slot, void* value) {
    DWORD previous = 0;
    if (!VirtualProtect(slot, sizeof(*slot), PAGE_READWRITE, &previous))
        throw std::runtime_error("Cannot change a Studio import");
    InterlockedExchangePointer(slot, value);
    VirtualProtect(slot, sizeof(*slot), previous, &previous);
}

void HookImports() {
    const auto find = [](const wchar_t* module, const char* name) {
        const auto loaded = GetModuleHandleW(module);
        return loaded ? reinterpret_cast<void*>(GetProcAddress(loaded, name)) : nullptr;
    };
    const auto launch = find(L"kernelbase.dll", "CreateProcessW"), instance = find(L"ole32.dll", "CoCreateInstance");
    originalCreateProcess = reinterpret_cast<decltype(&CreateProcessW)>(launch);
    originalCreateInstance = reinterpret_cast<decltype(&CoCreateInstance)>(instance);
    if (!launch) throw std::runtime_error("Windows has no process launch to follow");
    const std::pair<void*, void*> hooks[] = {
        {launch, reinterpret_cast<void*>(&CreateProcessHook)},
        {find(L"kernel32.dll", "CreateProcessW"), reinterpret_cast<void*>(&CreateProcessHook)},
        {instance, reinterpret_cast<void*>(&CreateInstanceHook)},
    };
    HMODULE modules[2048];
    DWORD bytes = 0;
    if (!EnumProcessModules(GetCurrentProcess(), modules, sizeof(modules), &bytes) || bytes > sizeof(modules))
        throw std::runtime_error("Cannot read Studio's modules");
    for (std::size_t i = 0; i < bytes / sizeof(HMODULE); ++i) {
        const auto base = reinterpret_cast<unsigned char*>(modules[i]);
        const auto header = reinterpret_cast<const IMAGE_NT_HEADERS*>(
            base + reinterpret_cast<const IMAGE_DOS_HEADER*>(base)->e_lfanew);
        const auto& table = header->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IAT];
        const auto slots = reinterpret_cast<void**>(base + table.VirtualAddress);
        for (std::size_t slot = 0; slot < table.Size / sizeof(void*); ++slot)
            for (const auto& [original, replacement] : hooks)
                if (original && slots[slot] == original) {
                    imports.push_back({slots + slot, original, replacement});
                    SetSlot(slots + slot, replacement);
                    break;
                }
    }
}

// Puts code where a jump of one instruction at `address` reaches it.
unsigned char* PlaceNear(std::uintptr_t address, const std::vector<unsigned char>& code) {
    const auto allocate = reinterpret_cast<decltype(&VirtualAlloc2)>(
        GetProcAddress(GetModuleHandleW(L"kernelbase.dll"), "VirtualAlloc2"));
    MEM_ADDRESS_REQUIREMENTS range{};
    range.LowestStartingAddress = reinterpret_cast<void*>((address - kReach) & ~std::uintptr_t{0xffff});
    range.HighestEndingAddress = reinterpret_cast<void*>((address + kReach) | 0xffff);
    MEM_EXTENDED_PARAMETER parameter{};
    parameter.Type = MemExtendedParameterAddressRequirements;
    parameter.Pointer = &range;
    void* memory = !allocate ? nullptr : allocate(GetCurrentProcess(), nullptr, code.size(),
        MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE, &parameter, 1);
    if (!memory) throw std::runtime_error("There is no free memory near Studio's request code");
    std::memcpy(memory, code.data(), code.size());
    DWORD previous = 0;
    if (!VirtualProtect(memory, code.size(), PAGE_EXECUTE_READ, &previous))
        throw std::runtime_error("Cannot protect the code of the saves helper");
    FlushInstructionCache(GetCurrentProcess(), memory, code.size());
    return static_cast<unsigned char*>(memory);
}

std::vector<unsigned char> Jump(std::uintptr_t destination) {
#if defined(__aarch64__) || defined(_M_ARM64)
    // ldr x16, [pc, #8]; br x16; .quad destination
    std::vector<unsigned char> bytes(16);
    const std::uint32_t words[] = {0x58000050, 0xd61f0200};
    std::memcpy(bytes.data(), words, sizeof(words));
    std::memcpy(bytes.data() + 8, &destination, sizeof(destination));
#else
    // jmp qword ptr [rip]; .quad destination. Preserve every argument register.
    std::vector<unsigned char> bytes(14);
    bytes[0] = 0xff; bytes[1] = 0x25;
    std::memcpy(bytes.data() + 6, &destination, sizeof(destination));
#endif
    return bytes;
}

std::vector<unsigned char> NearJump(std::uintptr_t from, const unsigned char* to) {
    const auto distance = reinterpret_cast<std::intptr_t>(to) - static_cast<std::intptr_t>(from);
#if defined(_M_ARM64)
    const auto jump = kWait | (static_cast<std::uint32_t>(distance >> 2) & 0x3ffffff);
    std::vector<unsigned char> bytes(4);
    std::memcpy(bytes.data(), &jump, 4);
#else
    std::vector<unsigned char> bytes(5, 0xe9);
    const auto relative = static_cast<std::int32_t>(distance - 5);
    std::memcpy(bytes.data() + 1, &relative, 4);
#endif
    return bytes;
}

// Replaces one instruction while other threads run. None can stand inside it,
// and one that comes to it turns on the spot until all of it is there. Threads
// are not paused: in Wine, one that is just being started never answers then.
void ReplaceInstruction(std::uintptr_t address, const std::vector<unsigned char>& bytes) {
    const auto code = reinterpret_cast<unsigned char*>(address);
    auto start = kWait;
    const auto live = reinterpret_cast<std::atomic<decltype(start)>*>(code);
    const auto everywhere = [&] {
        FlushInstructionCache(GetCurrentProcess(), code, bytes.size());
        FlushProcessWriteBuffers();
    };
    DWORD previous = 0;
    if (!VirtualProtect(code, bytes.size(), PAGE_EXECUTE_READWRITE, &previous))
        throw std::runtime_error("Cannot change Studio's code");
    live->store(kWait);
    everywhere();
    std::memcpy(code + sizeof(start), bytes.data() + sizeof(start), bytes.size() - sizeof(start));
    everywhere();
    std::memcpy(&start, bytes.data(), sizeof(start));
    live->store(start);
    everywhere();
    VirtualProtect(code, bytes.size(), previous, &previous);
}

void Replace(std::uintptr_t address, const std::vector<unsigned char>& bytes) {
    const auto code = reinterpret_cast<const unsigned char*>(address);
    changes.push_back({address, {code, code + bytes.size()}});
    ReplaceInstruction(address, bytes);
}

void Restore() {
    complete = false;
    while (!changes.empty()) {
        ReplaceInstruction(changes.back().address, changes.back().before);
        changes.pop_back();
    }
    while (!imports.empty()) {
        const auto [slot, original, replacement] = imports.back();
        HMODULE owner = nullptr;
        if (GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                reinterpret_cast<LPCWSTR>(slot), &owner) && *slot == replacement)
            SetSlot(slot, original);
        imports.pop_back();
    }
    ReniumSavesPort = 0;
}

void Start(const Parameters& input) {
    if (input.size != sizeof(Parameters) || input.patchCount > std::size(input.patches)
        || input.entry >= input.prefixSize || input.prefixSize > sizeof(input.prefix)
        || !input.port || !input.token[0] || input.token[sizeof(input.token) - 1]
        || input.closed[sizeof(input.closed) - 1])
        throw std::runtime_error("Invalid saves request");
    const std::string token(input.token), closed(input.closed);
    target = new Target{token, "http://127.0.0.1:" + std::to_string(input.port) + "/" + token + "/",
        "reniumreal=" + token, closed.empty() ? "" : "/v1/universes/" + closed + "/configuration", input.port};
    if (complete) {
        ReniumSavesPort = input.port;
        return;
    }
    Restore();
    HMODULE module = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            reinterpret_cast<LPCWSTR>(&SetoptHook), &module))
        throw std::runtime_error("Cannot keep the saves helper loaded");
    // Headless Studio stands there with a jump of its own, which moves like any other code.
    const auto live = reinterpret_cast<const unsigned char*>(input.setopt);
    const auto jumps = Jump(0);
    const bool jumped = std::memcmp(live, jumps.data(), jumps.size() - sizeof(std::uintptr_t)) == 0;
    if (!jumped && std::memcmp(live, input.prefix, input.prefixSize) != 0)
        throw std::runtime_error("Studio's request code was changed by something else");
    for (std::uint32_t i = 0; i < input.patchCount; ++i) {
        const auto& patch = input.patches[i];
        if (patch.size > sizeof(patch.before)
            || std::memcmp(reinterpret_cast<const void*>(patch.address), patch.before, patch.size) != 0)
            throw std::runtime_error("Studio's save checks were changed by something else");
    }
    const auto entry = input.setopt + (jumped ? 0 : input.entry);
    const auto moved = jumped ? jumps.size() : input.prefixSize;
    const auto rest = Jump(input.setopt + moved);
    const auto hook = Jump(reinterpret_cast<std::uintptr_t>(&SetoptHook));
    std::vector<unsigned char> code(live, live + moved);
    code.insert(code.end(), rest.begin(), rest.end());
    code.insert(code.end(), hook.begin(), hook.end());
    const auto placed = PlaceNear(entry, code);
    originalSetopt = reinterpret_cast<Setopt>(placed);
    try {
        Replace(entry, NearJump(entry, placed + moved + rest.size()));
        ReniumSavesPort = input.port;
        HookImports();
        for (std::uint32_t i = 0; i < input.patchCount; ++i) {
            const auto& patch = input.patches[i];
            Replace(patch.address, {patch.after, patch.after + patch.size});
        }
        complete = true;
    } catch (...) {
        Restore();
        throw;
    }
}
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumSavesStart(void* input) {
    auto& parameters = *static_cast<Parameters*>(input);
    std::lock_guard lock(mutex);
    try {
        Start(parameters);
        parameters.status = 1;
    } catch (const std::exception& error) {
        std::snprintf(parameters.error, sizeof(parameters.error), "%s", error.what());
    }
    return 0;
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumSavesStop(void*) {
    std::lock_guard lock(mutex);
    try {
        Restore();
        return 1;
    } catch (const std::exception&) {
        return 0;
    }
}
