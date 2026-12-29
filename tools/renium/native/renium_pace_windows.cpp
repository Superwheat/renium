#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <winsock2.h>
#include <windows.h>
#include <ws2tcpip.h>
#include <thread>
#include <utility>
#include <vector>
#include "renium_pace_process.h"
#pragma comment(lib, "synchronization.lib")
#pragma comment(lib, "ws2_32.lib")

namespace {
struct Parameters {
    std::uint32_t size, window, status, unused;
    std::uint64_t coarse;
    wchar_t test[64];
};
static_assert(sizeof(Parameters) == 152);

std::atomic<DWORD> window{0};
constexpr DWORD kPresentMs = 60'000;
std::atomic<HANDLE> others[16];
wchar_t test[64];

decltype(&QueryPerformanceCounter) realCounter;
decltype(&GetTickCount) realTicks;
decltype(&GetTickCount64) realTicks64;
DWORD (WINAPI* realTimeGetTime)();
decltype(&GetSystemTimeAsFileTime) realFileTime;
decltype(&WaitOnAddress) realWait;
decltype(&Sleep) realSleep;
decltype(&getaddrinfo) realSearch;
decltype(&connect) realConnect;
decltype(&send) realSend;
decltype(&recv) realReceive;
decltype(&closesocket) realClose;
std::int64_t (__cdecl* realPerformance)();
std::int64_t (__cdecl* realTime)(std::int64_t*);
std::int64_t (__cdecl* realSystem)();
int (__cdecl* realDate)(std::tm*, const std::int64_t*);

std::int64_t Now() {
    LARGE_INTEGER now;
    realCounter(&now);
    return now.QuadPart;
}
std::uint64_t AheadMs() { return Ahead() / (second / 1000); }

std::atomic<std::uint32_t> wakes{0};

void Wake() {
    wakes.fetch_add(1);
    WakeByAddressAll(&wakes);
    WakeListed([](void* address, std::uint32_t) { WakeByAddressAll(address); });
}

DWORD LeftMs(std::int64_t end) { return static_cast<DWORD>((Left(end) * 1000 + second - 1) / second); }

BOOL WINAPI OnWait(volatile VOID* address, PVOID compare, SIZE_T size, DWORD ms) {
    const auto length = ms * second / 1000;
    if (!Follows(length)) return realWait(address, compare, size, ms);
    const auto end = Now() + Ahead() + length;
    const Listed listed(const_cast<void*>(address));
    const auto left = LeftMs(end);
    if (left && realWait(address, compare, size, left)
        && (std::memcmp(const_cast<const void*>(address), compare, size) || LeftMs(end)))
        return TRUE;
    SetLastError(ERROR_TIMEOUT);
    return FALSE;
}

void WINAPI OnSleep(DWORD ms) {
    const auto length = ms * second / 1000;
    if (!Follows(length)) return realSleep(ms);
    const auto end = Now() + Ahead() + length;
    for (;;) {
        auto seen = wakes.load();
        const auto left = LeftMs(end);
        if (!left) return;
        realWait(&wakes, &seen, sizeof(seen), left);
    }
}

BOOL WINAPI OnCounter(LARGE_INTEGER* counter) {
    counter->QuadPart = Now() + Ahead();
    return TRUE;
}
std::int64_t __cdecl OnPerformance() { return Now() + Ahead(); }
DWORD WINAPI OnTicks() { return realTicks() + static_cast<DWORD>(AheadMs()); }
ULONGLONG WINAPI OnTicks64() { return realTicks64() + AheadMs(); }
DWORD WINAPI OnTimeGetTime() { return realTimeGetTime() + static_cast<DWORD>(AheadMs()); }

Range Section(const char* wanted) {
    const auto* image = reinterpret_cast<const char*>(GetModuleHandleW(nullptr));
    const auto* header = reinterpret_cast<const IMAGE_NT_HEADERS*>(image + reinterpret_cast<const IMAGE_DOS_HEADER*>(image)->e_lfanew);
    const auto* section = IMAGE_FIRST_SECTION(header);
    for (int left = header->FileHeader.NumberOfSections; left; --left, ++section)
        if (!std::strncmp(reinterpret_cast<const char*>(section->Name), wanted, sizeof(section->Name)))
            return {image + section->VirtualAddress, image + section->VirtualAddress + section->Misc.VirtualSize};
    return {};
}
Range StudioCode() { return Section(".text"); }
Range StudioTexts() { return Section(".rdata"); }

#ifdef _M_ARM64
// Windows on ARM only finds functions that keep a frame pointer by itself.
void* GoBack(CONTEXT& at) {
    DWORD64 image = 0, frame = 0;
    void* handler = nullptr;
    if (const auto function = RtlLookupFunctionEntry(at.Pc, &image, nullptr))
        RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, at.Pc, function, &at, &handler, &frame, nullptr);
    else
        at.Pc = at.Lr;
    return reinterpret_cast<void*>(at.Pc);
}

__declspec(noinline) std::int64_t WallAhead(DWORD callers) {
    if (!AsksForCaller()) return 0;
    CONTEXT at;
    RtlCaptureContext(&at);
    GoBack(at);
    Caller caller{};
    for (DWORD frame = 0; frame < callers; ++frame) caller.frames[frame] = GoBack(at);
    return WallAhead(caller);
}
#else
__declspec(noinline) std::int64_t WallAhead(DWORD callers) {
    if (!AsksForCaller()) return 0;
    Caller caller{};
    return CaptureStackBackTrace(2, callers, caller.frames, nullptr) == callers ? WallAhead(caller) : 0;
}
#endif

std::int64_t FileTicks(std::int64_t ahead) { return ahead * 10'000 / (second / 1000); }

std::uint64_t FileTime(std::int64_t ahead) {
    FILETIME time;
    realFileTime(&time);
    return (static_cast<std::uint64_t>(time.dwHighDateTime) << 32 | time.dwLowDateTime) + FileTicks(ahead);
}

std::int64_t __cdecl OnSystem() { return realSystem() + FileTicks(WallAhead(kDateCallers)); }

void WINAPI OnFileTime(LPFILETIME time) {
    const auto now = FileTime(WallAhead(kDateCallers));
    *time = {static_cast<DWORD>(now), static_cast<DWORD>(now >> 32)};
}

std::int64_t __cdecl OnTime(std::int64_t* out) {
    const auto ahead = WallAhead(kTimeCallers);
    if (!ahead) return realTime(out);
    const auto now = static_cast<std::int64_t>((FileTime(ahead) - 116'444'736'000'000'000) / 10'000'000);
    if (out) *out = now;
    return now;
}

std::uint64_t Connection(SOCKET socket) { return static_cast<std::uint64_t>(GetCurrentProcessId()) << 32 | static_cast<std::uint32_t>(socket); }

int WSAAPI OnSearch(PCSTR host, PCSTR service, const ADDRINFOA* hints, PADDRINFOA* found) {
    const Search search(host, static_cast<std::uint64_t>(GetCurrentProcessId()) << 32 | GetCurrentThreadId());
    return realSearch(host, service, hints, found);
}

int WSAAPI OnConnect(SOCKET socket, const sockaddr* peer, int size) {
    NoteConnects(socket, Connection(socket), peer);
    return realConnect(socket, peer, size);
}

int WSAAPI OnSend(SOCKET socket, const char* data, int size, int flags) {
    const auto error = WSAGetLastError();
    NoteSent(socket, Connection(socket), data, std::max(size, 0));
    WSASetLastError(error);
    return realSend(socket, data, size, flags);
}

int WSAAPI OnReceive(SOCKET socket, char* data, int size, int flags) {
    const auto received = realReceive(socket, data, size, flags);
    if (received > 0 && !(flags & MSG_PEEK)) Answered(*shared, Connection(socket));
    return received;
}

int WSAAPI OnClose(SOCKET socket) {
    Closed(Connection(socket));
    return realClose(socket);
}

bool AnyKeyPressed() {
    bool pressed = false;
    for (int key = 1; key < 255; ++key) pressed |= GetAsyncKeyState(key) != 0;
    return pressed;
}

// When someone last used the keyboard or the mouse. Wine also says so of each
// window that opens under a pointer at rest.
DWORD LastUsed() {
    static const bool wine = GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "wine_get_version") != nullptr;
    static DWORD said = 0, used = ::GetTickCount() - kPresentMs;
    static POINT pointer{LONG_MIN, LONG_MIN};
    LASTINPUTINFO input{sizeof(input)};
    if (!GetLastInputInfo(&input) || input.dwTime == said) return used;
    said = input.dwTime;
    POINT now{};
    GetCursorPos(&now);
    const auto before = std::exchange(pointer, now);
    const bool moved = before.x != LONG_MIN && (before.x != now.x || before.y != now.y);
    if (!wine || AnyKeyPressed() || moved) used = said;
    return used;
}

bool LooksFront() {
    DWORD owner = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &owner);
    const bool present = ::GetTickCount() - LastUsed() < kPresentMs;
    return present && owner && (owner == GetCurrentProcessId() || owner == window);
}

// Someone may play or look on while the window is in front and they are there. A
// frame does not wait to learn that: in Wine all programs ask one server, which
// can take longer than the frame. While nothing recent is known the test runs in
// real time.
bool IsFront() {
    static std::atomic<std::int64_t> looked{0};
    static std::atomic<bool> looks{false}, front{true};
    const auto now = Now();
    if (now - looked > second) front = true;
    if (now - looked < second / 20 || looks.exchange(true)) return front;
    looked = now;
    const auto look = [](PTP_CALLBACK_INSTANCE, void*) {
        front = LooksFront();
        looks = false;
    };
    if (!TrySubmitThreadpoolCallback(look, nullptr, nullptr)) look(nullptr, nullptr);
    return front;
}

void Skipped() {
    Wake();
    for (std::size_t at = 0; at < std::size(others); ++at)
        if (const HANDLE other = others[at]) SetEvent(other);
}

int __cdecl OnDate(std::tm* date, const std::int64_t* time) {
    return AnswersQuestion(date, time) ? 0 : realDate(date, time);
}

// Each process of a test wakes its own waits, called by an event of its own. The
// editor's window outlives its tests and keeps the events of their processes, so
// what tells whether one is free is a mutex, which ends with its process.
void ListenToOthers() {
    std::thread([] {
        wchar_t name[96];
        HANDLE own = nullptr;
        std::size_t place = 0;
        for (; place < std::size(others); ++place) {
            swprintf_s(name, L"%s-%zu-taken", test, place);
            const HANDLE taken = CreateMutexW(nullptr, FALSE, name);
            const auto got = taken ? WaitForSingleObject(taken, 0) : WAIT_FAILED;
            if (got == WAIT_OBJECT_0 || got == WAIT_ABANDONED) break;
            if (taken) CloseHandle(taken);
        }
        swprintf_s(name, L"%s-%zu", test, place);
        if (place < std::size(others)) own = CreateEventW(nullptr, FALSE, FALSE, name);
        if (!own) return;
        for (;;) {
            if (WaitForSingleObject(own, 200) == WAIT_OBJECT_0) {
                Wake();
                continue;
            }
            if (shared->processes < 2) continue;
            for (std::size_t at = 0; at < std::size(others); ++at) {
                if (at == place || others[at]) continue;
                swprintf_s(name, L"%s-%zu", test, at);
                others[at] = OpenEventW(EVENT_MODIFY_STATE, FALSE, name);
            }
        }
    }).detach();
}

struct Hook {
    const char* name;
    void* replacement;
    void** original;
    bool needed;
};
template <typename Function>
constexpr Hook Replaces(const char* name, Function* replacement, Function** original, bool needed = false) {
    return {name, reinterpret_cast<void*>(replacement), reinterpret_cast<void**>(original), needed};
}
}

namespace {
Hook hooks[] = {
    Replaces("QueryPerformanceCounter", &OnCounter, &realCounter, true),
    Replaces("WaitOnAddress", &OnWait, &realWait, true),
    Replaces("_gmtime64_s", &OnDate, &realDate, true),
    Replaces("_time64", &OnTime, &realTime, true),
    Replaces("GetSystemTimeAsFileTime", &OnFileTime, &realFileTime, true),
    Replaces("_Xtime_get_ticks", &OnSystem, &realSystem),
    Replaces("_Query_perf_counter", &OnPerformance, &realPerformance),
    Replaces("GetTickCount", &OnTicks, &realTicks),
    Replaces("GetTickCount64", &OnTicks64, &realTicks64),
    Replaces("timeGetTime", &OnTimeGetTime, &realTimeGetTime),
    Replaces("Sleep", &OnSleep, &realSleep),
};
Hook sockets[] = {
    Replaces("getaddrinfo", &OnSearch, &realSearch),
    Replaces("connect", &OnConnect, &realConnect),
    Replaces("send", &OnSend, &realSend),
    Replaces("recv", &OnReceive, &realReceive),
    Replaces("closesocket", &OnClose, &realClose),
};

bool Swap(void** slot, void* value) {
    DWORD access = 0;
    if (!VirtualProtect(slot, sizeof(*slot), PAGE_READWRITE, &access)) return false;
    InterlockedExchangePointer(slot, value);
    VirtualProtect(slot, sizeof(*slot), access, &access);
    return true;
}

template <typename Visit>
void EachImport(HMODULE module, Visit visit) {
    auto* image = reinterpret_cast<BYTE*>(module);
    const auto* header = reinterpret_cast<const IMAGE_NT_HEADERS*>(image + reinterpret_cast<const IMAGE_DOS_HEADER*>(image)->e_lfanew);
    const auto imports = header->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT].VirtualAddress;
    if (!imports) return;
    for (auto* library = reinterpret_cast<const IMAGE_IMPORT_DESCRIPTOR*>(image + imports); library->Name; ++library) {
        if (!library->OriginalFirstThunk) continue;
        auto* slot = reinterpret_cast<void**>(image + library->FirstThunk);
        for (auto* entry = reinterpret_cast<const IMAGE_THUNK_DATA*>(image + library->OriginalFirstThunk); entry->u1.AddressOfData; ++entry, ++slot)
            visit(slot, IMAGE_SNAP_BY_ORDINAL(entry->u1.Ordinal)
                ? nullptr : reinterpret_cast<const IMAGE_IMPORT_BY_NAME*>(image + entry->u1.AddressOfData)->Name);
    }
}

enum Status : std::uint32_t { kRuns = 1, kInvalid, kNoMemory, kNoImport, kNoAccess };

Status Install(HMODULE module, std::uint64_t coarse) {
    const auto winsock = GetModuleHandleW(L"ws2_32.dll");
    void* addresses[std::size(sockets)]{};
    for (std::size_t at = 0; winsock && at < std::size(sockets); ++at)
        addresses[at] = reinterpret_cast<void*>(GetProcAddress(winsock, sockets[at].name));
    std::vector<std::pair<void**, Hook*>> found;
    EachImport(module, [&](void** slot, const char* name) {
        for (auto& hook : hooks)
            if (name && !std::strcmp(name, hook.name)) found.emplace_back(slot, &hook);
        for (std::size_t at = 0; at < std::size(sockets); ++at)
            if (addresses[at] && *slot == addresses[at]) found.emplace_back(slot, &sockets[at]);
    });
    for (const auto& [slot, hook] : found) *hook->original = *slot;
    for (const auto& hook : hooks)
        if (hook.needed && !*hook.original) return kNoImport;
    joined = shared->skipped;
    for (const auto& [slot, hook] : found)
        if (!Swap(slot, hook->replacement)) return kNoAccess;
    // Studio also has a clock that moves in steps of a timer. Without the
    // switch it reads the one above.
    if (coarse) InterlockedExchange(reinterpret_cast<volatile LONG*>(coarse), 0);
    return kRuns;
}

Status Start(const Parameters& input) {
    if (input.size != sizeof(Parameters) || !input.test[0] || input.test[std::size(input.test) - 1]) return kInvalid;
    window = input.window;
    if (shared) return kRuns;
    HMODULE self = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
        reinterpret_cast<LPCWSTR>(&OnCounter), &self);
    LARGE_INTEGER frequency;
    QueryPerformanceFrequency(&frequency);
    second = frequency.QuadPart;
    std::copy(std::begin(input.test), std::end(input.test), test);
    const HANDLE mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, sizeof(Shared), test);
    shared = mapping ? static_cast<Shared*>(MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(Shared))) : nullptr;
    if (!shared) return kNoMemory;
    const auto status = Install(GetModuleHandleW(nullptr), input.coarse);
    if (status != kRuns) return status;
    shared->processes.fetch_add(1);
    ListenToOthers();
    return kRuns;
}
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumPace(void* input) {
    static std::mutex mutex;
    const std::lock_guard lock(mutex);
    auto& parameters = *static_cast<Parameters*>(input);
    parameters.status = Start(parameters);
    return 0;
}
