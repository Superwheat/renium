// Exercise the pure-hook launch guard policy without installing desktop hooks,
// showing windows, or changing user focus.
#include <Windows.h>
#include <CommCtrl.h>
#include <cstdio>
#include <cwchar>

static DWORD observedForegroundPid = 0;
static const wchar_t* observedForegroundClass = L"Chrome_WidgetWin_1";
static bool observedUserInput = false;
static DWORD observedSendMessageFlags = ISMEX_NOSEND;
static ULONGLONG observedTime = 1000;
static LONG_PTR observedWindowStyle = 0;
static int subclassCalls = 0;
static int removeSubclassCalls = 0;

static ULONGLONG WINAPI fakeTickCount() { return observedTime; }
static HWND fakeForeground() { return observedForegroundPid ? reinterpret_cast<HWND>(1) : nullptr; }
static DWORD fakeWindowProcess(HWND window, DWORD* pid)
{
    *pid = window ? observedForegroundPid : 0;
    return 0;
}
static int WINAPI fakeGetClassName(HWND window, LPWSTR buffer, int maxCount)
{
    if (!window || !observedForegroundClass || maxCount <= 0)
        return 0;
    wcsncpy_s(buffer, static_cast<size_t>(maxCount), observedForegroundClass, _TRUNCATE);
    return static_cast<int>(wcslen(buffer));
}
static DWORD WINAPI fakeInSendMessageEx(LPVOID) { return observedSendMessageFlags; }
static BOOL fakeInputSource(INPUT_MESSAGE_SOURCE* source)
{
    *source = {};
    if (observedUserInput)
    {
        source->deviceType = IMDT_KEYBOARD;
        source->originId = IMO_HARDWARE;
    }
    return TRUE;
}
static LONG_PTR WINAPI fakeGetWindowLongPtr(HWND, int) { return observedWindowStyle; }
static LRESULT CALLBACK fakeDefault(HWND, UINT, WPARAM, LPARAM) { return 0; }
static BOOL WINAPI fakeSetWindowSubclass(HWND, SUBCLASSPROC, UINT_PTR, DWORD_PTR)
{
    ++subclassCalls;
    return TRUE;
}
static BOOL WINAPI fakeRemoveWindowSubclass(HWND, SUBCLASSPROC, UINT_PTR)
{
    ++removeSubclassCalls;
    return TRUE;
}

#define GetForegroundWindow fakeForeground
#define GetTickCount64 fakeTickCount
#define GetWindowThreadProcessId fakeWindowProcess
#define GetClassNameW fakeGetClassName
#define InSendMessageEx fakeInSendMessageEx
#define GetCurrentInputMessageSource fakeInputSource
#define GetWindowLongPtrW fakeGetWindowLongPtr
#define DefSubclassProc fakeDefault
#define SetWindowSubclass fakeSetWindowSubclass
#define RemoveWindowSubclass fakeRemoveWindowSubclass

#include "../renium_launch_windows.cpp"

#define REQUIRE(condition)                                                     \
    do                                                                         \
    {                                                                          \
        if (!(condition))                                                      \
        {                                                                      \
            std::fprintf(stderr, "FAILED at line %d: %s\n", __LINE__, #condition); \
            return 1;                                                          \
        }                                                                      \
    } while (false)

int main()
{
    const DWORD selfPid = GetCurrentProcessId();
    REQUIRE(ReniumConfigureLaunch(selfPid));
    REQUIRE(ReniumConfigureLaunch(selfPid));
    REQUIRE(!ReniumConfigureLaunch(selfPid + 1));

    HWND mainWindow = reinterpret_cast<HWND>(3);
    HWND replacementWindow = reinterpret_cast<HWND>(7);
    CBTACTIVATESTRUCT activation{};

    // Background app has focus: activation, keyboard focus, create Z-order, and
    // WM_WINDOWPOSCHANGING are all constrained.
    observedForegroundPid = selfPid + 1;
    observedForegroundClass = L"Chrome_WidgetWin_1";
    observedUserInput = false;
    observedSendMessageFlags = ISMEX_NOSEND;
    observedWindowStyle = 0;

    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 1);

    CREATESTRUCTW cs{};
    cs.style = WS_OVERLAPPEDWINDOW;
    CBT_CREATEWND create{};
    create.lpcs = &cs;
    create.hwndInsertAfter = HWND_TOP;
    ReniumLaunchHook(HCBT_CREATEWND, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&create));
    REQUIRE(create.hwndInsertAfter == HWND_BOTTOM);
    REQUIRE(subclassCalls == 1);

    WINDOWPOS pos{};
    pos.hwndInsertAfter = HWND_TOP;
    pos.flags = SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&pos), 1, 0);
    REQUIRE((pos.flags & SWP_NOACTIVATE) != 0);
    REQUIRE(pos.hwndInsertAfter == HWND_BOTTOM);

    // NULL foreground during an activation transition still stays in background.
    observedForegroundPid = 0;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 1);

    // Direct mouse click or hardware input on Studio is allowed.
    observedForegroundPid = selfPid + 1;
    activation.fMouse = TRUE;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    activation.fMouse = FALSE;
    observedUserInput = true;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
    observedUserInput = false;

    // Taskbar / Alt-Tab selection (Shell foreground window) is allowed.
    const wchar_t* shellClasses[] = {
        L"Shell_TrayWnd",
        L"XamlExplorerHostIslandWindow",
        L"MultitaskingViewFrame",
    };
    for (const wchar_t* shellClass : shellClasses)
    {
        observedForegroundClass = shellClass;
        REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
        REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
        WINDOWPOS shellPos{};
        shellPos.hwndInsertAfter = HWND_TOP;
        shellPos.flags = SWP_NOMOVE;
        launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&shellPos), 1, 0);
        REQUIRE((shellPos.flags & SWP_NOACTIVATE) == 0);
        REQUIRE(shellPos.hwndInsertAfter == HWND_TOP);
    }
    observedForegroundClass = L"Chrome_WidgetWin_1";

    // Cross-process synchronous activation is allowed.
    observedSendMessageFlags = ISMEX_SEND;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
    observedSendMessageFlags = ISMEX_NOSEND;

    // Once Studio is already foreground, activation and focus pass through.
    observedForegroundPid = selfPid;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);

    // Once user selects Studio, later background Z-order changes freeze order
    // instead of sinking Studio behind the window the user just left.
    REQUIRE(!userSelectedStudio);
    launchWindowProc(mainWindow, WM_ACTIVATE, WA_ACTIVE, 0, 1, 0);
    REQUIRE(userSelectedStudio == 1);
    observedForegroundPid = selfPid + 1;
    WINDOWPOS afterSelect{};
    afterSelect.hwndInsertAfter = HWND_TOP;
    afterSelect.flags = SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&afterSelect), 1, 0);
    REQUIRE((afterSelect.flags & SWP_NOACTIVATE) != 0);
    REQUIRE((afterSelect.flags & SWP_NOZORDER) != 0);
    REQUIRE(afterSelect.hwndInsertAfter == HWND_TOP);

    // Child windows are never constrained.
    observedWindowStyle = WS_CHILD;
    WINDOWPOS childPos{};
    childPos.hwndInsertAfter = HWND_TOP;
    childPos.flags = SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&childPos), 1, 0);
    REQUIRE((childPos.flags & SWP_NOACTIVATE) == 0);
    observedWindowStyle = 0;

    // Hiding a foreground Studio window allows one re-activation on that window.
    observedForegroundPid = selfPid;
    launchWindowProc(mainWindow, WM_SHOWWINDOW, FALSE, 0, 1, 0);
    observedForegroundPid = selfPid + 1;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Destroying a foreground Studio window allows one replacement activation.
    observedForegroundPid = selfPid;
    launchWindowProc(mainWindow, WM_DESTROY, 0, 0, 1, 0);
    observedForegroundPid = selfPid + 1;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(replacementWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(replacementWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Grace period expires after 15 seconds.
    observedForegroundPid = selfPid;
    launchWindowProc(mainWindow, WM_DESTROY, 0, 0, 1, 0);
    observedForegroundPid = selfPid + 1;
    observedTime += 15001;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(replacementWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // WM_NCDESTROY removes the window subclass cleanly.
    launchWindowProc(mainWindow, WM_NCDESTROY, 0, 0, 1, 0);
    REQUIRE(removeSubclassCalls == 1);

    std::puts("PASS: pure-hook launch guard policy");
    return 0;
}
