#pragma once

#include "renium_layout_windows.h"

#include <cstdlib>
#include <ctime>
#include <wincred.h>

// A starting Studio reads its access token first and takes its renewal lock
// after that. When another Studio renewed in between, it finds the sign-in
// renewed, stays with the old token, is refused and signs the user out of every
// Studio. So Studios take turns from the read until they hold that lock, and
// no turn begins while another Studio renews. The lock itself is only looked at.
namespace renium_sign_in
{
constexpr DWORD kPollMs = 5;
constexpr ULONGLONG kRenewal100ns = 250'000'000;
// Studio renews a token that has less than a minute left.
constexpr time_t kExpiringSeconds = 120;
static decltype(&CredReadW) studioRead = nullptr;
static DWORD mainThread = 0;
static HANDLE turn = nullptr;

// Studio creates its lock only when it first renews.
static bool otherRenews(const std::wstring& lock)
{
    const HANDLE renewal = OpenMutexW(MUTEX_MODIFY_STATE, FALSE, lock.c_str());
    if (!renewal)
        return false;
    struct
    {
        LONG free = 1;
        BOOLEAN own = FALSE, abandoned = FALSE;
    } state;
    static const auto query = reinterpret_cast<LONG(NTAPI*)(HANDLE, int, void*, ULONG, ULONG*)>(
        GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "NtQueryMutant"));
    query(renewal, 0, &state, sizeof(state), nullptr);
    CloseHandle(renewal);
    return state.free < 1 && !state.own;
}

static bool expiring(const std::wstring& credential)
{
    PCREDENTIALW found = nullptr;
    if (!studioRead(credential.c_str(), CRED_TYPE_GENERIC, 0, &found))
        return true;
    const std::string expiry(reinterpret_cast<const char*>(found->CredentialBlob), found->CredentialBlobSize);
    CredFree(found);
    return std::atoll(expiry.c_str()) <= std::time(nullptr) + kExpiringSeconds;
}

static void CALLBACK endTurn(HWND, UINT, UINT_PTR timer, DWORD)
{
    KillTimer(nullptr, timer);
    ReleaseMutex(turn);
}

static void takeTurn(std::wstring credential)
{
    constexpr std::wstring_view kStore = L":RobloxStudioAuth", kToken = L"accessToken";
    const auto host = credential.find(L"://"), key = credential.find(std::wstring(kStore).append(kToken));
    if (host == credential.npos || key == credential.npos)
        return;
    const std::wstring site = credential.substr(host + 3, key - host - 3);
    credential.replace(key + kStore.size(), kToken.size(), L"expiresAtSecSinceEpoch");
    if (!turn)
        turn = CreateMutexW(nullptr, FALSE, (site + L"-ReniumRenewalTurn").c_str());
    const std::wstring lock = site + L"-RefreshingAccessTokenMutex-Studio";
    ULONGLONG start = 0, now = 0;
    QueryUnbiasedInterruptTime(&start);
    do
    {
        if (WaitForSingleObject(turn, kPollMs) != WAIT_TIMEOUT)
        {
            if (!otherRenews(lock))
            {
                // Studio takes its lock before its main loop turns.
                if (!expiring(credential) || !SetTimer(nullptr, 0, 0, endTurn))
                    ReleaseMutex(turn);
                break;
            }
            ReleaseMutex(turn);
            Sleep(kPollMs);
        }
        QueryUnbiasedInterruptTime(&now);
    } while (now - start < kRenewal100ns);
}

static BOOL WINAPI onRead(LPCWSTR credential, DWORD type, DWORD flags, PCREDENTIALW* found)
{
    if (GetCurrentThreadId() == mainThread)
        takeTurn(credential);
    return studioRead(credential, type, flags, found);
}

static void install()
{
    void** slot = renium_layout::importSlot(GetModuleHandleW(nullptr), "CredReadW");
    if (!slot || mainThread)
        return;
    studioRead = reinterpret_cast<decltype(studioRead)>(*slot);
    mainThread = GetCurrentThreadId();
    renium_layout::replaceImport(slot, reinterpret_cast<void*>(onRead));
}
}
