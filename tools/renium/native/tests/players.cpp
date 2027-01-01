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
#include <cstdlib>
#include <thread>

using namespace renium_players;

constexpr int kPlayers = 2, kFailed = 100, kSeconds = 60;
#ifdef _WIN32
constexpr const wchar_t *kScript = L"C:\\Studio\\scripts/PlayerScripts\\Loader.lua", *kOther = L"C:\\Studio\\scripts\\Loader.lua";
#else
constexpr const char *kScript = "/Studio/scripts/PlayerScripts/Loader.lua", *kOther = "/Studio/scripts/Loader.lua";
#endif

#ifdef _WIN32
using Process = HANDLE;

static Process run(Arguments arguments, HANDLE* group = nullptr)
{
    arguments.insert(arguments.begin(), parse(GetCommandLineW())[0]);
    std::wstring text = join(arguments);
    STARTUPINFOW startup{sizeof(startup)};
    PROCESS_INFORMATION process{};
    CreateProcessW(nullptr, text.data(), nullptr, nullptr, FALSE, CREATE_SUSPENDED | CREATE_NO_WINDOW, nullptr, nullptr, &startup, &process);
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

// The home of Studio's user can have it where the variable does not lead.
static std::filesystem::path saves(const Arguments& server) { return value(server, "-number").empty() ? "home/AppData/Local/Roblox" : "Roblox"; }

// How many ways for a Studio to end leave its connection standing, or end one
// that stands. They are for writing only, like those of Studio.
static int wrongConnections()
{
    constexpr int kConnected = 3;
    const auto name = L"\\\\.\\pipe\\renium-players-test-" + std::to_wstring(self());
    pipeOf = [](const void* pipe) { return reinterpret_cast<intptr_t>(pipe); };
    realState = [](const void*) { return kConnected; };
    int wrong = 0;
    for (const auto end : {CloseHandle, DisconnectNamedPipe})
    {
        const HANDLE server = CreateNamedPipeW(name.c_str(), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE, 1, 0, 0, 0, nullptr);
        const HANDLE client = CreateFileW(name.c_str(), GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, FILE_FLAG_OVERLAPPED, nullptr);
        wrong += client == INVALID_HANDLE_VALUE || onState(client) != kConnected;
        end(server);
        wrong += onState(client) == kConnected;
        CloseHandle(client);
        if (end != CloseHandle)
            CloseHandle(server);
    }
    return wrong;
}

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

static std::filesystem::path saves(const Arguments&) { return "Documents/Roblox"; }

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

// Answers how many of its players had started before it launched them, and
// adds those that had joined by then, once none of them waits for it any more.
static int plays(const Arguments& server)
{
    begins(server);
    const auto before = players.size();
    // In Studio a library holds the players, and it ends after the threads that
    // still launch them. What this program holds would go before those.
    if (value(server, "-ends") == "early")
        std::_Exit(static_cast<int>(before));
    if (before && !allPassed(server, "opened"))
        return kFailed;
#ifdef _WIN32
    finishLaunches();
#endif
    asks(parent);
    onRead(false);
    takesTo(server, "answers");
    onRead(value(server, "-answers") != "unseen");
    // One without the scripts of its own opens them before it listens.
    onFile(kScript);
    const std::string port = opens(), transport = opens();
    onFile(kOther);
    takesTo(server, "joins");
    if (value(server, "-scripts") != "unseen")
        onFile(kScript);
    int early = 0, joined = 0;
    for (int tries = 0; before && joined < kPlayers && tries < 200; ++tries, std::this_thread::sleep_for(std::chrono::milliseconds(10)))
    {
        joined = 0;
        for (int number = 0; number < kPlayers; ++number)
            joined += std::filesystem::exists(mark(server, ("StudioPlayer_" + std::to_string(number) + "joined").c_str()));
    }
    for (int number = 0; number < kPlayers; ++number)
    {
        const auto left = players;
        Arguments launched{"-task", "StartClient", "-token", value(server, "-token")};
        if (std::find(server.begin(), server.end(), kOfScript) != server.end())
            launched.push_back(kOfScript);
        for (const auto& argument : Arguments{"-port", port, "-rbxTransportPort", transport,
                 "-emulator", "{\"a b\":" + value(server, "-emulated") + "}", "-parentPid", std::to_string(self()), kSession, "server",
                 kInstance, "StudioPlayer_" + std::to_string(number)})
            launched.push_back(argument);
        const auto player = run(launched);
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
    return allPassed(server, "joined") ? early + joined : kFailed;
}

// The place as Studio saves it for the server, with what its players emulate:
// a short value, and a long one, which packing changes. The number of a service
// is another one in every place, and packing changes one of its ids.
static void save(const Arguments& server, const std::filesystem::path& home)
{
    if (value(server, "-place") == "old")
    {
        for (const auto& saved : std::filesystem::recursive_directory_iterator(home))
            if (saved.path().extension() == ".rbxl")
                std::filesystem::last_write_time(saved, std::filesystem::file_time_type::clock::now() - std::chrono::hours(1));
        return;
    }
    const auto folder = home / saves(server);
    const std::string told = value(server, "-told"), emulated = told.empty() ? value(server, "-emulated") : told;
    std::filesystem::create_directories(folder);
    std::ofstream(folder / "server-old.rbxl") << "of somebody else";
    std::ofstream file(folder / ("server" + value(server, "-number") + ".rbxl"), std::ios::binary);
    file << std::string(32, 'h');
    const auto part = [&](const char* kind, std::string text, uint32_t size) {
        const uint32_t sizes[] = {static_cast<uint32_t>(text.size()), size, 0};
        file.write(kind, 4).write(reinterpret_cast<const char*>(sizes), sizeof(sizes)) << text;
    };
    const auto kept = [&](const char* kind, char type, const std::string& name, const std::string& text) {
        const std::string content = std::string{type, 0, 0, 0, static_cast<char>(name.size()), 0, 0, 0} + name + text;
        part(kind, "packed" + content, static_cast<uint32_t>(content.size()));
    };
    kept("INST", 1, "Part", "");
    const char own = static_cast<char>(10 + std::atoi(value(server, "-token").c_str()));
    kept("INST", own, "PlayerEmulatorService", "");
    part("PROP", std::string(5000, 'p'), 9000);
    kept("PROP", 1, "Token", value(server, "-token"));
    kept("PROP", own, "EmulatedCountryCode", emulated.substr(0, 1));
    part("PROP", "packed" + emulated.substr(1), 900);
    part("PROP", std::string("packed") + own + "HistoryId\x1f", 900);
    kept("PROP", own, "Tags", "");
    kept("PROP", own, "UniqueId", "\x1f" + value(server, "-token"));
    kept("PROP", own + 1, "Token", value(server, "-token"));
}

struct Case
{
    const char* name;
    Arguments server;
    bool allowed;
    int early;
};

static const Case cases[] = {
    {"a Studio that reads its answers in another way", {"-token", "0", "-emulated", "10", "-answers", "unseen"}, true, 0},
    {"the first ever", {"-token", "1", "-emulated", "10"}, true, 0},
    {"like the one before", {"-token", "2", "-emulated", "10"}, true, 2},
    {"like the two before", {"-token", "3", "-emulated", "10"}, true, 4},
    {"not while Renium starts a test", {"-token", "4", "-emulated", "10"}, false, 0},
    {"another emulated player", {"-token", "5", "-emulated", "20"}, true, 0},
    {"the same emulated player again", {"-token", "6", "-emulated", "20"}, true, 2},
    {"and once more", {"-token", "7", "-emulated", "20"}, true, 4},
    {"a server that ends before it launches any", {"-token", "8", "-emulated", "20", "-ends", "early"}, true, 2},
    {"another one with a long value", {"-token", "9", "-emulated", "21"}, true, 0},
    {"a change that the place does not tell", {"-token", "10", "-emulated", "22", "-told", "21"}, true, 0},
    {"none early any more", {"-token", "11", "-emulated", "22", "-told", "21"}, true, 0},
    {"the first of an updated Studio", {"-token", "12", "-emulated", "22", "-updated", "now"}, true, 0},
    {"the next of an updated Studio", {"-token", "13", "-emulated", "22"}, true, 2},
    {"a Studio with the scripts in another place", {"-token", "14", "-emulated", "22", "-scripts", "unseen"}, true, 2},
    {"another one while a test of another Studio runs", {"-token", "15", "-emulated", "23", "-number", "12"}, true, 0},
    {"the same while a test of another Studio runs", {"-token", "16", "-emulated", "23", "-number", "12"}, true, 2},
    {"and once more meanwhile", {"-token", "17", "-emulated", "23", "-number", "12"}, true, 4},
    {"a Studio that saves the place elsewhere", {"-token", "18", "-emulated", "23", "-place", "old"}, true, 0},
    {"the next of that Studio", {"-token", "19", "-emulated", "23", "-place", "old"}, true, 2},
    {"and one more of it", {"-token", "20", "-emulated", "23", "-place", "old"}, true, 2},
    {"another emulated player of it", {"-token", "21", "-emulated", "24", "-place", "old"}, true, 0},
    {"the first after that", {"-token", "22", "-emulated", "24", "-number", "12"}, true, 0},
    {"a test that a script started", {"-token", "23", "-emulated", "24", "-number", "12", kOfScript}, true, 2},
    {"another one of a script", {"-token", "24", "-emulated", "24", "-number", "12", kOfScript}, true, 4},
    {"a test that no script started", {"-token", "25", "-emulated", "24", "-number", "12"}, true, 4},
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
        const bool answers = std::filesystem::exists(mark(own, "answers"));
        onRead(true);
        onSocket(AF_INET, SOCK_DGRAM);
        if (!answers || !std::filesystem::exists(mark(own, "joins")))
            return 1;
        passes("joined");
        while (serverRuns(std::atoi(value(own, "-parentPid").c_str()))) {}
        return 0;
    }
    if (value(own, "-task") == "StartServer")
        return plays(own);
    const auto folder = std::filesystem::temp_directory_path() / ("renium-players-test-" + std::to_string(self()));
    int failures = 0;
#ifdef _WIN32
    if (const int wrong = wrongConnections(); (failures += wrong))
        std::fprintf(stderr, "players, connections: %d wrong\n", wrong);
#endif
    for (const Case& test : cases)
    {
#ifdef _WIN32
        SetEnvironmentVariableW(L"LOCALAPPDATA", folder.c_str());
        SetEnvironmentVariableW(L"USERPROFILE", (folder / "home").c_str());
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
        save(server, folder);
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
