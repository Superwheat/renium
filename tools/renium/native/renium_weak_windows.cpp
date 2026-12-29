// The weak line and processor of a player for Studio on Windows, also in Wine.
// How they go stands in `renium_weak.h`.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <winsock2.h>
#include <windows.h>
#include <ws2tcpip.h>
#include <iphlpapi.h>
#include <winternl.h>
#include <string_view>
#include "renium_weak.h"
#pragma comment(lib, "ws2_32.lib")
#pragma comment(lib, "ntdll.lib")
#pragma comment(lib, "iphlpapi.lib")
extern "C" NTSYSAPI NTSTATUS NTAPI NtGetNextThread(HANDLE process, HANDLE thread, ACCESS_MASK access, ULONG attributes, ULONG flags, PHANDLE next);

namespace {
using namespace renium_weak;

struct Parameters {
    std::uint32_t size, ask, port, status;
    double value;
    std::uint64_t answer[2];
};
static_assert(sizeof(Parameters) == 40);

decltype(&send) realSend = &send;
decltype(&sendto) realSendTo = &sendto;
decltype(&WSASend) realOverlapped = &WSASend;
decltype(&WSASendTo) realOverlappedTo = &WSASendTo;
decltype(&WSASendMsg) realMessage = &WSASendMsg;

auto Copies(const void* data, int size) {
    return [=](std::vector<char>& copy) { copy.assign(static_cast<const char*>(data), static_cast<const char*>(data) + size); };
}
auto Copies(const WSABUF* parts, DWORD count, DWORD* size) {
    return [=](std::vector<char>& copy) {
        for (DWORD at = 0; at < count; ++at) copy.insert(copy.end(), parts[at].buf, parts[at].buf + parts[at].len);
        *size = static_cast<DWORD>(copy.size());
    };
}

// Studio may wait for a packet to be sent, in ways only Windows can end. So
// Windows sends such a one all the same, to where nobody reads it.
const sockaddr_in& Nowhere() {
    static const sockaddr_in nowhere = [] {
        sockaddr_in address{};
        address.sin_family = AF_INET;
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        const SOCKET socket = ::socket(AF_INET, SOCK_DGRAM, 0);
        int size = sizeof(address);
        bind(socket, reinterpret_cast<const sockaddr*>(&address), size);
        getsockname(socket, reinterpret_cast<sockaddr*>(&address), &size);
        return address;
    }();
    return nowhere;
}
int SendNowhere(SOCKET socket, WSABUF* parts, DWORD count, DWORD* sent, DWORD flags, OVERLAPPED* later, LPWSAOVERLAPPED_COMPLETION_ROUTINE done) {
    sockaddr_in6 address{};
    WSAPROTOCOL_INFOW kind{};
    int size = sizeof(kind);
    getsockopt(socket, SOL_SOCKET, SO_PROTOCOL_INFOW, reinterpret_cast<char*>(&kind), &size);
    if (kind.iAddressFamily != AF_INET6)
        return realOverlappedTo(socket, parts, count, sent, flags, reinterpret_cast<const sockaddr*>(&Nowhere()), sizeof(sockaddr_in), later, done);
    address.sin6_family = AF_INET6;
    address.sin6_port = Nowhere().sin_port;
    const unsigned char inside[] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1};
    std::memcpy(&address.sin6_addr, inside, sizeof(inside));
    return realOverlappedTo(socket, parts, count, sent, flags, reinterpret_cast<const sockaddr*>(&address), sizeof(address), later, done);
}

int WSAAPI OnSend(SOCKET socket, const char* data, int size, int flags) {
    return lines.Takes(socket, nullptr, 0, Copies(data, size)) ? size : realSend(socket, data, size, flags);
}

int WSAAPI OnSendTo(SOCKET socket, const char* data, int size, int flags, const sockaddr* to, int length) {
    return lines.Takes(socket, to, length, Copies(data, size)) ? size : realSendTo(socket, data, size, flags, to, length);
}

int WSAAPI OnOverlappedTo(SOCKET socket, WSABUF* parts, DWORD count, DWORD* sent, DWORD flags, const sockaddr* to, int length, OVERLAPPED* later, LPWSAOVERLAPPED_COMPLETION_ROUTINE done) {
    DWORD size = 0;
    if (!lines.Takes(socket, to, length, Copies(parts, count, &size)))
        return realOverlappedTo(socket, parts, count, sent, flags, to, length, later, done);
    if (later) return SendNowhere(socket, parts, count, sent, flags, later, done);
    if (sent) *sent = size;
    return 0;
}

int WSAAPI OnOverlapped(SOCKET socket, WSABUF* parts, DWORD count, DWORD* sent, DWORD flags, OVERLAPPED* later, LPWSAOVERLAPPED_COMPLETION_ROUTINE done) {
    DWORD size = 0;
    if (!lines.Takes(socket, nullptr, 0, Copies(parts, count, &size))) return realOverlapped(socket, parts, count, sent, flags, later, done);
    if (later) return SendNowhere(socket, parts, count, sent, flags, later, done);
    if (sent) *sent = size;
    return 0;
}

int WSAAPI OnMessage(SOCKET socket, WSAMSG* message, DWORD flags, DWORD* sent, OVERLAPPED* later, LPWSAOVERLAPPED_COMPLETION_ROUTINE done) {
    DWORD size = 0;
    if (!lines.Takes(socket, message->name, message->namelen, Copies(message->lpBuffers, message->dwBufferCount, &size)))
        return realMessage(socket, message, flags, sent, later, done);
    if (later) return SendNowhere(socket, message->lpBuffers, message->dwBufferCount, sent, flags, later, done);
    if (sent) *sent = size;
    return 0;
}

struct Hook {
    const char* name;
    WORD ordinal;
    void* replacement;
    void** original;
};
template <typename Function>
Hook Replaces(const char* name, WORD ordinal, Function* replacement, Function** original) {
    return {name, ordinal, reinterpret_cast<void*>(replacement), reinterpret_cast<void**>(original)};
}

// The numbers by which programs know the oldest functions of this library
// never change.
bool Install() {
    static const bool installed = [] {
        const Hook hooks[] = {
            Replaces("send", 19, &OnSend, &realSend),
            Replaces("sendto", 20, &OnSendTo, &realSendTo),
            Replaces("WSASend", 0, &OnOverlapped, &realOverlapped),
            Replaces("WSASendTo", 0, &OnOverlappedTo, &realOverlappedTo),
            Replaces("WSASendMsg", 0, &OnMessage, &realMessage),
        };
        auto* image = reinterpret_cast<BYTE*>(GetModuleHandleW(nullptr));
        const auto* header = reinterpret_cast<const IMAGE_NT_HEADERS*>(image + reinterpret_cast<const IMAGE_DOS_HEADER*>(image)->e_lfanew);
        const auto imports = header->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT].VirtualAddress;
        bool found = false;
        if (!imports) return false;
        for (auto* library = reinterpret_cast<const IMAGE_IMPORT_DESCRIPTOR*>(image + imports); library->Name; ++library) {
            if (!library->OriginalFirstThunk || _stricmp(reinterpret_cast<const char*>(image + library->Name), "ws2_32.dll")) continue;
            auto* slot = reinterpret_cast<void**>(image + library->FirstThunk);
            for (auto* entry = reinterpret_cast<const IMAGE_THUNK_DATA*>(image + library->OriginalFirstThunk); entry->u1.AddressOfData; ++entry, ++slot)
                for (const auto& hook : hooks) {
                    const bool same = IMAGE_SNAP_BY_ORDINAL(entry->u1.Ordinal)
                        ? hook.ordinal && IMAGE_ORDINAL(entry->u1.Ordinal) == hook.ordinal
                        : !std::strcmp(reinterpret_cast<const IMAGE_IMPORT_BY_NAME*>(image + entry->u1.AddressOfData)->Name, hook.name);
                    DWORD access = 0;
                    if (!same || !VirtualProtect(slot, sizeof(*slot), PAGE_READWRITE, &access)) continue;
                    *hook.original = *slot;
                    InterlockedExchangePointer(slot, hook.replacement);
                    VirtualProtect(slot, sizeof(*slot), access, &access);
                    found = true;
                }
        }
        return found;
    }();
    return installed;
}

DWORD self = GetCurrentProcessId();

template <typename Table>
bool Holds(ULONG family, std::uint16_t port) {
    std::vector<char> data;
    ULONG size = 0;
    DWORD result;
    while ((result = GetExtendedUdpTable(data.data(), &size, FALSE, family, UDP_TABLE_OWNER_PID, 0)) == ERROR_INSUFFICIENT_BUFFER) data.resize(size);
    if (result != NO_ERROR || data.empty()) return false;
    const auto& table = *reinterpret_cast<const Table*>(data.data());
    return std::any_of(table.table, table.table + table.dwNumEntries, [&](const auto& one) {
        return one.dwOwningPid == self && ntohs(static_cast<u_short>(one.dwLocalPort)) == port;
    });
}

// One that does nothing is left alone, as each of these would work a moment to
// stop. It shows in its cycles as soon as it works, which Wine knows only
// roughly: there all are stopped.
struct Thread {
    HANDLE handle;
    ULONG64 cycles;
    int busy;
    bool stopped;
    bool Works() {
        static const bool exact = !GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "wine_get_version");
        constexpr ULONG64 kOfStopping = 100'000;
        ULONG64 now = 0;
        if (!exact || !QueryThreadCycleTime(handle, &now)) return true;
        busy = now - cycles > kOfStopping ? 20 : busy - 1;
        cycles = now;
        return busy > 0;
    }
};
Thread threads[2048];
std::size_t threadCount = 0;
}

namespace renium_weak {
bool IsOwn(std::uint16_t port) {
    return Holds<MIB_UDPTABLE_OWNER_PID>(AF_INET, port) || Holds<MIB_UDP6TABLE_OWNER_PID>(AF_INET6, port);
}

void Deliver(const Packet& packet) {
    if (packet.size) realSendTo(packet.socket, packet.data.data(), static_cast<int>(packet.data.size()), 0, reinterpret_cast<const sockaddr*>(&packet.to), packet.size);
    else realSend(packet.socket, packet.data.data(), static_cast<int>(packet.data.size()), 0);
}

void Others::Find() {
    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    while (threadCount) CloseHandle(threads[--threadCount].handle);
    HANDLE last = nullptr, next = nullptr;
    while (threadCount < std::size(threads) && !NtGetNextThread(GetCurrentProcess(), last, THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION, 0, 0, &next)) {
        if (last && (!threadCount || last != threads[threadCount - 1].handle)) CloseHandle(last);
        last = next;
        if (GetThreadId(next) == GetCurrentThreadId()) continue;
        auto& thread = threads[threadCount++] = {next, 0, 3, false};
        QueryThreadCycleTime(next, &thread.cycles);
    }
    if (last && (!threadCount || last != threads[threadCount - 1].handle)) CloseHandle(last);
}

void Others::Stop(std::size_t turn) {
    const auto first = First(turn, threadCount);
    for (std::size_t at = 0; at < threadCount; ++at) {
        auto& thread = threads[(first + at) % threadCount];
        thread.stopped = thread.Works() && SuspendThread(thread.handle) != static_cast<DWORD>(-1);
    }
}
void Others::Go(std::size_t turn) {
    const auto first = First(turn, threadCount);
    for (std::size_t at = 0; at < threadCount; ++at)
        if (const auto& thread = threads[(first + at) % threadCount]; thread.stopped) ResumeThread(thread.handle);
}

void Others::Sleep(double seconds) {
    static const HANDLE timer = [] {
        const HANDLE exact = CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
        return exact ? exact : CreateWaitableTimerW(nullptr, FALSE, nullptr);
    }();
    LARGE_INTEGER due;
    due.QuadPart = -static_cast<LONGLONG>(seconds * 1e7);
    if (seconds > 0 && SetWaitableTimer(timer, &due, 0, nullptr, nullptr, FALSE)) WaitForSingleObject(timer, INFINITE);
}
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumWeak(void* input) {
    auto& parameters = *static_cast<Parameters*>(input);
    HMODULE self = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, reinterpret_cast<LPCWSTR>(&ReniumWeak), &self);
    const bool valid = parameters.size == sizeof(Parameters) && parameters.ask < static_cast<std::uint32_t>(Ask::Count)
        && parameters.port <= 65535 && parameters.value >= 0;
    if (!valid) parameters.status = 2;
    else if (parameters.ask != static_cast<std::uint32_t>(Ask::Slow) && !Install()) parameters.status = 3;
    else {
        Do(static_cast<Ask>(parameters.ask), static_cast<std::uint16_t>(parameters.port), parameters.value, parameters.answer);
        parameters.status = 1;
    }
    return 0;
}
