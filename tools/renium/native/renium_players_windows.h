#pragma once

#include "renium_layout_windows.h"
#include "renium_players.h"

#include <winternl.h>
#pragma comment(lib, "ntdll.lib")
extern "C" NTSYSAPI NTSTATUS NTAPI NtQueryInformationFile(HANDLE, PIO_STATUS_BLOCK, PVOID, ULONG, FILE_INFORMATION_CLASS);

namespace renium_players
{
struct Player
{
    Arguments arguments;
    HANDLE job;
    PROCESS_INFORMATION process;
};

static std::vector<Player> players;
// Windows answers a launch once the new process has loaded all of its program,
// so each player has a thread of its own for it and the server goes on.
static std::vector<HANDLE> launches;
// What stood in the program's place before. With separate saves that gives each
// process of a test its own.
static decltype(&CreateProcessW) create = nullptr;
static decltype(&::socket) realSocket = nullptr;
static void (*realConnect)(void*, const void*, int) = nullptr;
static bool (*realRead)(void*) = nullptr;
static decltype(&CreateFileW) realFile = nullptr;
static int (*realState)(const void*) = nullptr;
static intptr_t (*pipeOf)(const void*) = nullptr;
static HANDLE stages[kLaunched]{};

static std::string narrow(std::wstring_view text)
{
    std::string out(WideCharToMultiByte(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0, nullptr, nullptr), '\0');
    WideCharToMultiByte(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), out.data(), static_cast<int>(out.size()), nullptr, nullptr);
    return out;
}

static std::wstring widen(std::string_view text)
{
    std::wstring out(MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0), L'\0');
    MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), out.data(), static_cast<int>(out.size()));
    return out;
}

static Arguments parse(const wchar_t* text)
{
    int count = 0;
    LPWSTR* found = CommandLineToArgvW(text, &count);
    Arguments arguments;
    for (int at = 0; at < count; ++at)
        arguments.push_back(narrow(found[at]));
    LocalFree(found);
    return arguments;
}

static std::wstring join(const Arguments& arguments)
{
    std::string text;
    for (const auto& argument : arguments)
    {
        text += text.empty() ? "\"" : " \"";
        size_t slashes = 0;
        for (const char letter : argument)
        {
            if (letter == '"')
                text.append(slashes + 1, '\\');
            slashes = letter == '\\' ? slashes + 1 : 0;
            text += letter;
        }
        text.append(slashes, '\\') += '"';
    }
    return widen(text);
}

static std::string stageName(Stage stage, const std::string& server)
{
    return "Local\\renium-player-" + server + "-" + std::to_string(stage);
}

static void reach(Stage stage)
{
    if (stages[stage])
        SetEvent(stages[stage]);
}

static void await(Stage stage)
{
    const HANDLE reached = OpenEventA(SYNCHRONIZE, FALSE, stageName(stage, parent).c_str());
    if (!reached)
        return;
    WaitForSingleObject(reached, INFINITE);
    CloseHandle(reached);
}

static SOCKET WINAPI onOpen(int family, int kind, int protocol)
{
    onSocket(family, kind);
    return realSocket(family, kind, protocol);
}

static void onConnect(void* self, const void* name, int mode)
{
    onMessage(name);
    realConnect(self, name, mode);
}

static bool onCommit(void* self)
{
    const bool whole = realRead(self);
    onRead(whole);
    return whole;
}

// Its job ends it.
static void stop(const Player& player)
{
    CloseHandle(player.job);
    CloseHandle(player.process.hThread);
    CloseHandle(player.process.hProcess);
}

// Whether the process at the other end of a pipe closed it or ended.
static bool ended(HANDLE pipe)
{
    struct
    {
        ULONG kind, configuration, most, now, inbound, readable, outbound, writable, state, end;
    } local{};
    constexpr auto kLocal = static_cast<FILE_INFORMATION_CLASS>(24);
    constexpr ULONG kConnected = 3;
    constexpr auto kDisconnected = static_cast<NTSTATUS>(0xC00000B0);
    IO_STATUS_BLOCK block;
    const NTSTATUS status = NtQueryInformationFile(pipe, &block, &local, sizeof(local), kLocal);
    return status == kDisconnected || (!status && local.state != kConnected);
}

// Before Studio sends a message over the connection it has to that process. It
// keeps one for the number of every process, only writes to it, and so never
// learns that the process ended. A Studio that got the number since, soon under
// Wine, would wait for its message in vain. Without a connection Studio opens one.
static int onState(const void* socket)
{
    constexpr int kUnconnected = 0;
    return ended(reinterpret_cast<HANDLE>(pipeOf(socket))) ? kUnconnected : realState(socket);
}

static HANDLE WINAPI onFileOpen(LPCWSTR path, DWORD access, DWORD share, LPSECURITY_ATTRIBUTES security, DWORD creation, DWORD flags, HANDLE like)
{
    onFile(path);
    return realFile(path, access, share, security, creation, flags, like);
}

static void finishLaunches()
{
    for (const HANDLE launch : std::exchange(launches, {}))
    {
        WaitForSingleObject(launch, INFINITE);
        CloseHandle(launch);
    }
    std::erase_if(players, [](const Player& player) { return !player.process.hProcess; });
}

static int WINAPI onBind(SOCKET socket, const sockaddr* address, int size) { return bindTo(socket, address, size); }

static BOOL WINAPI onCreate(LPCWSTR image, LPWSTR text, LPSECURITY_ATTRIBUTES processSecurity,
    LPSECURITY_ATTRIBUTES threadSecurity, BOOL inherit, DWORD flags, LPVOID environment, LPCWSTR directory,
    LPSTARTUPINFOW startup, LPPROCESS_INFORMATION process)
{
    finishLaunches();
    if (Player player; take(players, text ? parse(text) : Arguments(), player))
    {
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION free{};
        SetInformationJobObject(player.job, JobObjectExtendedLimitInformation, &free, sizeof(free));
        if (WaitForSingleObject(player.process.hProcess, 0) == WAIT_TIMEOUT)
        {
            CloseHandle(player.job);
            *process = player.process;
            return TRUE;
        }
        stop(player);
    }
    return create(image, text, processSecurity, threadSecurity, inherit, flags, environment, directory, startup, process);
}

static DWORD WINAPI begin(void* own)
{
    auto& player = *static_cast<Player*>(own);
    // It ends with a server that ends before it launched its players, also
    // while this one is still being created.
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION bound{};
    bound.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    player.job = CreateJobObjectW(nullptr, nullptr);
    SetInformationJobObject(player.job, JobObjectExtendedLimitInformation, &bound, sizeof(bound));
    SIZE_T size = 0;
    InitializeProcThreadAttributeList(nullptr, 1, 0, &size);
    std::vector<char> room(size);
    STARTUPINFOEXW startup{{sizeof(startup)}, reinterpret_cast<LPPROC_THREAD_ATTRIBUTE_LIST>(room.data())};
    InitializeProcThreadAttributeList(startup.lpAttributeList, 1, 0, &size);
    UpdateProcThreadAttribute(startup.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST, &player.job, sizeof(player.job), nullptr, nullptr);
    std::wstring text = join(player.arguments);
    if (!create(widen(program).c_str(), text.data(), nullptr, nullptr, FALSE, EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW, nullptr, nullptr, &startup.StartupInfo, &player.process))
        CloseHandle(player.job);
    DeleteProcThreadAttributeList(startup.lpAttributeList);
    return 0;
}

static std::filesystem::path folder(const wchar_t* variable)
{
    wchar_t folder[MAX_PATH]{};
    GetEnvironmentVariableW(variable, folder, ARRAYSIZE(folder));
    return folder;
}

static std::filesystem::path file() { return folder(L"LOCALAPPDATA") / L"Renium" / L"test-player.txt"; }

// Studio takes the one in the home of its user, and under Wine the variable for
// it can lead elsewhere.
static std::vector<std::filesystem::path> places()
{
    return {folder(L"LOCALAPPDATA") / L"Roblox", folder(L"USERPROFILE") / L"AppData" / L"Local" / L"Roblox"};
}

static bool allowed(const Arguments& server)
{
    const HANDLE start = OpenEventA(SYNCHRONIZE, FALSE, ("Local\\renium-early-players-" + value(server, "-parentPid")).c_str());
    return start && CloseHandle(start);
}

template <class Function>
static bool hook(const char* name, Function& real, Function replacement)
{
    void** slot = renium_layout::importSlot(GetModuleHandleW(nullptr), name);
    if (!slot)
        return false;
    real = reinterpret_cast<Function>(*slot);
    return renium_layout::replaceImport(slot, reinterpret_cast<void*>(replacement));
}

static void serve(const Arguments& server)
{
    wchar_t text[MAX_PATH]{};
    program = narrow({text, GetModuleFileNameW(nullptr, text, ARRAYSIZE(text))});
    WSADATA sockets{};
    if (!allowed(server) || !recall() || WSAStartup(MAKEWORD(2, 2), &sockets) || !hook("bind", realBind, onBind) || !hook("CreateProcessW", create, onCreate))
        return;
    for (const Stage stage : {kAnswers, kJoins})
        stages[stage] = CreateEventA(nullptr, TRUE, FALSE, stageName(stage, std::to_string(self())).c_str());
    hook("CreateFileW", realFile, onFileOpen);
    for (auto& arguments : early(server))
        players.push_back({std::move(arguments)});
    for (auto& player : players)
        launches.push_back(CreateThread(nullptr, 0, begin, &player, 0, nullptr));
}

static void start()
{
    pipeOf = reinterpret_cast<decltype(pipeOf)>(GetProcAddress(GetModuleHandleW(L"Qt5Network.dll"), "?socketDescriptor@QLocalSocket@@QEBA_JXZ"));
    if (pipeOf)
        hook("?state@QLocalSocket@@QEBA?AW4LocalSocketState@1@XZ", realState, onState);
    const Arguments own = parse(GetCommandLineW());
    const std::string task = value(own, "-task");
    if (!parent.empty() || (task != "StartClient" && task != "StartServer"))
        return;
    parent = value(own, "-parentPid");
    if (hook("socket", realSocket, onOpen)
        && hook("?connectToServer@QLocalSocket@@QEAAXAEBVQString@@V?$QFlags@W4OpenModeFlag@QIODevice@@@@@Z", realConnect, onConnect)
        && hook("?commitTransaction@QDataStream@@QEAA_NXZ", realRead, onCommit)
        && task == "StartServer")
        serve(own);
}
}
