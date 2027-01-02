#include <Windows.h>
#include <CommCtrl.h>
#include <cstdint>
#include <cstdio>
#include <cwchar>

#include "renium_game_mouse_qt.h"
#include "renium_layout_windows.h"
#include "renium_mesh_wait_windows.h"
#include "renium_panels_windows.h"
#include "renium_players_windows.h"
#include "renium_settings_wait.h"
#include "renium_test_copy.h"
#include "renium_player_input.h"
#include "renium_shader_cache_windows.h"
#include "renium_sign_in_windows.h"

static DWORD rootPid = 0;
static wchar_t tracePath[32768] = {};
static DWORD launchMonitor = 0;
static bool restoreEditLayout = false;

static volatile LONG userSelectedStudio = 0;
static HWND foregroundHiddenWindow = nullptr;
static bool foregroundReplaced = false;
static ULONGLONG foregroundLostAt = 0;
static ULONGLONG userActivationUntil = 0;
static ULONGLONG shellSelectionArmedAt = 0;
static ULONGLONG shellSelectionUntil = 0;
static ULONGLONG lastBackgroundShowAt = 0;

static thread_local bool localHookInstalled = false;
static thread_local unsigned userSysCommandDepth = 0;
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

static bool isTaskbarOrTrayWindow(HWND window)
{
    if (!window)
        return false;
    wchar_t className[128]{};
    if (!GetClassNameW(window, className, ARRAYSIZE(className)))
        return false;
    if (_wcsnicmp(className, L"XamlExplorerHostIslandWindow", 28) == 0)
        return true;
    static constexpr const wchar_t* taskbarClasses[] = {
        L"Shell_TrayWnd",
        L"Shell_SecondaryTrayWnd",
        L"TaskListThumbnailWnd",
        L"NotifyIconOverflowWindow",
        L"TopLevelWindowForOverflowXamlIsland",
    };
    for (const wchar_t* candidate : taskbarClasses)
    {
        if (_wcsicmp(className, candidate) == 0)
            return true;
    }
    return false;
}

static bool isTaskSwitcherWindow(HWND window)
{
    if (!window)
        return false;
    wchar_t className[128]{};
    if (!GetClassNameW(window, className, ARRAYSIZE(className)))
        return false;
    static constexpr const wchar_t* switcherClasses[] = {
        L"TaskSwitcherWnd",
        L"MultitaskingViewFrame",
        L"ForegroundStaging",
    };
    for (const wchar_t* candidate : switcherClasses)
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

static void noteShellSelection(ULONGLONG durationMs)
{
    const ULONGLONG now = GetTickCount64();
    shellSelectionArmedAt = now;
    shellSelectionUntil = now + durationMs;
}

static bool hasRecentShellSelection()
{
    if (!shellSelectionUntil)
        return false;
    if (GetTickCount64() > shellSelectionUntil)
    {
        shellSelectionArmedAt = 0;
        shellSelectionUntil = 0;
        return false;
    }
    return shellSelectionArmedAt > lastBackgroundShowAt;
}

static bool isClickingTaskbarOrTray()
{
    if ((GetAsyncKeyState(VK_LBUTTON) & 0x8000) == 0)
        return false;
    POINT cursor{};
    if (!GetCursorPos(&cursor))
        return false;
    HWND under = WindowFromPoint(cursor);
    if (!under)
        return false;
    HWND root = GetAncestor(under, GA_ROOT);
    return isTaskbarOrTrayWindow(root ? root : under);
}

static bool isShellShortcutHeld()
{
    if (((GetAsyncKeyState(VK_LWIN) | GetAsyncKeyState(VK_RWIN)) & 0x8000) == 0)
        return false;
    for (int key = '0'; key <= '9'; ++key)
    {
        if ((GetAsyncKeyState(key) & 0x8000) != 0)
            return true;
    }
    return false;
}

static bool isUserShellSelection()
{
    return hasRecentShellSelection()
        || isClickingTaskbarOrTray()
        || isShellShortcutHeld();
}

static void noteUserActivation()
{
    userActivationUntil = GetTickCount64() + 500;
}

static void clearUserActivation()
{
    userActivationUntil = 0;
    shellSelectionArmedAt = 0;
    shellSelectionUntil = 0;
}

static void CALLBACK launchWinEventProc(
    HWINEVENTHOOK,
    DWORD event,
    HWND hwnd,
    LONG,
    LONG,
    DWORD,
    DWORD)
{
    if (!belongsToLaunch())
        return;
    if (event == EVENT_SYSTEM_SWITCHEND)
    {
        noteShellSelection(250);
        return;
    }
    if (event == EVENT_SYSTEM_CAPTUREEND)
    {
        if (isTaskbarOrTrayWindow(hwnd))
            noteShellSelection(350);
        return;
    }
    if (event == EVENT_SYSTEM_FOREGROUND)
    {
        if (isTaskbarOrTrayWindow(hwnd))
        {
            noteShellSelection(350);
            return;
        }
        if (isTaskSwitcherWindow(hwnd))
            return;
        DWORD process = 0;
        GetWindowThreadProcessId(hwnd, &process);
        if (process != GetCurrentProcessId())
            clearUserActivation();
    }
}

static bool hasPendingUserActivation()
{
    if (!userActivationUntil)
        return false;
    if (GetTickCount64() > userActivationUntil)
    {
        userActivationUntil = 0;
        return false;
    }
    return true;
}

static bool holdsForeground()
{
    DWORD foreground = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &foreground);
    return foreground == GetCurrentProcessId();
}

static bool shouldStayInBackground()
{
    DWORD process = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &process);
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

static bool canBeExternallySelected(HWND window)
{
    return window && IsWindowVisible(window);
}

static LRESULT CALLBACK launchWindowProc(HWND, UINT, WPARAM, LPARAM, UINT_PTR, DWORD_PTR);

static bool isApplicationFrame(HWND window)
{
    const LONG_PTR style = GetWindowLongPtrW(window, GWL_STYLE);
    constexpr LONG_PTR frame = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    return (style & frame) == frame
        && !(style & (WS_CHILD | WS_POPUP))
        && !(GetWindowLongPtrW(window, GWL_EXSTYLE) & (WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE))
        && !GetWindow(window, GW_OWNER);
}

// Explorer's activation can reach WH_CBT before SWITCHEND / CAPTUREEND
// (or without either event). The old queue has already lost foreground,
// so GetForegroundWindow can be null until we accept this activation.
// Only allow that handoff for a visible, independent application frame.
// Creating, showing and raising background windows remain guarded.
static bool isFrameHandoff(HWND window)
{
    const HWND foreground = GetForegroundWindow();
    if (foreground && !isTaskSwitcherWindow(foreground) && !isTaskbarOrTrayWindow(foreground))
        return false;
    DWORD_PTR shown = 0;
    return GetWindowSubclass(window, launchWindowProc, 1, &shown) && shown && isApplicationFrame(window);
}

static bool savedMaximized()
{
    // Qt saveGeometry, either raw or wrapped in a UTF-16 @ByteArray(...).
    wchar_t data[128]{};
    DWORD size = sizeof(data);
    if (RegGetValueW(HKEY_CURRENT_USER, L"Software\\Roblox\\RobloxStudio\\LayoutSettings",
            L"window_geometry_ribbon", RRF_RT_REG_BINARY, nullptr, data, &size) != ERROR_SUCCESS)
        return false;
    const auto maximized = [](const auto* bytes, size_t count) {
        return count > 44 && bytes[0] == 1 && bytes[1] == 0xD9 && bytes[2] == 0xD0
            && bytes[3] == 0xCB && (bytes[44] & 2);
    };
    if (std::wcsncmp(data, L"@ByteArray(", 11) == 0)
        return maximized(data + 11, size / sizeof(wchar_t) - 11);
    return maximized(reinterpret_cast<const BYTE*>(data), size);
}

// ShowWindow cannot maximize a window without activating it.
static void maximize(HWND window)
{
    MONITORINFO info{sizeof(info)};
    WINDOWPLACEMENT placement{sizeof(placement)};
    if ((GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD) || IsZoomed(window)
        || !GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &info))
        return;
    // Windows keeps the size to restore from here on.
    GetWindowPlacement(window, &placement);
    // Include the invisible resize border.
    RECT work = info.rcWork;
    const UINT dpi = GetDpiForWindow(window);
    const int padding = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
    InflateRect(&work, GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + padding,
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + padding);
    SetWindowLongPtrW(window, GWL_STYLE, GetWindowLongPtrW(window, GWL_STYLE) | WS_MAXIMIZE);
    SetWindowPos(window, nullptr, work.left, work.top, work.right - work.left, work.bottom - work.top,
        SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER);
}

static void restoreMaximized(HWND window)
{
    if (!IsIconic(window) && (renium_layout::fillsWorkArea(window) || (!userSelectedStudio && savedMaximized())))
        maximize(window);
}

static const char* allowedBecause(HWND window, const CBTACTIVATESTRUCT* activation)
{
    if (!belongsToLaunch())
        return "not launched by Renium";
    if (userSysCommandDepth)
        return "window command";
    if (hasPendingUserActivation())
        return "just activated";
    if (!shouldStayInBackground())
        return "in the foreground";
    if (userActivation(activation))
        return "user input";
    if (hasPendingForegroundRestore(window))
        return "follows a window that had the foreground";
    if (!canBeExternallySelected(window))
        return nullptr;
    if (isUserShellSelection())
        return "taskbar";
    if (externalActivationRequest())
        return "asked by another process";
    if (activation && isFrameHandoff(window))
        return "handoff";
    return nullptr;
}

static bool shouldBlockBackgroundAction(HWND window, const CBTACTIVATESTRUCT* activation)
{
    return !allowedBecause(window, activation);
}

static void constrainBackgroundOrder(HWND& after, UINT& flags, bool forceBottom)
{
    flags |= SWP_NOACTIVATE;
    if (forceBottom)
    {
        flags &= ~SWP_NOZORDER;
        after = HWND_BOTTOM;
        return;
    }
    if (flags & SWP_NOZORDER)
        return;
    if (userSelectedStudio)
        flags |= SWP_NOZORDER;
    else
        after = HWND_BOTTOM;
}

static void traceActivation(const char* api, HWND window, const char* allowed)
{
    if (!tracePath[0])
        return;
    DWORD foregroundPid = 0;
    GetWindowThreadProcessId(GetForegroundWindow(), &foregroundPid);
    char title[64]{};
    GetWindowTextA(window, title, ARRAYSIZE(title));
    for (char& letter : title)
        if (letter == '\\' || letter == '"')
            letter = '/';
    char line[512];
    const int length = std::snprintf(
        line,
        sizeof(line),
        "{\"pid\":%lu,\"ms\":%llu,\"api\":\"%s\",\"foregroundPid\":%lu,\"window\":\"%s\",\"style\":\"%llx\",\"allowed\":\"%s\"}\n",
        GetCurrentProcessId(),
        GetTickCount64(),
        api,
        foregroundPid,
        title,
        static_cast<unsigned long long>(GetWindowLongPtrW(window, GWL_STYLE)),
        allowed ? allowed : "");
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
    if (message == WM_ACTIVATEAPP)
    {
        if (wparam == FALSE)
            clearUserActivation();
        else
            InterlockedExchange(&userSelectedStudio, 1);
    }
    else if (message == WM_ACTIVATE && LOWORD(wparam) != WA_INACTIVE)
        InterlockedExchange(&userSelectedStudio, 1);
    else if (message == WM_SYSCOMMAND && IsWindowVisible(window))
    {
        const UINT command = static_cast<UINT>(wparam & 0xFFF0);
        if (command == SC_RESTORE || command == SC_MAXIMIZE
            || command == SC_NEXTWINDOW || command == SC_PREVWINDOW)
        {
            ++userSysCommandDepth;
            noteUserActivation();
            const LRESULT result = DefSubclassProc(window, message, wparam, lparam);
            --userSysCommandDepth;
            return result;
        }
    }
    else if (message == WM_SHOWWINDOW && wparam == FALSE)
        noteForegroundLoss(window, false);
    else if (message == WM_DESTROY)
        noteForegroundLoss(window, true);
    else if (message == WM_WINDOWPOSCHANGED && lparam)
    {
        // ShowWindow can request activation after WS_VISIBLE is set but
        // before this notification. Track completed shows per HWND.
        const auto flags = reinterpret_cast<const WINDOWPOS*>(lparam)->flags;
        if (flags & (SWP_SHOWWINDOW | SWP_HIDEWINDOW))
            SetWindowSubclass(window, launchWindowProc, id, IsWindowVisible(window));
    }
    // Studio applies the saved layout after showing its startup window.
    else if (restoreEditLayout && message == WM_SETTEXT && lparam
        && std::wcsstr(reinterpret_cast<LPCWSTR>(lparam), L" - Roblox Studio")
        && isApplicationFrame(window))
    {
        restoreEditLayout = false;
        const LRESULT result = DefSubclassProc(window, message, wparam, lparam);
        if (IsWindowVisible(window))
            restoreMaximized(window);
        return result;
    }
    else if (message == WM_WINDOWPOSCHANGING
        && !(GetWindowLongPtrW(window, GWL_STYLE) & WS_CHILD))
    {
        auto* position = reinterpret_cast<WINDOWPOS*>(lparam);
        const bool initialShow = position
            && (position->flags & SWP_SHOWWINDOW)
            && !IsWindowVisible(window);
        if (initialShow && shouldStayInBackground())
            lastBackgroundShowAt = GetTickCount64();
        if (position && shouldBlockBackgroundAction(window, nullptr))
        {
            const bool isTopmost =
                (GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOPMOST) != 0
                || position->hwndInsertAfter == HWND_TOPMOST;
            const bool keepBottom =
                isTopmost || (!userSelectedStudio && !(position->flags & SWP_HIDEWINDOW));
            constrainBackgroundOrder(
                position->hwndInsertAfter,
                position->flags,
                keepBottom);
            if (!(position->flags & SWP_NOMOVE))
                placeOnRequestedMonitor(position->x, position->y, position->cx, position->cy);
        }
    }
    else if (message == WM_NCDESTROY)
        RemoveWindowSubclass(window, launchWindowProc, id);
    return DefSubclassProc(window, message, wparam, lparam);
}

static bool pinModule()
{
    HMODULE module = nullptr;
    return GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
        reinterpret_cast<LPCWSTR>(&launchWindowProc),
        &module);
}

static bool mayTakeFocus(const char* api, HWND window)
{
    const bool allowed = !belongsToLaunch() || !shouldStayInBackground()
        || hasPendingUserActivation() || hasPendingForegroundRestore(window);
    traceActivation(api, window, allowed ? "selected" : nullptr);
    return allowed;
}

static UINT backgroundCommand(UINT command)
{
    switch (command)
    {
    case SW_SHOWNORMAL:
    case SW_RESTORE:
        return SW_SHOWNOACTIVATE;
    case SW_SHOW:
    case SW_SHOWDEFAULT:
    case SW_SHOWMAXIMIZED:
        return SW_SHOWNA;
    case SW_SHOWMINIMIZED:
    case SW_MINIMIZE:
        return SW_SHOWMINNOACTIVE;
    default:
        return command;
    }
}

namespace renium_game_mouse
{
// Stands while Renium runs a test in this process, and is set once somebody has
// clicked into its game.
static HANDLE openTest(DWORD access)
{
    wchar_t name[64]{};
    std::swprintf(name, ARRAYSIZE(name), L"Local\\renium-test-%lu", GetCurrentProcessId());
    return OpenEventW(access, FALSE, name);
}

static bool connected = false;

static bool isWithheld()
{
    const HANDLE test = connected ? openTest(SYNCHRONIZE) : nullptr;
    if (!test)
        return false;
    const bool clicked = WaitForSingleObject(test, 0) == WAIT_OBJECT_0;
    CloseHandle(test);
    return !clicked;
}

static void give()
{
    if (const HANDLE test = openTest(EVENT_MODIFY_STATE))
    {
        SetEvent(test);
        CloseHandle(test);
    }
}

static double seconds() { return GetTickCount64() / 1000.0; }

// The helper reads this event when a test ends.
static void tell(bool plays)
{
    static const HANDLE told = [] {
        wchar_t name[64]{};
        std::swprintf(name, ARRAYSIZE(name), L"Local\\renium-plays-%lu", GetCurrentProcessId());
        return CreateEventW(nullptr, TRUE, FALSE, name);
    }();
    plays ? SetEvent(told) : ResetEvent(told);
}

// A call for the mouse that was not passed on.
static std::atomic<bool> asked{false};

static LRESULT CALLBACK watchClicks(int code, WPARAM removed, LPARAM parameter)
{
    const auto& message = *reinterpret_cast<const MSG*>(parameter);
    if (code == HC_ACTION && asked.exchange(false))
        attempt(onAsk);
    if (code == HC_ACTION && removed == PM_REMOVE)
        switch (message.message)
        {
        case WM_KEYDOWN:
            attempt(onKey);
            break;
        case WM_LBUTTONDOWN:
        case WM_LBUTTONDBLCLK:
        case WM_RBUTTONDOWN:
        case WM_RBUTTONDBLCLK:
        case WM_MBUTTONDOWN:
        case WM_MBUTTONDBLCLK:
        case WM_POINTERDOWN:
            attempt([&] { onPress(seconds() - (GetTickCount() - message.time) / 1000.0); });
        }
    return CallNextHookEx(nullptr, code, removed, parameter);
}

static bool install()
{
    return connected = connected || (connect() && SetWindowsHookExW(WH_GETMESSAGE, watchClicks, nullptr, GetCurrentThreadId()));
}
}

// The calls by which a module of Studio takes the user's focus or mouse.
// WH_CBT can refuse an activation only after Windows has taken the focus from
// the user's window, and lets Studio's next one pass as an Explorer handoff,
// so a Studio in the background must never ask. A user's click activates its
// window without these calls.
template <int importer>
struct OwnCalls
{
    static inline bool guarded;
    static inline decltype(&ShowWindow) show;
    static inline decltype(&SetWindowPlacement) place;
    static inline decltype(&SetWindowPos) move;
    static inline decltype(&SetForegroundWindow) raise;
    static inline decltype(&SetFocus) focus;
    static inline decltype(&ClipCursor) hold;
    static inline decltype(&SetCursorPos) point;
    static inline decltype(&SetCursor) draw;

    static BOOL WINAPI onShow(HWND window, int command)
    {
        if (mayTakeFocus("ShowWindow", window))
            return show(window, command);
        const BOOL shown = show(window, backgroundCommand(command));
        if (command == SW_SHOWMAXIMIZED)
            maximize(window);
        return shown;
    }

    static BOOL WINAPI onPlace(HWND window, const WINDOWPLACEMENT* placement)
    {
        if (!placement || mayTakeFocus("SetWindowPlacement", window))
            return place(window, placement);
        WINDOWPLACEMENT quiet = *placement;
        quiet.showCmd = backgroundCommand(placement->showCmd);
        const BOOL placed = place(window, &quiet);
        if (placed && placement->showCmd == SW_SHOWMAXIMIZED)
            maximize(window);
        return placed;
    }

    static BOOL WINAPI onMove(HWND window, HWND after, int x, int y, int width, int height, UINT flags)
    {
        if (!(flags & SWP_NOACTIVATE) && !mayTakeFocus("SetWindowPos", window))
            flags |= SWP_NOACTIVATE;
        return move(window, after, x, y, width, height, flags);
    }

    static BOOL WINAPI onRaise(HWND window)
    {
        return mayTakeFocus("SetForegroundWindow", window) && raise(window);
    }

    // A game asks for the mouse once, when its view has the focus. No view
    // gets that in the background, in a Studio the user opened neither, so
    // each asks anew when the user comes to it.
    static HWND WINAPI onFocus(HWND window)
    {
        const bool allowed = belongsToLaunch() ? mayTakeFocus("SetFocus", window) : holdsForeground();
        return allowed ? focus(window) : nullptr;
    }

    static bool isAskedInVain()
    {
        const bool withheld = renium_game_mouse::isWithheld();
        if (withheld)
            renium_game_mouse::asked = true;
        return withheld;
    }

    static BOOL WINAPI onHold(const RECT* area)
    {
        return !holdsForeground() || (area && isAskedInVain()) || hold(area);
    }

    static BOOL WINAPI onPoint(int x, int y)
    {
        return !holdsForeground() || isAskedInVain() || point(x, y);
    }

    // A running game hides the pointer over its view.
    static HCURSOR WINAPI onDraw(HCURSOR cursor)
    {
        return draw(holdsForeground() ? cursor : LoadCursorW(nullptr, IDC_ARROW));
    }

    template <class Call>
    static void guard(HMODULE module, const char* name, Call& original, Call guarded)
    {
        void** slot = renium_layout::importSlot(module, name);
        if (!slot)
            return;
        original = reinterpret_cast<Call>(*slot);
        renium_layout::replaceImport(slot, reinterpret_cast<void*>(guarded));
    }

    static void guard(const wchar_t* name)
    {
        const HMODULE module = guarded ? nullptr : GetModuleHandleW(name);
        if (!module)
            return;
        guarded = true;
        guard(module, "ShowWindow", show, onShow);
        guard(module, "SetWindowPlacement", place, onPlace);
        guard(module, "SetWindowPos", move, onMove);
        guard(module, "SetForegroundWindow", raise, onRaise);
        guard(module, "SetFocus", focus, onFocus);
        guard(module, "ClipCursor", hold, onHold);
        guard(module, "SetCursorPos", point, onPoint);
        guard(module, "SetCursor", draw, onDraw);
    }
};

static void guardOwnCalls()
{
    OwnCalls<0>::guard(nullptr);
    OwnCalls<1>::guard(L"qwindows.dll");
    OwnCalls<2>::guard(L"QtitanBase.dll");
}

// Studios count each other under one lock. When one ends while it holds that,
// Windows gives the lock to the next that waits and calls it abandoned. Studio
// takes this for a failure and never releases it, and each other Studio then
// stops for five seconds whenever it counts.
static decltype(&WaitForSingleObject) studioWait = nullptr;

static DWORD WINAPI onWait(HANDLE object, DWORD ms)
{
    const DWORD result = studioWait(object, ms);
    return result == WAIT_ABANDONED ? WAIT_OBJECT_0 : result;
}

static void keepLockUsable()
{
    void** slot = studioWait ? nullptr : renium_layout::importSlot(GetModuleHandleW(nullptr), "WaitForSingleObject");
    if (!slot)
        return;
    studioWait = reinterpret_cast<decltype(studioWait)>(*slot);
    renium_layout::replaceImport(slot, reinterpret_cast<void*>(onWait));
    // This thread may have taken it that way before.
    if (const HANDLE lock = OpenMutexW(SYNCHRONIZE, FALSE, L"RobloxStudio_iTgnDTHa8PDKRrymt"))
    {
        while (ReleaseMutex(lock)) {}
        CloseHandle(lock);
    }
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
            traceActivation("HCBT_ACTIVATE", target, "restores the foreground");
            return 0;
        }
        const char* allowed = allowedBecause(target, activation);
        if (allowed && shouldStayInBackground())
        {
            InterlockedExchange(&userSelectedStudio, 1);
            noteUserActivation();
        }
        traceActivation("HCBT_ACTIVATE", target, allowed);
        return allowed ? 0 : 1;
    }

    if (code == HCBT_SETFOCUS)
    {
        HWND target = reinterpret_cast<HWND>(wparam);
        const char* allowed = allowedBecause(target, nullptr);
        traceActivation("HCBT_SETFOCUS", target, allowed);
        return allowed ? 0 : 1;
    }

    if (code == HCBT_CREATEWND)
    {
        guardOwnCalls();
        auto* creation = reinterpret_cast<CBT_CREATEWND*>(lparam);
        if (creation && creation->lpcs && !(creation->lpcs->style & WS_CHILD))
        {
            HWND window = reinterpret_cast<HWND>(wparam);
            if (pinModule())
            {
                SetWindowSubclass(window, launchWindowProc, 1, 0);
            }
            if (shouldStayInBackground())
                lastBackgroundShowAt = GetTickCount64();
            if (shouldBlockBackgroundAction(window, nullptr))
            {
                creation->lpcs->dwExStyle &= ~WS_EX_TOPMOST;
                creation->hwndInsertAfter = HWND_BOTTOM;
            }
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
    {
        SetWindowSubclass(window, launchWindowProc, 1, IsWindowVisible(window));
        if (shouldBlockBackgroundAction(window, nullptr)
            && (!userSelectedStudio
                || (GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOPMOST)))
        {
            SetWindowPos(
                window,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
    return TRUE;
}

static void startTest()
{
    static bool started = false;
    if (std::exchange(started, true))
        return;
    const auto own = renium_players::parse(GetCommandLineW());
    renium_test_copy::start(own);
#if defined(_M_X64)
    renium_panels::start(renium_players::value(own, "-task"), renium_players::value(own, "-parentPid"));
    renium_mesh_wait::install();
    renium_settings_wait::install();
    renium_test_copy::install();
    renium_player_input::install();
#endif
    renium_players::start();
}

static void armCurrentThread()
{
    if (localHookInstalled)
        return;
    localHookInstalled = true;
    const DWORD pid = GetCurrentProcessId();
    ReniumConfigureLaunch(pid);
    if (pinModule())
    {
        renium_shader_cache::start();
        keepLockUsable();
        renium_sign_in::install();
        startTest();
        guardOwnCalls();
        SetWindowsHookExW(WH_CBT, ReniumLaunchHook, nullptr, GetCurrentThreadId());
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            nullptr,
            launchWinEventProc,
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        SetWinEventHook(
            EVENT_SYSTEM_CAPTUREEND,
            EVENT_SYSTEM_CAPTUREEND,
            nullptr,
            launchWinEventProc,
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        SetWinEventHook(
            EVENT_SYSTEM_SWITCHEND,
            EVENT_SYSTEM_SWITCHEND,
            nullptr,
            launchWinEventProc,
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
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
        // Only Edit is launched with SW_SHOWNA. Play clients have their own layout.
        STARTUPINFOW startup{};
        GetStartupInfoW(&startup);
        restoreEditLayout = (startup.dwFlags & STARTF_USESHOWWINDOW) && startup.wShowWindow == SW_SHOWNA;
        renium_layout::repairSavedFrame();
        armCurrentThread();
        renium_layout::install();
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

// The user opened this Studio, so its window stays where they left it among the others.
extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumBootstrapOpened(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    if (code >= 0 && !localHookInstalled)
    {
        InterlockedExchange(&userSelectedStudio, 1);
        armCurrentThread();
    }
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumKeepLayout(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    const auto* message = reinterpret_cast<const CWPSTRUCT*>(lparam);
    if (code >= 0 && message->message == WM_NULL && pinModule())
    {
        renium_shader_cache::start();
        keepLockUsable();
        guardOwnCalls();
        renium_layout::attach(message->hwnd);
    }
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumKeepSignIn(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    if (code >= 0 && !renium_sign_in::mainThread && pinModule())
    {
        renium_shader_cache::start();
        keepLockUsable();
        renium_layout::repairSavedFrame();
        renium_sign_in::install();
    }
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

// For a Studio that began before the calls in it were known.
extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumFindPanels(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
#if defined(_M_X64)
    if (code >= 0 && pinModule())
    {
        renium_panels::install();
        renium_mesh_wait::install();
        renium_settings_wait::install();
        renium_test_copy::install();
        renium_player_input::install();
    }
#endif
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

// Renium starts a test here, or one that it started runs here now.
constexpr WPARAM kTestStarts = 1;

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumKeepMouse(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    const auto* message = reinterpret_cast<const CWPSTRUCT*>(lparam);
    if (code >= 0 && message->message == WM_NULL && message->wParam && pinModule())
    {
        guardOwnCalls();
        if (renium_game_mouse::install())
            renium_game_mouse::attempt(message->wParam == kTestStarts ? renium_game_mouse::onStart : renium_game_mouse::onJoin);
    }
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

// On Linux the window manager gives a window the focus, where Studio asks for
// it or the user goes there, and Wine tells only then. So there Studio just
// never asks from the background.
extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumKeepBehind(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    if (code >= 0 && (rootPid || pinModule()))
    {
        ReniumConfigureLaunch(GetCurrentProcessId());
        startTest();
        guardOwnCalls();
        // Studio makes its first windows before it loads what shows them.
        if (OwnCalls<1>::guarded)
            signalLaunchArmed(rootPid);
    }
    return ReniumKeepSignIn(code, wparam, lparam);
}

// Studio plays its sound only while Qt calls the application active. Telling
// it so leaves the focus of the game view alone, which decides over the mouse.
constexpr int kActive = 4;

// Every recording of this Studio's sound holds this event open; setting it
// tells them that the sound stays on.
static bool isRecorded()
{
    wchar_t name[64]{};
    std::swprintf(name, ARRAYSIZE(name), L"Local\\renium-recorded-%lu", GetCurrentProcessId());
    const HANDLE recording = OpenEventW(EVENT_MODIFY_STATE, FALSE, name);
    if (!recording)
        return false;
    SetEvent(recording);
    CloseHandle(recording);
    return true;
}

static void onApplicationState(int operation, renium_layout::Slot*, void*, void** arguments, bool*)
{
    constexpr int kCall = 1;
    int* state = operation == kCall ? static_cast<int*>(arguments[1]) : nullptr;
    if (!state || *state == kActive || !isRecorded())
        return;
    // Those Qt tells after this read the new state, those before hear it anew.
    *state = kActive;
    renium_layout::qt.stateChanged(renium_layout::qt.application(), kActive);
}

static void recordingChanged()
{
    auto& qt = renium_layout::qt;
    static void* connection = nullptr;
    if (!connection)
    {
        constexpr int kDirect = 1;
        static renium_layout::Slot slot{1, onApplicationState};
        auto* signal = reinterpret_cast<void*>(qt.stateChanged);
        void* application = qt.application();
        qt.connect(&connection, application, &signal, application, nullptr, &slot, kDirect, nullptr, qt.applicationClass);
    }
    const int state = qt.applicationState();
    const bool recorded = connection && isRecorded();
    if (state != kActive)
        qt.stateChanged(qt.application(), recorded ? kActive : state);
}

extern "C" __declspec(dllexport) LRESULT CALLBACK ReniumRecordingChanged(
    int code,
    WPARAM wparam,
    LPARAM lparam)
{
    const auto* message = reinterpret_cast<const CWPSTRUCT*>(lparam);
    if (code >= 0 && message->message == WM_NULL && message->wParam
        && renium_layout::load() == renium_layout::kKept && pinModule())
        recordingChanged();
    return CallNextHookEx(nullptr, code, wparam, lparam);
}

extern "C" __declspec(dllexport) const char* ReniumLayoutNeed(int status)
{
    using namespace renium_layout;
    if (status == kDocksNeed)
        return "Qtitan::DockPanelManager";
    const int need = status - kFirstNeed;
    return need >= 0 && need < ARRAYSIZE(needs) ? needs[need].name : nullptr;
}
