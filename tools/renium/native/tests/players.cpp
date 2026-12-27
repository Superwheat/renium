// One process plays Studio's test server, which launches its players itself,
// and others the players, with a folder of their own for what is remembered.
#ifdef _WIN32
#include "../renium_players_windows.h"
#else
#include "../renium_players_macos.h"
#include <mach-o/dyld.h>
#endif

#include <chrono>
#include <cstdio>
#include <thread>

using namespace renium_players;

constexpr int kPlayers = 2, kFailed = 100, kSeconds = 60;

#ifdef _WIN32
using Process = HANDLE;

static Process run(Arguments arguments, HANDLE* group = nullptr)
{
    arguments.insert(arguments.begin(), parse(GetCommandLineW())[0]);
    std::wstring text = join(arguments);
    STARTUPINFOW startup{sizeof(startup)};
    PROCESS_INFORMATION process{};
    CreateProcessW(nullptr, text.data(), nullptr, nullptr, FALSE, CREATE_SUSPENDED, nullptr, nullptr, &startup, &process);
    if (group)
        AssignProcessToJobObject(*group = CreateJobObjectW(nullptr, nullptr), process.hProcess);
    ResumeThread(process.hThread);
    return process.hProcess;
}

static bool runs(Process process) { return WaitForSingleObject(process, 0) == WAIT_TIMEOUT; }

static int wait(Process process)
{
    DWORD status = 0;
    WaitForSingleObject(process, kSeconds * 1000);
    GetExitCodeProcess(process, &status);
    return static_cast<int>(status);
}

static bool anyLeft(HANDLE group)
{
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION left{};
    return !QueryInformationJobObject(group, JobObjectBasicAccountingInformation, &left, sizeof(left), nullptr) || left.ActiveProcesses;
}

static void end(HANDLE group) { TerminateJobObject(group, kFailed); }

static bool serverRuns(int server) { return WaitForSingleObject(OpenProcess(SYNCHRONIZE, FALSE, server), 100) == WAIT_TIMEOUT; }

static void begins(const Arguments& own)
{
    WSADATA sockets{};
    WSAStartup(MAKEWORD(2, 2), &sockets);
    parent = value(own, "-parentPid");
    if (value(own, "-task") == "StartServer")
        serve(own);
}
#else
using Process = pid_t;

static std::string ownProgram()
{
    char path[4096];
    uint32_t size = sizeof(path);
    _NSGetExecutablePath(path, &size);
    return path;
}

static Process run(Arguments arguments, pid_t* group = nullptr)
{
    arguments.insert(arguments.begin(), ownProgram());
    std::vector<char*> texts;
    for (auto& argument : arguments)
        texts.push_back(argument.data());
    texts.push_back(nullptr);
    pid_t process = 0;
    if (handOver(&process, texts.data()))
        return process;
    posix_spawnattr_t attributes;
    posix_spawnattr_init(&attributes);
    if (group)
        posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETPGROUP);
    posix_spawn(&process, texts[0], nullptr, &attributes, texts.data(), environ);
    if (group)
        *group = process;
    return process;
}

static bool runs(Process process) { return !waitpid(process, nullptr, WNOHANG); }

static int wait(Process process)
{
    int status = 0;
    waitpid(process, &status, 0);
    return WIFEXITED(status) ? WEXITSTATUS(status) : kFailed;
}

static bool anyLeft(pid_t group) { return !kill(-group, 0); }

static void end(pid_t group) { kill(-group, SIGKILL); }

static bool serverRuns(int server)
{
    std::this_thread::sleep_for(std::chrono::milliseconds(100));
    return getppid() == server;
}

static void begins(const Arguments& own) { start(own, own[0].c_str(), own[0].c_str()); }
#endif

static void asks(const std::string& process)
{
    struct
    {
        int references = 1, size = 0;
        unsigned capacity = 0;
        ptrdiff_t offset = 0;
        char16_t letters[64]{};
    } text;
    text.offset = reinterpret_cast<char*>(text.letters) - reinterpret_cast<char*>(&text);
    for (const char letter : "RBX_STUDIO_NS-" + process)
        text.letters[text.size++] = letter;
    const void* name = &text;
    onMessage(&name);
}

static std::filesystem::path mark(const Arguments& own, const char* stage) { return file().parent_path() / (value(own, "-token") + stage); }

static bool allPassed(const Arguments& server, const std::string& stage)
{
    const auto until = std::chrono::steady_clock::now() + std::chrono::seconds(kSeconds / 2);
    for (int number = 0; number < kPlayers; ++number)
        while (!std::filesystem::exists(mark(server, ("StudioPlayer_" + std::to_string(number) + stage).c_str())))
        {
            if (std::chrono::steady_clock::now() > until)
                return false;
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
    return true;
}

static void takesTo(const Arguments& server, const char* stage)
{
    std::this_thread::sleep_for(std::chrono::milliseconds(300));
    std::filesystem::create_directories(file().parent_path());
    std::ofstream(mark(server, stage)) << stage;
}

static std::string opens()
{
    const Socket opened = socket(AF_INET, SOCK_DGRAM, 0);
    sockaddr_in address{};
    address.sin_family = AF_INET;
    Length size = sizeof(address);
#ifdef _WIN32
    bind(opened, reinterpret_cast<sockaddr*>(&address), size);
#else
    bindTo(opened, reinterpret_cast<sockaddr*>(&address), size);
#endif
    getsockname(opened, reinterpret_cast<sockaddr*>(&address), &size);
    return std::to_string(ntohs(address.sin_port));
}

// Answers how many of its players had started before it launched them, once
// none of them waits for it any more.
static int plays(const Arguments& server)
{
    begins(server);
    const auto before = players.size();
    if (value(server, "-ends") == "early")
        return static_cast<int>(before);
    if (before && !allPassed(server, "opened"))
        return kFailed;
    asks(parent);
    onRead(false);
    onRead(value(server, "-answers") != "unseen");
    takesTo(server, "listens");
    const std::string port = opens(), transport = opens();
    takesTo(server, "launches");
    int early = 0;
    for (int number = 0; number < kPlayers; ++number)
    {
        const auto left = players;
        const auto player = run({"-task", "StartClient", "-token", value(server, "-token"), "-port", port, "-rbxTransportPort", transport,
            "-emulator", "{\"a b\":" + value(server, "-emulated") + "}", "-parentPid", std::to_string(self()), kSession, "server",
            kInstance, "StudioPlayer_" + std::to_string(number)});
        if (!runs(player))
            return kFailed;
        early += std::any_of(left.begin(), left.end(), [&](const Player& started) {
#ifdef _WIN32
            return started.process.dwProcessId == GetProcessId(player);
#else
            return started.process == player;
#endif
        });
        // One that started early with other arguments never joins.
        std::this_thread::sleep_for(std::chrono::milliseconds(100));
        if (!early && !number && std::filesystem::exists(mark(server, "StudioPlayer_1joined")))
            return kFailed;
    }
    return allPassed(server, "joined") ? early : kFailed;
}

struct Case
{
    const char* name;
    Arguments server;
    bool allowed;
    int early;
};

static const Case cases[] = {
    {"a Studio that reads its answers in another way", {"-token", "0", "-emulated", "1", "-answers", "unseen"}, true, 0},
    {"the first ever", {"-token", "1", "-emulated", "1"}, true, 0},
    {"like the one before", {"-token", "2", "-emulated", "1"}, true, 2},
    {"not while Renium starts a test", {"-token", "3", "-emulated", "1"}, false, 0},
    {"another emulated player", {"-token", "4", "-emulated", "2"}, true, 0},
    {"the same emulated player again", {"-token", "5", "-emulated", "2"}, true, 2},
    {"a server that ends before it launches any", {"-token", "6", "-emulated", "2", "-ends", "early"}, true, 2},
    {"one change", {"-token", "7", "-emulated", "3"}, true, 0},
    {"and another at once", {"-token", "8", "-emulated", "4"}, true, 0},
    {"none early any more", {"-token", "9", "-emulated", "4"}, true, 0},
    {"the first of an updated Studio", {"-token", "10", "-emulated", "4", "-updated", "now"}, true, 0},
    {"the next of an updated Studio", {"-token", "11", "-emulated", "4"}, true, 2},
};

int main(int count, char** texts)
{
    const Arguments own(texts, texts + count);
    if (value(own, "-task") == "StartClient")
    {
        const auto passes = [&](const char* stage) { std::ofstream(mark(own, (value(own, kInstance) + stage).c_str())) << stage; };
        begins(own);
        std::filesystem::create_directories(file().parent_path());
        onSocket(AF_INET, SOCK_DGRAM);
        passes("opened");
        asks(parent);
        const bool listened = std::filesystem::exists(mark(own, "listens"));
        onRead(true);
        onSocket(AF_INET, SOCK_DGRAM);
        if (!listened || !std::filesystem::exists(mark(own, "launches")))
            return 1;
        passes("joined");
        while (serverRuns(std::atoi(value(own, "-parentPid").c_str()))) {}
        return 0;
    }
    if (value(own, "-task") == "StartServer")
        return plays(own);
    const auto folder = std::filesystem::temp_directory_path() / ("renium-players-test-" + std::to_string(self()));
    int failures = 0;
    for (const Case& test : cases)
    {
#ifdef _WIN32
        SetEnvironmentVariableW(L"LOCALAPPDATA", folder.c_str());
        const HANDLE allows = test.allowed ? CreateEventA(nullptr, TRUE, FALSE, ("Local\\renium-early-players-" + std::to_string(self())).c_str()) : nullptr;
        HANDLE group = nullptr;
#else
        setenv("HOME", folder.c_str(), 1);
        test.allowed ? setenv("RENIUM_BACKGROUND_LAUNCH", "1", 1) : unsetenv("RENIUM_BACKGROUND_LAUNCH");
        pid_t group = 0;
#endif
        Arguments server{"-task", "StartServer", "-numTestServerPlayersUponStartup", std::to_string(kPlayers), "-parentPid", std::to_string(self()), kSession, "edit"};
        server.insert(server.end(), test.server.begin(), test.server.end());
        if (!value(server, "-updated").empty())
            std::filesystem::last_write_time(texts[0], std::filesystem::file_time_type::clock::now() + std::chrono::minutes(1));
        const int early = wait(run(server, &group));
        bool left = true;
        for (int tries = 0; left && tries < 500; ++tries, std::this_thread::sleep_for(std::chrono::milliseconds(10)))
            left = anyLeft(group);
        if (left)
            end(group);
#ifdef _WIN32
        if (allows)
            CloseHandle(allows);
#endif
        if (early == test.early && !left)
            continue;
        ++failures;
        std::fprintf(stderr, "players, %s: %d early%s\n", test.name, early, left ? ", some left" : "");
    }
    std::error_code error;
    std::filesystem::remove_all(folder, error);
    return failures;
}
