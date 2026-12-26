#pragma once

#include "renium_layout_windows.h"
#include "renium_players.h"

namespace renium_players
{
struct Player
{
    Arguments arguments;
    HANDLE job;
    PROCESS_INFORMATION process;
};

static std::vector<Player> players;
// What stood in the program's place before. With separate saves that gives each
// process of a test its own.
static decltype(&CreateProcessW) create = nullptr;
static decltype(&::socket) realSocket = nullptr;
static void (*realConnect)(void*, const void*, int) = nullptr;
static int (*realLoop)(void*, int) = nullptr;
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

static int onLoop(void* self, int events)
{
    const int result = realLoop(self, events);
    onAnswer();
    return result;
}

static int WINAPI onBind(SOCKET socket, const sockaddr* address, int size) { return bindTo(socket, address, size); }

static BOOL WINAPI onCreate(LPCWSTR image, LPWSTR text, LPSECURITY_ATTRIBUTES processSecurity,
    LPSECURITY_ATTRIBUTES threadSecurity, BOOL inherit, DWORD flags, LPVOID environment, LPCWSTR directory,
    LPSTARTUPINFOW startup, LPPROCESS_INFORMATION process)
{
    const Arguments asked = text ? parse(text) : Arguments();
    if (Player player; take(players, asked, player))
    {
        const bool stands = same(player.arguments, asked);
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION free{};
        if (stands)
            SetInformationJobObject(player.job, JobObjectExtendedLimitInformation, &free, sizeof(free));
        CloseHandle(player.job);
        if (stands && WaitForSingleObject(player.process.hProcess, 0) == WAIT_TIMEOUT)
        {
            *process = player.process;
            return TRUE;
        }
        CloseHandle(player.process.hThread);
        CloseHandle(player.process.hProcess);
    }
    return create(image, text, processSecurity, threadSecurity, inherit, flags, environment, directory, startup, process);
}

static void begin(Arguments arguments)
{
    STARTUPINFOW startup{sizeof(startup)};
    Player player{std::move(arguments)};
    std::wstring text = join(player.arguments);
    if (!create(widen(program).c_str(), text.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &startup, &player.process))
        return;
    // It ends with a server that ends before it launched its players.
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION bound{};
    bound.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    player.job = CreateJobObjectW(nullptr, nullptr);
    SetInformationJobObject(player.job, JobObjectExtendedLimitInformation, &bound, sizeof(bound));
    AssignProcessToJobObject(player.job, player.process.hProcess);
    players.push_back(std::move(player));
}

static std::filesystem::path file()
{
    wchar_t folder[MAX_PATH]{};
    GetEnvironmentVariableW(L"LOCALAPPDATA", folder, ARRAYSIZE(folder));
    return std::filesystem::path(folder) / L"Renium" / L"test-player.txt";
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
    for (const Stage stage : {kArguments, kListens})
        stages[stage] = CreateEventA(nullptr, TRUE, FALSE, stageName(stage, std::to_string(self())).c_str());
    for (auto& player : early(server))
        begin(std::move(player));
}

static void start()
{
    const Arguments own = parse(GetCommandLineW());
    const std::string task = value(own, "-task");
    if (!parent.empty() || (task != "StartClient" && task != "StartServer"))
        return;
    parent = value(own, "-parentPid");
    if (hook("socket", realSocket, onOpen)
        && hook("?connectToServer@QLocalSocket@@QEAAXAEBVQString@@V?$QFlags@W4OpenModeFlag@QIODevice@@@@@Z", realConnect, onConnect)
        && hook("?exec@QEventLoop@@QEAAHV?$QFlags@W4ProcessEventsFlag@QEventLoop@@@@@Z", realLoop, onLoop)
        && task == "StartServer")
        serve(own);
}
}
