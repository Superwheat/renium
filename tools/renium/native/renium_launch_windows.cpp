#include <Windows.h>
#include <CommCtrl.h>
#include <cstdio>
#include <cwchar>

static DWORD rootPid = 0;
static wchar_t tracePath[32768] = {};
static DWORD launchMonitor = 0;

static volatile LONG userSelectedStudio = 0;
static HWND foregroundHiddenWindow = nullptr;
static bool foregroundReplaced = false;
static ULONGLONG foregroundLostAt = 0;

static thread_local bool localHookInstalled = false;
static HANDLE armedEventHandle = nullptr;

extern "C" __declspec(dllexport) BOOL ReniumConfigureLaunch(DWORD pid)
{
    if (rootPid)
        return rootPid == pid;
    if (!pid)
        return FALSE;
    GetEnvironmentVariableW(L"RENIUM_TRACE_LAUNCH", tracePath, ARRAYSIZE(tracePath));
    wchar_t monitor[16]{};
    if (GetEnvironmentVariableW(L"RENIUM_STUDIO_MONITOR", monitor, ARRAYSIZE(monitor)))
        launchMonitor = wcstoul(monitor, nullptr, 10);
    rootPid = pid;
    return TRUE;
}

static bool belongsToLaunch()
{
    return rootPid && rootPid == GetCurrentProcessId();
}

static bool userActivation(const CBTACTIVATESTRUCT* activation)
{
    if (activation && activation->fMouse)
        return true;
    INPUT_MESSAGE_SOURCE source{};
    return GetCurrentInputMessageSource(&source)
        && source.deviceType != IMDT_UNAVAILABLE
        && source.originId != IMO_UNAVAILABLE;
}

static bool isShellActivationWindow(HWND foreground)
{
    if (!foreground)
        return false;
    wchar_t className[128]{};
    if (!GetClassNameW(foreground, className, ARRAYSIZE(className)))
        return false;
    static constexpr const wchar_t* shellClasses[] = {
        L"Shell_TrayWnd",
        L"Shell_SecondaryTrayWnd",
        L"TaskListThumbnailWnd",
        L"NotifyIconOverflowWindow",
        L"TaskSwitcherWnd",
        L"MultitaskingViewFrame",
        L"XamlExplorerHostIslandWindow",
        L"ForegroundStaging",
    };
    for (const wchar_t* candidate : shellClasses)
    {
        if (_wcsicmp(className, candidate) == 0)
            return true;
    }
    return false;
}

static bool externalActivationRequest()
{
    return (InSendMessageEx(nullptr) & (ISMEX_SEND | ISMEX_NOTIFY)) != 0;
}

static bool holdsForeground()
{
    DWORD foreground = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &foreground);
    return foreground == GetCurrentProcessId();
}

static bool shouldStayInBackground()
{
    HWND foreground = GetForegroundWindow();
    if (isShellActivationWindow(foreground))
        return false;
    DWORD process = 0;
    GetWindowThreadProcessId(foreground, &process);
    return process != GetCurrentProcessId();
}

static void noteForegroundLoss(HWND window, bool replaced)
{
    if (!holdsForeground() || (GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD))
        return;
    foregroundHiddenWindow = replaced ? nullptr : window;
    foregroundReplaced = replaced;
    foregroundLostAt = GetTickCount64();
}

static bool hasPendingForegroundRestore(HWND window)
{
    if (!foregroundLostAt || GetTickCount64() - foregroundLostAt > 15000)
        return false;
    if (window && (GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD))
        return false;
    return foregroundReplaced || window == foregroundHiddenWindow;
}

static bool consumeForegroundRestore(HWND window)
{
    if (!hasPendingForegroundRestore(window))
        return false;
    foregroundHiddenWindow = nullptr;
    foregroundReplaced = false;
    foregroundLostAt = 0;
    return true;
}

static bool shouldBlockBackgroundAction(HWND window, const CBTACTIVATESTRUCT* activation)
{
    return belongsToLaunch()
        && shouldStayInBackground()
        && !userActivation(activation)
        && !externalActivationRequest()
        && !hasPendingForegroundRestore(window);
}

static void constrainBackgroundOrder(HWND& after, UINT& flags)
{
    flags |= SWP_NOACTIVATE;
    if (flags & SWP_NOZORDER)
        return;
    if (userSelectedStudio)
        flags |= SWP_NOZORDER;
    else
        after = HWND_BOTTOM;
}

static void traceActivation(const char* api, bool blocked)
{
    if (!tracePath[0])
        return;
    DWORD foregroundPid = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &foregroundPid);
    char line[256];
    const int length = std::snprintf(
        line,
        sizeof(line),
        "{\"pid\":%lu,\"ms\":%llu,\"api\":\"%s\",\"foregroundPid\":%lu,\"blocked\":%s}\n",
        GetCurrentProcessId(),
        GetTickCount64(),
        api,
        foregroundPid,
        blocked ? "true" : "false");
    HANDLE file = CreateFileW(
        tracePath,
        FILE_APPEND_DATA,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr,
        OPEN_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        nullptr);
    if (file != INVALID_HANDLE_VALUE)
    {
        DWORD written = 0;
        if (length > 0 && length < static_cast<int>(sizeof(line)))
            WriteFile(file, line, static_cast<DWORD>(length), &written, nullptr);
        CloseHandle(file);
    }
}

static void placeOnRequestedMonitor(int& x, int& y, int width, int height)
{
    if (!launchMonitor)
        return;
    struct Selection
    {
        DWORD index = 0;
        RECT bounds{};
        bool found = false;
    } selection;
    EnumDisplayMonitors(
        nullptr,
        nullptr,
        [](HMONITOR monitor, HDC, LPRECT, LPARAM value) -> BOOL {
            auto& selected = *reinterpret_cast<Selection*>(value);
            if (++selected.index != launchMonitor)
                return TRUE;
            MONITORINFO info{sizeof(info)};
            if (GetMonitorInfoW(monitor, &info))
            {
                selected.bounds = info.rcMonitor;
                selected.found = true;
            }
            return FALSE;
        },
        reinterpret_cast<LPARAM>(&selection));
    if (!selection.found)
        return;
    if (x == CW_USEDEFAULT || y == CW_USEDEFAULT)
    {
        x = selection.bounds.left + 32;
        y = selection.bounds.top + 32;
        return;
    }
    POINT point{x + (width > 0 ? width / 2 : 32), y + (height > 0 ? height / 2 : 32)};
    MONITORINFO source{sizeof(source)};
    if (GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &source))
    {
        x += selection.bounds.left - source.rcMonitor.left;
        y += selection.bounds.top - source.rcMonitor.top;
    }
}

static LRESULT CALLBACK launchWindowProc(
    HWND window,
    UINT message,
    WPARAM wparam,
    LPARAM lparam,
    UINT_PTR id,
    DWORD_PTR)
{
    if (message == WM_ACTIVATE && LOWORD(wparam) != WA_INACTIVE)
        InterlockedExchange(&userSelectedStudio, 1);
    else if (message == WM_SHOWWINDOW && wparam == FALSE)
        noteForegroundLoss(window, false);
    else if (message == WM_DESTROY)
        noteForegroundLoss(window, true);
    else if (message == WM_WINDOWPOSCHANGING
        && !(GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD)
        && shouldBlockBackgroundAction(window, nullptr))
    {
        auto* position = reinterpret_cast<WINDOWPOS*>(lparam);
        constrainBackgroundOrder(position->hwndInsertAfter, position->flags);
        if (!(position->flags & SWP_NOMOVE))
            placeOnRequestedMonitor(position->x, position->y, position->cx, position->cy);
    }
    else if (message == WM_NCDESTROY)
        RemoveWindowSubclass(window, launchWindowProc, id);
    return DefSubclassProc(window, message, wparam, lparam);
}

static LRESULT handleCbtEvent(int code, WPARAM wparam, LPARAM lparam)
{
    if (!belongsToLaunch())
        return CallNextHookEx(nullptr, code, wparam, lparam);

    if (code == HCBT_ACTIVATE)
    {
        HWND target = reinterpret_cast<HWND>(wparam);
        const auto* activation = reinterpret_cast<const CBTACTIVATESTRUCT*>(lparam);
        if (consumeForegroundRestore(target))
        {
            traceActivation("HCBT_ACTIVATE", false);
            return 0;
        }
        const bool blocked = shouldBlockBackgroundAction(target, activation);
        traceActivation("HCBT_ACTIVATE", blocked);
        if (blocked)
            return 1;
        return 0;
    }

    if (code == HCBT_SETFOCUS)
    {
        HWND target = reinterpret_cast<HWND>(wparam);
        const bool blocked = shouldBlockBackgroundAction(target, nullptr);
        traceActivation("HCBT_SETFOCUS", blocked);
        if (blocked)
            return 1;
        return 0;
    }

    if (code == HCBT_CREATEWND)
    {
        auto* creation = reinterpret_cast<CBT_CREATEWND*>(lparam);
        if (creation && creation->lpcs && !(creation->lpcs->style & WS_CHILD))
        {
            HWND window = reinterpret_cast<HWND>(wparam);
            HMODULE module = nullptr;
            if (GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                    reinterpret_cast<LPCWSTR>(&launchWindowProc),
                    &module))
            {
                SetWindowSubclass(window, launchWindowProc, 1, 0);
            }
            if (shouldBlockBackgroundAction(window, nullptr))
                creation->hwndInsertAfter = HWND_BOTTOM;
            placeOnRequestedMonitor(
                creation->lpcs->x,
                creation->lpcs->y,
                creation->lpcs->cx,
                creation->lpcs->cy);
        }
    }

    return CallNextHookEx(nullptr, code, wparam, lparam);
}

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumLaunchHook(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    return handleCbtEvent(code, wparam, lparam);
}

static void signalLaunchArmed(DWORD pid)
{
    if (armedEventHandle)
        return;
    wchar_t name[64]{};
    std::swprintf(name, ARRAYSIZE(name), L"Local\\renium-launch-armed-%lu", pid);
    HANDLE event = CreateEventW(nullptr, TRUE, TRUE, name);
    if (event)
    {
        SetEvent(event);
        if (InterlockedCompareExchangePointer(
                reinterpret_cast<PVOID*>(&armedEventHandle),
                event,
                nullptr) != nullptr)
        {
            CloseHandle(event);
        }
    }
}

static BOOL CALLBACK subclassThreadWindow(HWND window, LPARAM)
{
    if (!(GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD))
        SetWindowSubclass(window, launchWindowProc, 1, 0);
    return TRUE;
}

static void armCurrentThread()
{
    if (localHookInstalled)
        return;
    localHookInstalled = true;
    const DWORD pid = GetCurrentProcessId();
    ReniumConfigureLaunch(pid);
    HMODULE self = nullptr;
    if (GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            reinterpret_cast<LPCWSTR>(&ReniumLaunchHook),
            &self))
    {
        SetWindowsHookExW(WH_CBT, ReniumLaunchHook, nullptr, GetCurrentThreadId());
        EnumThreadWindows(GetCurrentThreadId(), subclassThreadWindow, 0);
    }
    signalLaunchArmed(pid);
}

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumBootstrapCbtHook(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    if (!localHookInstalled)
    {
        armCurrentThread();
        return handleCbtEvent(code, wparam, lparam);
    }
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumBootstrapCallWndProc(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    if (code >= 0 && !localHookInstalled)
        armCurrentThread();
    return CallNextHookEx(nullptr, code, wparam, lparam);
}
