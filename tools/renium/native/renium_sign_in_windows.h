#pragma once

#include "renium_layout_windows.h"

#include <wincred.h>

// A starting Studio reads its access token before it reads whether that token
// has expired. When another Studio renews the sign-in in between, it comes up
// with the old token, so it waits here until the renewal is stored.
namespace renium_sign_in
{
constexpr DWORD kRenewalMs = 25000;
static decltype(&CredReadW) studioRead = nullptr;
static DWORD mainThread = 0;

static void waitForRenewal(std::wstring_view credential)
{
    const auto host = credential.find(L"://"), key = credential.find(L":RobloxStudioAuthaccessToken");
    if (host == credential.npos || key == credential.npos)
        return;
    const std::wstring name(credential.substr(host + 3, key - host - 3));
    const HANDLE renewal = OpenMutexW(
        SYNCHRONIZE | MUTEX_MODIFY_STATE, FALSE, (name + L"-RefreshingAccessTokenMutex-Studio").c_str());
    if (!renewal)
        return;
    const DWORD turn = WaitForSingleObject(renewal, kRenewalMs);
    if (turn == WAIT_OBJECT_0 || turn == WAIT_ABANDONED)
        ReleaseMutex(renewal);
    CloseHandle(renewal);
}

// The main thread takes the lock for the thread that renews, which must not wait.
static BOOL WINAPI onRead(LPCWSTR credential, DWORD type, DWORD flags, PCREDENTIALW* found)
{
    if (GetCurrentThreadId() == mainThread)
        waitForRenewal(credential);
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
