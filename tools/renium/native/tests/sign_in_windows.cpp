// Several processes play Studio's sign-in against made-up values in shared
// memory and a server that takes every refresh token once.
#include "../renium_sign_in_windows.h"

#include <cstdio>
#include <initializer_list>
#include <string>
#include <thread>
#include <vector>

static bool holdsForeground() { return false; }

struct Server
{
    std::atomic<DWORD> refresh, access, fresh;
    std::atomic<LONG> valid, renewals, refused;
};
static Server* server = nullptr;
static std::wstring host;

static BOOL WINAPI storedRead(LPCWSTR credential, DWORD, DWORD, PCREDENTIALW* found)
{
    static thread_local CREDENTIALW value;
    value.CredentialBlobSize = std::wcsstr(credential, L"accessToken") ? server->access
        : std::wcsstr(credential, L"oauth2RefreshToken")               ? server->refresh
                                                                       : server->fresh;
    *found = &value;
    return TRUE;
}

static DWORD load(const wchar_t* key)
{
    PCREDENTIALW found = nullptr;
    CredReadW((L"https://" + host + L":RobloxStudioAuth" + key + L"1").c_str(), CRED_TYPE_GENERIC, 0, &found);
    return found->CredentialBlobSize;
}

static bool renew()
{
    if (load(L"expiresAtSecSinceEpoch"))
        return true;
    LONG sent = load(L"oauth2RefreshToken");
    Sleep(200);
    LONG valid = sent;
    if (!server->valid.compare_exchange_strong(valid, sent + 1))
    {
        ++server->refused;
        return false;
    }
    ++server->renewals;
    server->refresh = server->access = sent + 1;
    server->fresh = 1;
    return true;
}

static int studio(bool helped, int delayMs, int pauseMs, int endMs)
{
    if (helped)
        renium_sign_in::install();
    const HANDLE renewal = CreateMutexW(nullptr, FALSE, (host + L"-RefreshingAccessTokenMutex-Studio").c_str());
    Sleep(delayMs);
    DWORD access = load(L"accessToken");
    Sleep(pauseMs);
    bool signedIn = true;
    if (!load(L"expiresAtSecSinceEpoch"))
    {
        for (DWORD turn; (turn = WaitForSingleObject(renewal, 0)) != WAIT_OBJECT_0 && turn != WAIT_ABANDONED;)
            Sleep(5);
        std::thread worker([&] { signedIn = renew(); });
        if (endMs)
        {
            Sleep(endMs);
            TerminateProcess(GetCurrentProcess(), 1);
        }
        worker.join();
        access = load(L"accessToken");
        ReleaseMutex(renewal);
    }
    return signedIn && access == static_cast<DWORD>(server->valid) ? 0 : 1;
}

struct Start
{
    bool helped;
    int delayMs, pauseMs, endMs;
};

struct Case
{
    const char* name;
    std::initializer_list<Start> starts;
    int signedOut, renewals;
};

static const Case cases[] = {
    {"six at once", {{true, 100}, {true, 100}, {true, 100}, {true, 100}, {true, 100}, {true, 100}}, 0, 1},
    {"one after another", {{true, 100}, {true, 180}, {true, 260}, {true, 340}, {true, 420}}, 0, 1},
    {"looks at the expiry after another stored it", {{false, 100}, {true, 200, 300}}, 0, 1},
    {"another ends while it renews", {{false, 100, 0, 150}, {true, 200}}, 1, 1},
};

int wmain(int count, wchar_t** arguments)
{
    host = count > 1 ? arguments[1] : L"sign-in-" + std::to_wstring(GetCurrentProcessId()) + L".test";
    const HANDLE shared = CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, sizeof(Server), (host + L"-server").c_str());
    server = static_cast<Server*>(MapViewOfFile(shared, FILE_MAP_ALL_ACCESS, 0, 0, 0));
    renium_layout::replaceImport(renium_layout::importSlot(GetModuleHandleW(nullptr), "CredReadW"), reinterpret_cast<void*>(storedRead));
    if (count > 1)
        return studio(_wtoi(arguments[2]), _wtoi(arguments[3]), _wtoi(arguments[4]), _wtoi(arguments[5]));

    int failures = 0;
    for (const Case& test : cases)
    {
        server->refresh = server->access = 1;
        server->valid = 1;
        server->fresh = 0;
        server->renewals = server->refused = 0;
        std::vector<HANDLE> children;
        for (const Start& start : test.starts)
        {
            std::wstring command = L"\"" + std::wstring(arguments[0]) + L"\" " + host;
            for (int value : {static_cast<int>(start.helped), start.delayMs, start.pauseMs, start.endMs})
                command += L" " + std::to_wstring(value);
            STARTUPINFOW startup{sizeof(startup)};
            PROCESS_INFORMATION child{};
            CreateProcessW(nullptr, command.data(), nullptr, nullptr, FALSE, 0, nullptr, nullptr, &startup, &child);
            CloseHandle(child.hThread);
            children.push_back(child.hProcess);
        }
        int signedOut = 0;
        for (HANDLE child : children)
        {
            DWORD status = 1;
            WaitForSingleObject(child, INFINITE);
            GetExitCodeProcess(child, &status);
            CloseHandle(child);
            signedOut += status != 0;
        }
        if (signedOut == test.signedOut && server->renewals == test.renewals && !server->refused)
            continue;
        ++failures;
        std::fprintf(stderr, "sign-in, %s: %d signed out, %ld renewals, %ld refused\n",
            test.name, signedOut, server->renewals.load(), server->refused.load());
    }
    return failures;
}
