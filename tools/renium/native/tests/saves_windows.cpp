#include "../renium_saves_windows.cpp"
#include <algorithm>
#include <atomic>
#include <cstdlib>
#include <thread>

#define CHECK(condition)                                                                  \
    do {                                                                                  \
        if (!(condition)) {                                                               \
            std::fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__, __LINE__, #condition); \
            std::exit(1);                                                                 \
        }                                                                                 \
    } while (0)

namespace {
struct Call {
    int option;
    std::string text;
    std::uintptr_t number;
};
std::vector<Call> calls;

int Record(void*, int option, void* value) {
    const bool text = option >= 10000;
    calls.push_back({option, text && value ? static_cast<const char*>(value) : "", reinterpret_cast<std::uintptr_t>(value)});
    return 0;
}

#if defined(_M_ARM64)
const std::uint32_t kPrologue[] = {0xd503201f, 0xd503201f, 0xd503201f, 0xd503201f};
constexpr int kEntryOffset = 4, kMoved = 8;
#else
const unsigned char kPrologue[] = {0x89, 0x54, 0x24, 0x10, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x4c, 0x89, 0x4c, 0x24, 0x20};
constexpr int kEntryOffset = 4, kMoved = 9;
#endif
const unsigned char kCheck[] = {0x0f, 0x84, 0x04, 0x09, 0x00, 0x00};
const unsigned char kNop[] = {0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00};

std::string Sent(Setopt setopt, const char* url) {
    calls.clear();
    CHECK(setopt(nullptr, kUrl, const_cast<char*>(url)) == 0);
    return calls.back().text;
}

int RecordOther(void* handle, int option, void* value) {
    return Record(handle, option, option == kUrl ? const_cast<char*>("seen by the other") : value);
}

int Twice(void*, int option, void*) { return option * 2; }

void Write(unsigned char* code, const std::vector<unsigned char>& bytes) {
    DWORD previous = 0;
    CHECK(VirtualProtect(code, bytes.size(), PAGE_EXECUTE_READWRITE, &previous));
    std::memcpy(code, bytes.data(), bytes.size());
    CHECK(VirtualProtect(code, bytes.size(), previous, &previous) && FlushInstructionCache(GetCurrentProcess(), code, bytes.size()));
}

bool loaded = false;

bool HasModules(DWORD process) {
    const auto snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, process);
    if (snapshot == INVALID_HANDLE_VALUE) return false;
    MODULEENTRY32W entry{};
    entry.dwSize = sizeof(entry);
    bool found = false;
    for (BOOL more = Module32FirstW(snapshot, &entry); more; more = Module32NextW(snapshot, &entry))
        found |= _wcsicmp(entry.szModule, L"ws2_32.dll") == 0;
    CloseHandle(snapshot);
    return found;
}

std::uint16_t Answer(const char* status, std::string& request, std::thread& thread) {
    const SOCKET listener = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int size = sizeof(address);
    CHECK(bind(listener, reinterpret_cast<sockaddr*>(&address), size) == 0 && listen(listener, 1) == 0);
    CHECK(getsockname(listener, reinterpret_cast<sockaddr*>(&address), &size) == 0);
    thread = std::thread([=, &request] {
        const SOCKET connection = accept(listener, nullptr, nullptr);
        char bytes[512];
        const int read = recv(connection, bytes, sizeof(bytes), 0);
        request.assign(bytes, read > 0 ? read : 0);
        loaded = HasModules(std::strtoul(request.c_str() + request.rfind("/child/") + 7, nullptr, 10));
        send(connection, status, static_cast<int>(std::strlen(status)), 0);
        shutdown(connection, SD_SEND);
        recv(connection, bytes, sizeof(bytes), 0);
        closesocket(connection);
        closesocket(listener);
    });
    return ntohs(address.sin_port);
}

bool Launch(Parameters& input, const char* status, DWORD& exitCode) {
    std::string request;
    std::thread server;
    input.port = Answer(status, request, server);
    ReniumSavesStart(&input);
    wchar_t own[4096];
    GetModuleFileNameW(nullptr, own, 4096);
    std::wstring command = L"\"" + std::wstring(own) + L"\" child";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION created{};
    const bool started = CreateProcessW(nullptr, command.data(), nullptr, nullptr, FALSE, CREATE_NO_WINDOW,
        nullptr, nullptr, &startup, &created);
    const auto error = GetLastError();
    server.join();
    SetLastError(error);
    CHECK(request.starts_with("GET /secret/child/") && loaded);
    if (!started) return false;
    CHECK(request.starts_with("GET /secret/child/" + std::to_string(created.dwProcessId) + " "));
    WaitForSingleObject(created.hProcess, 10'000);
    GetExitCodeProcess(created.hProcess, &exitCode);
    CloseHandle(created.hThread);
    CloseHandle(created.hProcess);
    return true;
}
}

int main(int count, char**) {
    if (count > 1) return 7;
    const auto code = static_cast<unsigned char*>(VirtualAlloc(nullptr, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE));
    std::memcpy(code, kPrologue, sizeof(kPrologue));
    const auto jump = renium_code::Jump(reinterpret_cast<std::uintptr_t>(&Record));
    std::memcpy(code + sizeof(kPrologue), jump.data(), jump.size());
    std::memcpy(code + 256, kCheck, sizeof(kCheck));
    DWORD previous = 0;
    CHECK(VirtualProtect(code, 4096, PAGE_EXECUTE_READ, &previous) && FlushInstructionCache(GetCurrentProcess(), code, 4096));
    const auto setopt = reinterpret_cast<Setopt>(code);

    Parameters input{};
    input.size = sizeof(input);
    input.port = 4321;
    input.setopt = reinterpret_cast<std::uintptr_t>(code);
    input.entry = kEntryOffset;
    input.prefixSize = kMoved;
    std::memcpy(input.prefix, kPrologue, kMoved);
    std::memcpy(input.token, "secret", 7);
    input.patchCount = 1;
    input.patches[0].address = reinterpret_cast<std::uintptr_t>(code + 256);
    input.patches[0].size = sizeof(kCheck);
    std::memcpy(input.patches[0].before, kNop, sizeof(kNop));
    std::memcpy(input.patches[0].after, kNop, sizeof(kNop));
    ReniumSavesStart(&input);
    CHECK(input.status == 0 && input.error[0] && ReniumSavesPort == 0);
    CHECK(std::memcmp(code, kPrologue, sizeof(kPrologue)) == 0);
    std::memcpy(input.patches[0].before, kCheck, sizeof(kCheck));
    ReniumSavesStart(&input);
    CHECK(input.status == 1 && ReniumSavesPort == 4321);
    CHECK(std::memcmp(code + 256, kNop, sizeof(kNop)) == 0);

    CHECK(Sent(setopt, "https://gamepersistence.roblox.com/v2/persistence/5/datastores/objects/object?datastore=A")
        == "http://127.0.0.1:4321/secret/gamepersistence.roblox.com/v2/persistence/5/datastores/objects/object?datastore=A");
    CHECK(calls.size() == 3 && calls[0].option == kNoProxy && calls[0].text == "127.0.0.1");
    CHECK(calls[1].option == kHttpVersion && calls[1].number == 2);
    CHECK(Sent(setopt, "https://apis.roblox.com/ums-service/studio/hash-map/v1/item?name=A").starts_with("http://127.0.0.1:4321/"));
    CHECK(Sent(setopt, "https://apis.roblox.com/datastores/v1/universes/5/standard-datastores").starts_with("http://127.0.0.1:4321/"));
    for (const char* save : {"https://APIS.roblox.com/cloud/v2/universes/5/data%2Dstores/A/entries",
             "https://user@apis.roblox.com:443/ordered-data-stores/v1/x", "https://apis.roblox.com/ums-service/distributed-counter/v1/value",
             "https://apis.roblox.qq.com/memory-store/v1/x", "gamepersistence.roblox.com/v3/anything",
             "https://badges.roblox.com/v1/users/7/badges/50/award-badge"})
        CHECK(Sent(setopt, save).starts_with("http://127.0.0.1:4321/secret/") && calls.back().text.find("/web/") == std::string::npos);
    for (const char* web : {"https://example.com/save?a=b", "http://notroblox.com/", "https://roblox.com.example.com/",
             "https://apis.roproxy.com/datastores/v1/x", "https://localhost@example.com/", "https://127.0.0.1%2F@example.com/",
             "https://127.example.com/", "wss://example.com/socket"})
        CHECK(Sent(setopt, web) == std::string("http://127.0.0.1:4321/secret/web/") + web);
    for (const char* other : {"https://apis.roblox.com/assets/v1/1?next=/datastores", "https://c0.rbxcdn.com/1",
             "https://badges.roblox.com/v1/users/7/badges/50/awarded-date",
             "http://localhost:8080/datastore", "http://127.0.0.1:5/x", "http://[::1]:5/x"})
        CHECK(Sent(setopt, other) == other && calls.size() == 1);

    CHECK(Sent(setopt, "https://gamepersistence.roblox.com/v2/x?datastore=A&reniumreal=secret")
        == "https://gamepersistence.roblox.com/v2/x?datastore=A");
    CHECK(calls.size() == 3 && calls[0].option == kHttpGet && calls[0].number == 1);
    CHECK(calls[1].option == kCustomRequest && calls[1].text == "GET");
    CHECK(Sent(setopt, "https://gamepersistence.roblox.com/v2/x?datastore=A&reniumreal=guess").starts_with("http://127.0.0.1:4321/"));
    CHECK(Sent(setopt, "https://example.com/list?reniumreal=secret") == "https://example.com/list");

    const std::string access = "https://develop.roblox.com/v1/universes/0/configuration";
    const std::string messages = "https://csm.roblox.com/v1/router/?id=&universeId=0";
    CHECK(Sent(setopt, access.c_str()) == access && Sent(setopt, messages.c_str()) == messages);
    std::memcpy(input.closed, "0", 2);
    ReniumSavesStart(&input);
    CHECK(Sent(setopt, access.c_str()) == "http://127.0.0.1:4321/secret/develop.roblox.com/v1/universes/0/configuration");
    CHECK(Sent(setopt, messages.c_str()) == "http://127.0.0.1:4321/secret/csm.roblox.com/v1/router/?id=&universeId=0");
    for (const char* other : {"https://develop.roblox.com/v1/universes/10/configuration", "https://develop.roblox.com/v1/universes/0",
             "https://apis.roblox.com/v1/universes/0/configuration"})
        CHECK(Sent(setopt, other) == other);

    input.port = 4322;
    ReniumSavesStart(&input);
    CHECK(input.status == 1 && Sent(setopt, "https://gamepersistence.roblox.com/v2/x").starts_with("http://127.0.0.1:4322/"));

    void* request = nullptr;
    CHECK(CoCreateInstance(__uuidof(FreeThreadedXMLHTTP60), nullptr, CLSCTX_SERVER, __uuidof(IXMLHTTPRequest2), &request)
        == REGDB_E_CLASSNOTREG);
    CHECK(CoCreateInstance(__uuidof(FreeThreadedXMLHTTP60), nullptr, CLSCTX_SERVER, __uuidof(IUnknown), &request)
        == CO_E_NOTINITIALIZED);

    complete = false;
    ReniumSavesStart(&input);
    CHECK(input.status == 1 && complete && changes.size() == 2 && ReniumSavesPort == 4322);
    CHECK(Sent(setopt, "https://gamepersistence.roblox.com/v2/x").starts_with("http://127.0.0.1:4322/"));

    WSADATA data{};
    CHECK(WSAStartup(MAKEWORD(2, 2), &data) == 0);
    DWORD exitCode = 0;
    CHECK(Launch(input, "HTTP/1.1 200 OK\r\n\r\n", exitCode) && exitCode == 7);
    CHECK(!Launch(input, "HTTP/1.1 500 Error\r\n\r\n", exitCode) && GetLastError() == ERROR_ACCESS_DENIED);

    CHECK(ReniumSavesStop(nullptr) == 1 && ReniumSavesPort == 0 && imports.empty());
    CHECK(std::memcmp(code, kPrologue, sizeof(kPrologue)) == 0 && std::memcmp(code + 256, kCheck, sizeof(kCheck)) == 0);
    CHECK(Sent(setopt, "https://gamepersistence.roblox.com/v2/x") == "https://gamepersistence.roblox.com/v2/x");

    auto other = renium_code::Jump(reinterpret_cast<std::uintptr_t>(&RecordOther));
    Write(code, other);
    ReniumSavesStart(&input);
    CHECK(input.status == 1 && Sent(setopt, "https://gamepersistence.roblox.com/v2/x") == "seen by the other");
    CHECK(calls.size() == 3 && calls[0].option == kNoProxy);
    CHECK(ReniumSavesStop(nullptr) == 1 && std::memcmp(code, other.data(), other.size()) == 0);
    Write(code, std::vector<unsigned char>(sizeof(kPrologue), 0x90));
    input.status = 0;
    ReniumSavesStart(&input);
    CHECK(input.status == 0 && std::string_view(input.error).find("something else") != std::string_view::npos);

    const auto twice = renium_code::Jump(reinterpret_cast<std::uintptr_t>(&Twice));
    std::vector<unsigned char> own(reinterpret_cast<const unsigned char*>(kPrologue), reinterpret_cast<const unsigned char*>(kPrologue + std::size(kPrologue)));
    own.insert(own.end(), twice.begin(), twice.end());
    for (const auto& function : {own, twice}) {
        Write(code, function);
        std::atomic<bool> working = true;
        std::atomic<int> wrong = 0;
        std::vector<std::thread> workers;
        for (int i = 0; i < 16; ++i)
            workers.emplace_back([&, i] {
                while (working) std::thread([&] { wrong += setopt(nullptr, i, nullptr) != i * 2; }).join();
            });
        workers.emplace_back([&] {
            for (int i = 0; working; i = (i + 1) % kUrl) wrong += setopt(nullptr, i, nullptr) != i * 2;
        });
        for (int i = 0; i < 500; ++i) {
            input.status = 0;
            ReniumSavesStart(&input);
            CHECK(input.status == 1 && ReniumSavesStop(nullptr) == 1);
        }
        working = false;
        for (auto& worker : workers) worker.join();
        CHECK(wrong == 0 && std::equal(function.begin(), function.end(), code));
    }
    return 0;
}
