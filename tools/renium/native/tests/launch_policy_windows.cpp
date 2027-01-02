// Exercise the pure-hook launch guard policy without installing desktop hooks,
// showing windows, or changing user focus.
#include <Windows.h>
#include <CommCtrl.h>
#include <cstdint>
#include <cstdio>
#include <cwchar>
#include <thread>
#include <utility>

#include "../renium_audio_policy.h"

static DWORD observedPid = GetCurrentProcessId();
static DWORD observedForegroundPid = 0;
static const wchar_t* observedForegroundClass = L"Chrome_WidgetWin_1";
static const wchar_t* observedCursorRootClass = L"Chrome_WidgetWin_1";
static const wchar_t* observedWinEventClass = L"Chrome_WidgetWin_1";
static bool observedUserInput = false;
static DWORD observedSendMessageFlags = ISMEX_NOSEND;
static ULONGLONG observedTime = 1000;
static bool observedWinKeyHeld = false;
static int observedDigitKeyHeld = 0;
static bool observedLeftButtonHeld = false;
static DWORD observedTicks = 100'000;
static DWORD observedLastInput = 0;
static LONG observedPointer = 100;
static bool observedWindowVisible = true;
static LONG_PTR observedWindowStyle = 0;
static LONG_PTR observedWindowExStyle = 0;
static int subclassCalls = 0;
static int removeSubclassCalls = 0;
static bool invokeShowDuringSysCommand = false;
static bool observedSysCommandAllowed = false;

static HWND const kForegroundHwnd = reinterpret_cast<HWND>(1);
static HWND const kCursorChildHwnd = reinterpret_cast<HWND>(21);
static HWND const kCursorRootHwnd = reinterpret_cast<HWND>(22);
static HWND const kWinEventHwnd = reinterpret_cast<HWND>(23);

static DWORD fakeProcessId() { return observedPid; }
static ULONGLONG WINAPI fakeTickCount64() { return observedTime; }
static HWND fakeForeground() { return observedForegroundPid ? kForegroundHwnd : nullptr; }
static DWORD fakeWindowProcess(HWND window, DWORD* pid)
{
    *pid = window ? observedForegroundPid : 0;
    return 0;
}
static int WINAPI fakeGetClassName(HWND window, LPWSTR buffer, int maxCount)
{
    if (!window || maxCount <= 0)
        return 0;
    const wchar_t* name = observedForegroundClass;
    if (window == kCursorRootHwnd)
        name = observedCursorRootClass;
    else if (window == kCursorChildHwnd)
        name = L"Windows.UI.Input.InputSite.WindowClass";
    else if (window == kWinEventHwnd)
        name = observedWinEventClass;
    if (!name)
        return 0;
    wcsncpy_s(buffer, static_cast<size_t>(maxCount), name, _TRUNCATE);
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
static BOOL WINAPI fakeGetCursorPos(LPPOINT point)
{
    if (!point)
        return FALSE;
    point->x = observedPointer;
    point->y = 100;
    return TRUE;
}
static HWND WINAPI fakeWindowFromPoint(POINT) { return kCursorChildHwnd; }
static HWND WINAPI fakeGetAncestor(HWND hwnd, UINT flags)
{
    return (hwnd == kCursorChildHwnd && flags == GA_ROOT) ? kCursorRootHwnd : hwnd;
}
static SHORT WINAPI fakeGetAsyncKeyState(int vKey)
{
    if (observedWinKeyHeld && (vKey == VK_LWIN || vKey == VK_RWIN))
        return static_cast<SHORT>(0x8000);
    if (observedDigitKeyHeld && vKey == observedDigitKeyHeld)
        return static_cast<SHORT>(0x8000);
    if (observedLeftButtonHeld && vKey == VK_LBUTTON)
        return static_cast<SHORT>(0x8000);
    return 0;
}
static DWORD WINAPI fakeTickCount() { return observedTicks; }
static BOOL WINAPI fakeGetLastInputInfo(PLASTINPUTINFO input)
{
    input->dwTime = observedLastInput;
    return TRUE;
}
static BOOL WINAPI fakeIsWindowVisible(HWND) { return observedWindowVisible ? TRUE : FALSE; }
static HWND WINAPI fakeGetWindow(HWND, UINT) { return nullptr; }
static LONG_PTR WINAPI fakeGetWindowLongPtr(HWND, int index)
{
    return index == GWL_EXSTYLE ? observedWindowExStyle : observedWindowStyle;
}
static LRESULT CALLBACK fakeDefault(HWND window, UINT message, WPARAM wparam, LPARAM lparam);
static HWND shownWindow = nullptr;
static BOOL WINAPI fakeGetWindowSubclass(HWND window, SUBCLASSPROC, UINT_PTR, DWORD_PTR* shown)
{
    *shown = window == shownWindow;
    return TRUE;
}
static BOOL WINAPI fakeSetWindowSubclass(HWND window, SUBCLASSPROC, UINT_PTR, DWORD_PTR shown)
{
    shownWindow = shown ? window : nullptr;
    ++subclassCalls;
    return TRUE;
}
static BOOL WINAPI fakeRemoveWindowSubclass(HWND, SUBCLASSPROC, UINT_PTR)
{
    ++removeSubclassCalls;
    return TRUE;
}

#define GetCurrentProcessId fakeProcessId
#define GetForegroundWindow fakeForeground
#define GetTickCount64 fakeTickCount64
#define GetWindowThreadProcessId fakeWindowProcess
#define GetClassNameW fakeGetClassName
#define InSendMessageEx fakeInSendMessageEx
#define GetCurrentInputMessageSource fakeInputSource
#define GetCursorPos fakeGetCursorPos
#define WindowFromPoint fakeWindowFromPoint
#define GetAncestor fakeGetAncestor
#define GetAsyncKeyState fakeGetAsyncKeyState
#define GetLastInputInfo fakeGetLastInputInfo
#define GetTickCount fakeTickCount
#define IsWindowVisible fakeIsWindowVisible
#define GetWindowLongPtrW fakeGetWindowLongPtr
#define GetWindow fakeGetWindow
#define DefSubclassProc fakeDefault
#define SetWindowSubclass fakeSetWindowSubclass
#define GetWindowSubclass fakeGetWindowSubclass
#define RemoveWindowSubclass fakeRemoveWindowSubclass

#include "../renium_launch_windows.cpp"

static LRESULT CALLBACK fakeDefault(HWND window, UINT message, WPARAM, LPARAM)
{
    if (message == WM_SYSCOMMAND && invokeShowDuringSysCommand)
    {
        CBTACTIVATESTRUCT nested{};
        WINDOWPOS nestedPos{};
        nestedPos.hwndInsertAfter = HWND_TOP;
        nestedPos.flags = SWP_NOMOVE;
        const bool activateAllowed =
            ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(window), reinterpret_cast<LPARAM>(&nested)) == 0;
        launchWindowProc(window, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&nestedPos), 1, 0);
        observedSysCommandAllowed = activateAllowed
            && (nestedPos.flags & SWP_NOACTIVATE) == 0
            && nestedPos.hwndInsertAfter == HWND_TOP;
    }
    return 0;
}

#define REQUIRE(condition)                                                     \
    do                                                                         \
    {                                                                          \
        if (!(condition))                                                      \
        {                                                                      \
            std::fprintf(stderr, "FAILED at line %d: %s\n", __LINE__, #condition); \
            return 1;                                                          \
        }                                                                      \
    } while (false)

// A Studio as Qt tells it, and those that listen to it, of its focus.
struct Listening
{
    DWORD pid;
    int state = 2;
    renium_layout::Slot* renium = nullptr;
    bool playsBefore = false, playsAfter = false;
    HANDLE recording = nullptr;

    static Listening* told;

    void tell(int next)
    {
        void* arguments[] = {nullptr, &next};
        playsBefore = next == kActive;
        if (renium)
            renium->run(1, renium, this, arguments, nullptr);
        playsAfter = next == kActive;
    }

    void enter()
    {
        told = this;
        observedPid = pid;
    }

    void focus(bool focused)
    {
        const int next = focused ? kActive : 2;
        if (std::exchange(state, next) == next)
            return;
        enter();
        tell(next);
    }

    // Whether Studio answered the recording that begins.
    bool record()
    {
        enter();
        if (recording)
        {
            CloseHandle(std::exchange(recording, nullptr));
            recordingChanged();
            return true;
        }
        wchar_t name[64]{};
        std::swprintf(name, ARRAYSIZE(name), L"Local\\renium-recorded-%lu", pid);
        recording = CreateEventW(nullptr, TRUE, FALSE, name);
        recordingChanged();
        return WaitForSingleObject(recording, 0) == WAIT_OBJECT_0;
    }
};
Listening* Listening::told = nullptr;

// Every order in which the focus goes to Studio A, Studio B or elsewhere and a
// recording of either (a, b) begins or ends.
static int recordingsKeepTheirSound(DWORD selfPid)
{
    auto& qt = renium_layout::qt;
    static renium_layout::Slot* slot = nullptr;
    qt.application = []() -> void* { return Listening::told; };
    qt.applicationState = [] { return Listening::told->state; };
    qt.stateChanged = [](void* studio, int state) { static_cast<Listening*>(studio)->tell(state); };
    qt.connect = [](void* connection, const void*, void**, const void*, void**, renium_layout::Slot* connected, int, const int*, const void*) {
        slot = connected;
        return *static_cast<void**>(connection) = connected, connection;
    };
    constexpr char steps[] = {'A', 'B', '-', 'a', 'b'};
    constexpr int kSteps = 6;
    for (int order = 0; order < 5 * 5 * 5 * 5 * 5 * 5; ++order)
    {
        // No process has these numbers: Windows counts them in fours.
        Listening studios[]{{selfPid + 1}, {selfPid + 2}};
        char taken[kSteps + 1]{};
        for (int step = 0, rest = order; step < kSteps; ++step, rest /= 5)
        {
            const char what = taken[step] = steps[rest % 5];
            bool answered = true;
            if (what == 'a' || what == 'b')
                answered = studios[what - 'a'].record();
            else
                for (int at : {0, 1})
                    studios[at].focus(what == 'A' + at);
            for (auto& studio : studios)
            {
                studio.renium = slot;
                const bool focused = studio.state == kActive;
                const bool plays = focused || studio.recording;
                const bool heard = plays && !renium_audio::Muted(4, 2, 1, focused);
                if (answered && studio.playsBefore == plays && studio.playsAfter == plays && heard == focused)
                    continue;
                std::fprintf(stderr, "FAILED after %s: Studio %c plays %d and %d\n",
                    taken, static_cast<char>('A' + (&studio - studios)), studio.playsBefore, studio.playsAfter);
                return 1;
            }
        }
        for (auto& studio : studios)
            if (studio.recording)
                CloseHandle(studio.recording);
    }
    observedPid = selfPid;
    return 0;
}

int main()
{
    const DWORD selfPid = GetCurrentProcessId();
    REQUIRE(ReniumConfigureLaunch(selfPid));
    REQUIRE(ReniumConfigureLaunch(selfPid));
    REQUIRE(!ReniumConfigureLaunch(selfPid + 1));

    const MONITORINFO monitor{sizeof(monitor), {0, 0, 2560, 1440}, {0, 0, 2560, 1380}, 0};
    REQUIRE(renium_layout::fillsWorkArea(2560, 1380, monitor, 1));
    REQUIRE(!renium_layout::fillsWorkArea(1280, 1380, monitor, 1));
    // Qt saves 0, 20 to 2047, 1123 for that work area on a display at 125 %.
    const wchar_t saved[45]{1, 0xD9, 0xD0, 0xCB, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 7, 0xFF, 0, 0, 4, 0x63};
    REQUIRE(renium_layout::savedFrameFills(saved, monitor, 1.25));
    REQUIRE(!renium_layout::savedFrameFills(saved, monitor, 1));

    HWND mainWindow = reinterpret_cast<HWND>(3);
    HWND replacementWindow = reinterpret_cast<HWND>(7);
    CBTACTIVATESTRUCT activation{};

    // Background app has focus: activation, keyboard focus, create Z-order, and
    // WM_WINDOWPOSCHANGING are all constrained even when user is typing in Chrome.
    observedForegroundPid = selfPid + 1;
    observedForegroundClass = L"Chrome_WidgetWin_1";
    observedCursorRootClass = L"Chrome_WidgetWin_1";
    observedUserInput = false;
    observedSendMessageFlags = ISMEX_NOSEND;
    observedWinKeyHeld = false;
    observedDigitKeyHeld = 0;
    observedLeftButtonHeld = false;
    observedWindowVisible = true;
    observedWindowStyle = 0;

    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 1);

    // In the background Studio's own calls never ask for the focus.
    using Own = OwnCalls<0>;
    static int ownCalls = 0, shownAs = 0;
    static UINT movedWith = 0;
    Own::show = [](HWND, int command) -> BOOL { shownAs = command; return TRUE; };
    Own::move = [](HWND, HWND, int, int, int, int, UINT flags) -> BOOL { movedWith = flags; return TRUE; };
    Own::raise = [](HWND) -> BOOL { return ++ownCalls; };
    Own::focus = [](HWND window) -> HWND { return ++ownCalls ? window : nullptr; };
    const auto asks = [&] {
        Own::onShow(mainWindow, SW_SHOW);
        Own::onMove(mainWindow, nullptr, 0, 0, 0, 0, SWP_NOSIZE);
        return Own::onRaise(mainWindow) || Own::onFocus(mainWindow);
    };
    REQUIRE(!asks() && shownAs == SW_SHOWNA && movedWith == (SWP_NOSIZE | SWP_NOACTIVATE));
    observedForegroundPid = 0;
    observedUserInput = true;
    noteShellSelection(350);
    REQUIRE(!asks() && shownAs == SW_SHOWNA && ownCalls == 0);
    clearUserActivation();
    observedUserInput = false;
    Own::onShow(mainWindow, SW_RESTORE);
    REQUIRE(shownAs == SW_SHOWNOACTIVATE);
    Own::onShow(mainWindow, SW_HIDE);
    REQUIRE(shownAs == SW_HIDE);
    observedForegroundPid = selfPid;
    REQUIRE(asks() && shownAs == SW_SHOW && movedWith == SWP_NOSIZE && ownCalls == 1);

    // Nor does one the user opened give a view the focus, with which its game holds the mouse.
    rootPid = 0;
    for (DWORD front : {selfPid + 1, DWORD{0}})
    {
        observedForegroundPid = front;
        REQUIRE(!Own::onFocus(mainWindow) && Own::onRaise(mainWindow));
    }
    observedForegroundPid = selfPid;
    REQUIRE(Own::onFocus(mainWindow) == mainWindow);
    rootPid = selfPid;
    observedForegroundPid = selfPid + 1;

    CREATESTRUCTW cs{};
    cs.style = WS_OVERLAPPEDWINDOW;
    cs.dwExStyle = WS_EX_TOPMOST;
    CBT_CREATEWND create{};
    create.lpcs = &cs;
    create.hwndInsertAfter = HWND_TOP;
    ReniumLaunchHook(HCBT_CREATEWND, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&create));
    REQUIRE(create.hwndInsertAfter == HWND_BOTTOM);
    REQUIRE((cs.dwExStyle & WS_EX_TOPMOST) == 0);
    REQUIRE(subclassCalls == 1);

    // Topmost splash window shown via ShowWindow (which passes SWP_NOZORDER) must
    // drop SWP_NOZORDER and sink to HWND_BOTTOM so it never floats over fullscreen video.
    observedWindowExStyle = WS_EX_TOPMOST;
    WINDOWPOS splashPos{};
    splashPos.hwndInsertAfter = nullptr;
    splashPos.flags = SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&splashPos), 1, 0);
    REQUIRE((splashPos.flags & SWP_NOACTIVATE) != 0);
    REQUIRE((splashPos.flags & SWP_NOZORDER) == 0);
    REQUIRE(splashPos.hwndInsertAfter == HWND_BOTTOM);
    observedWindowExStyle = 0;

    // Initial show of an invisible non-topmost window with SWP_NOZORDER also sinks to HWND_BOTTOM.
    observedWindowVisible = false;
    WINDOWPOS initialShowNoZ{};
    initialShowNoZ.hwndInsertAfter = nullptr;
    initialShowNoZ.flags = SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&initialShowNoZ), 1, 0);
    REQUIRE((initialShowNoZ.flags & SWP_NOACTIVATE) != 0);
    REQUIRE((initialShowNoZ.flags & SWP_NOZORDER) == 0);
    REQUIRE(initialShowNoZ.hwndInsertAfter == HWND_BOTTOM);
    observedWindowVisible = true;

    // Even after visible, any non-hide WM_WINDOWPOSCHANGING with SWP_NOZORDER before the user
    // has ever selected Studio must sink to HWND_BOTTOM so an inactive Studio never sits on top.
    WINDOWPOS visibleNoZ{};
    visibleNoZ.hwndInsertAfter = nullptr;
    visibleNoZ.flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&visibleNoZ), 1, 0);
    REQUIRE((visibleNoZ.flags & SWP_NOACTIVATE) != 0);
    REQUIRE((visibleNoZ.flags & SWP_NOZORDER) == 0);
    REQUIRE(visibleNoZ.hwndInsertAfter == HWND_BOTTOM);

    WINDOWPOS pos{};
    pos.hwndInsertAfter = HWND_TOP;
    pos.flags = SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&pos), 1, 0);
    REQUIRE((pos.flags & SWP_NOACTIVATE) != 0);
    REQUIRE(pos.hwndInsertAfter == HWND_BOTTOM);

    // A null foreground must not unblock the initial ShowWindow.
    observedWindowStyle = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
    observedForegroundPid = 0;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 1);

    // Alt+Tab and taskbar activation can precede the shell's WinEvent.
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGED, 0, reinterpret_cast<LPARAM>(&initialShowNoZ), 1, 0);
    const wchar_t* handoffs[] = {nullptr, L"MultitaskingViewFrame", L"Shell_TrayWnd"};
    for (auto shell : handoffs)
    {
        observedForegroundPid = shell ? selfPid + 1 : 0;
        observedForegroundClass = shell;
        REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
        REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
        launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);
    }
    observedForegroundClass = L"Chrome_WidgetWin_1";
    observedWindowStyle = 0;

    // Direct mouse click on Studio allows HCBT_ACTIVATE and the immediate
    // WM_WINDOWPOSCHANGING before WM_ACTIVATE arrives.
    observedForegroundPid = selfPid + 1;
    activation.fMouse = TRUE;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    WINDOWPOS clickPos{};
    clickPos.hwndInsertAfter = HWND_TOP;
    clickPos.flags = SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&clickPos), 1, 0);
    REQUIRE((clickPos.flags & SWP_NOACTIVATE) == 0);
    REQUIRE(clickPos.hwndInsertAfter == HWND_TOP);
    activation.fMouse = FALSE;
    // Switching away immediately re-arms the background guard.
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Direct hardware input on Studio is allowed.
    observedUserInput = true;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
    observedUserInput = false;
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);

    // Alt-Tab switcher opening (SWITCHSTART) alone does not allow Studio activation.
    observedTime += 100;
    launchWinEventProc(nullptr, EVENT_SYSTEM_SWITCHSTART, kWinEventHwnd, 0, 0, 0, 0);
    observedTime += 20;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Alt-Tab via EVENT_SYSTEM_SWITCHEND allows Studio activation for an already-visible window.
    observedTime += 20;
    launchWinEventProc(nullptr, EVENT_SYSTEM_SWITCHEND, kWinEventHwnd, 0, 0, 0, 0);
    observedTime += 20;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    WINDOWPOS altTabPos{};
    altTabPos.hwndInsertAfter = HWND_TOP;
    altTabPos.flags = SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&altTabPos), 1, 0);
    REQUIRE((altTabPos.flags & SWP_NOACTIVATE) == 0);
    REQUIRE(altTabPos.hwndInsertAfter == HWND_TOP);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Alt-Tabbing to another non-Studio app clears shell selection immediately.
    observedTime += 20;
    launchWinEventProc(nullptr, EVENT_SYSTEM_SWITCHEND, kWinEventHwnd, 0, 0, 0, 0);
    observedWinEventClass = L"Chrome_WidgetWin_1";
    launchWinEventProc(nullptr, EVENT_SYSTEM_FOREGROUND, kWinEventHwnd, 0, 0, 0, 0);
    observedTime += 10;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Windows 11 24H2/25H2 WASDK shell island foreground/capture-end event allows handoff.
    observedWinEventClass = L"XamlExplorerHostIslandWindow_WASDK";
    observedTime += 20;
    launchWinEventProc(nullptr, EVENT_SYSTEM_FOREGROUND, kWinEventHwnd, 0, 0, 0, 0);
    observedTime += 30;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);

    observedTime += 20;
    launchWinEventProc(nullptr, EVENT_SYSTEM_CAPTUREEND, kWinEventHwnd, 0, 0, 0, 0);
    observedTime += 30;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);

    // Start menu / notifications / clipboard CoreWindow and TaskView foreground do NOT unblock Studio.
    observedForegroundClass = L"Windows.UI.Core.CoreWindow";
    observedWinEventClass = L"Windows.UI.Core.CoreWindow";
    observedTime += 20;
    launchWinEventProc(nullptr, EVENT_SYSTEM_FOREGROUND, kWinEventHwnd, 0, 0, 0, 0);
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    observedForegroundClass = L"Shell_TrayWnd";
    observedTime += 500;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    observedForegroundClass = L"Chrome_WidgetWin_1";

    // Actively left-clicking a taskbar, thumbnail, or tray root allows activation.
    const wchar_t* cursorShellRoots[] = {
        L"Shell_TrayWnd",
        L"Shell_SecondaryTrayWnd",
        L"TaskListThumbnailWnd",
        L"NotifyIconOverflowWindow",
        L"TopLevelWindowForOverflowXamlIsland",
        L"XamlExplorerHostIslandWindow_WASDK",
    };
    for (const wchar_t* rootClass : cursorShellRoots)
    {
        observedCursorRootClass = rootClass;
        observedLeftButtonHeld = true;
        REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
        WINDOWPOS trayPos{};
        trayPos.hwndInsertAfter = HWND_TOP;
        trayPos.flags = SWP_NOMOVE;
        launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&trayPos), 1, 0);
        REQUIRE((trayPos.flags & SWP_NOACTIVATE) == 0);
        REQUIRE(trayPos.hwndInsertAfter == HWND_TOP);
        observedLeftButtonHeld = false;
        launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);
    }
    // Resting or hovering the cursor over the taskbar without clicking stays blocked.
    observedCursorRootClass = L"Shell_TrayWnd";
    observedLeftButtonHeld = false;
    observedTime += 20;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    observedCursorRootClass = L"Chrome_WidgetWin_1";

    // Win without a digit (e.g. Win+Shift+S / Win+V) stays blocked; Win+Number allows activation.
    observedWinKeyHeld = true;
    observedDigitKeyHeld = 0;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    observedDigitKeyHeld = '1';
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    observedWinKeyHeld = false;
    observedDigitKeyHeld = 0;
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);

    // An invisible startup window cannot be unblocked by shell selection, external sends,
    // or a shell event that happened before the window first became visible.
    InterlockedExchange(&userSelectedStudio, 0);
    observedWindowVisible = false;
    observedTime += 20;
    launchWinEventProc(nullptr, EVENT_SYSTEM_SWITCHEND, kWinEventHwnd, 0, 0, 0, 0);
    observedLeftButtonHeld = true;
    observedCursorRootClass = L"Shell_TrayWnd";
    observedWinKeyHeld = true;
    observedDigitKeyHeld = '1';
    observedSendMessageFlags = ISMEX_SEND;
    WINDOWPOS firstShowPos{};
    firstShowPos.hwndInsertAfter = HWND_TOP;
    firstShowPos.flags = SWP_SHOWWINDOW | SWP_NOMOVE;
    launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&firstShowPos), 1, 0);
    REQUIRE((firstShowPos.flags & SWP_NOACTIVATE) != 0);
    REQUIRE(firstShowPos.hwndInsertAfter == HWND_BOTTOM);
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);
    observedLeftButtonHeld = false;
    observedCursorRootClass = L"Chrome_WidgetWin_1";
    observedWinKeyHeld = false;
    observedDigitKeyHeld = 0;
    observedSendMessageFlags = ISMEX_NOSEND;
    // Immediately after that initial show makes the window visible, the pre-show
    // SWITCHEND event still cannot activate Studio.
    observedWindowVisible = true;
    observedTime += 10;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 1);

    // Restoring minimized Studio via WM_SYSCOMMAND(SC_RESTORE) is allowed when visible.
    invokeShowDuringSysCommand = true;
    observedSysCommandAllowed = false;
    launchWindowProc(mainWindow, WM_SYSCOMMAND, SC_RESTORE, 0, 1, 0);
    invokeShowDuringSysCommand = false;
    REQUIRE(observedSysCommandAllowed);
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);

    // Taskbar foreground handoff works for an already-visible window when announced by WinEvent.
    const wchar_t* taskbarHandoffClasses[] = {
        L"Shell_TrayWnd",
        L"XamlExplorerHostIslandWindow",
        L"XamlExplorerHostIslandWindow_WASDK",
    };
    for (const wchar_t* shellClass : taskbarHandoffClasses)
    {
        observedWinEventClass = shellClass;
        observedTime += 20;
        launchWinEventProc(nullptr, EVENT_SYSTEM_FOREGROUND, kWinEventHwnd, 0, 0, 0, 0);
        observedTime += 10;
        REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
        REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
        WINDOWPOS shellPos{};
        shellPos.hwndInsertAfter = HWND_TOP;
        shellPos.flags = SWP_NOMOVE;
        launchWindowProc(mainWindow, WM_WINDOWPOSCHANGING, 0, reinterpret_cast<LPARAM>(&shellPos), 1, 0);
        REQUIRE((shellPos.flags & SWP_NOACTIVATE) == 0);
        REQUIRE(shellPos.hwndInsertAfter == HWND_TOP);
        launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);
    }
    observedWinEventClass = L"Chrome_WidgetWin_1";

    // Cross-process synchronous activation is allowed.
    observedSendMessageFlags = ISMEX_SEND;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);
    observedSendMessageFlags = ISMEX_NOSEND;
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);

    // Once Studio is already foreground, activation and focus pass through.
    observedForegroundPid = selfPid;
    REQUIRE(ReniumLaunchHook(HCBT_ACTIVATE, reinterpret_cast<WPARAM>(mainWindow), reinterpret_cast<LPARAM>(&activation)) == 0);
    REQUIRE(ReniumLaunchHook(HCBT_SETFOCUS, reinterpret_cast<WPARAM>(mainWindow), 0) == 0);

    // Once user selects Studio, later background Z-order changes freeze order
    // instead of sinking Studio behind the window the user just left.
    InterlockedExchange(&userSelectedStudio, 0);
    launchWindowProc(mainWindow, WM_ACTIVATE, WA_ACTIVE, 0, 1, 0);
    REQUIRE(userSelectedStudio == 1);
    launchWindowProc(mainWindow, WM_ACTIVATEAPP, FALSE, 0, 1, 0);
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

    // A game in the background neither holds, moves nor hides the mouse, nor
    // frees it for the game in front; nothing in front counts as the background.
    using Mouse = OwnCalls<0>;
    static bool holds = false;
    static int pointed = 0;
    static HCURSOR drawn = nullptr;
    Mouse::hold = [](const RECT* area) -> BOOL { holds = area; return TRUE; };
    Mouse::point = [](int, int) -> BOOL { return ++pointed; };
    Mouse::draw = [](HCURSOR cursor) -> HCURSOR { return std::exchange(drawn, cursor); };
    const HCURSOR arrow = LoadCursorW(nullptr, IDC_ARROW), blank = LoadCursorW(nullptr, IDC_CROSS);
    const RECT middle{300, 250, 301, 251};
    for (DWORD front : {selfPid + 1, DWORD{0}, selfPid})
    {
        const bool own = front == selfPid;
        observedForegroundPid = front;
        holds = false;
        pointed = 0;
        REQUIRE(Mouse::onHold(&middle) && holds == own);
        holds = true;
        REQUIRE(Mouse::onHold(nullptr) && holds == !own);
        REQUIRE(Mouse::onPoint(300, 250) && pointed == own);
        Mouse::onDraw(blank);
        REQUIRE(drawn == (own ? blank : arrow));
    }

    // In a test that Renium started the game in front gets it with a click, and
    // can always let go. The next test begins anew, and after it all is as ever.
    wchar_t testName[64]{};
    std::swprintf(testName, ARRAYSIZE(testName), L"Local\\renium-test-%lu", selfPid);
    const HANDLE test = CreateEventW(nullptr, TRUE, FALSE, testName);
    renium_game_mouse::connected = true;
    for (const bool clicked : {false, true, false})
    {
        if (clicked)
            renium_game_mouse::give();
        else
            ResetEvent(test);
        pointed = 0;
        holds = false;
        REQUIRE(Mouse::onHold(&middle) && holds == clicked);
        REQUIRE(Mouse::onPoint(300, 250) && pointed == clicked);
        holds = true;
        REQUIRE(Mouse::onHold(nullptr) && !holds);
    }
    CloseHandle(test);
    REQUIRE(Mouse::onHold(&middle) && holds && Mouse::onPoint(300, 250) && pointed == 1);

#if defined(_M_X64)
    // The panels for people load once somebody comes to the window, without a
    // click, and not for a window that is in front with nobody there. The first look
    // in Wine only learns where the pointer is.
    renium_panels::isLookedAt();
    for (const bool withTest : {false, true})
        for (const bool front : {false, true})
            for (const bool there : {false, true})
            {
                renium_panels::cameWithTest = withTest;
                observedForegroundPid = front ? selfPid : selfPid + 1;
                observedTicks += 60'000;
                if (there)
                {
                    observedLastInput = observedTicks - 100;
                    ++observedPointer;
                }
                REQUIRE(renium_panels::isLookedAt() == (front && there));
            }
    observedForegroundPid = selfPid;
#endif

    // RENIUM_STUDIO_MONITOR names the screen, and one that is not there none.
    for (const DWORD monitor : {1u, 99u})
    {
        int x = CW_USEDEFAULT, y = CW_USEDEFAULT;
        launchMonitor = monitor;
        placeOnRequestedMonitor(x, y, 400, 300);
        POINT at{x, y};
        REQUIRE((x == CW_USEDEFAULT) == (monitor == 99) && (monitor == 99 || MonitorFromPoint(at, MONITOR_DEFAULTTONULL)));
    }
    launchMonitor = 0;

    REQUIRE(recordingsKeepTheirSound(selfPid) == 0);

    // A Studio that ended with the lock of all Studios leaves it usable, also
    // when this one took it before the library came.
    const HANDLE lock = CreateMutexW(nullptr, FALSE, L"RobloxStudio_iTgnDTHa8PDKRrymt");
    const auto elsewhere = [lock](bool release) {
        DWORD taken = WAIT_FAILED;
        std::thread([&] {
            taken = WaitForSingleObject(lock, 0);
            if (release)
                ReleaseMutex(lock);
        }).join();
        return taken;
    };
    REQUIRE(elsewhere(false) == WAIT_OBJECT_0);
    REQUIRE(WaitForSingleObject(lock, 0) == WAIT_ABANDONED);
    keepLockUsable();
    REQUIRE(elsewhere(false) == WAIT_OBJECT_0);
    REQUIRE(elsewhere(true) == WAIT_OBJECT_0);
    REQUIRE(elsewhere(true) == WAIT_OBJECT_0);

    // WM_NCDESTROY removes the window subclass cleanly.
    launchWindowProc(mainWindow, WM_NCDESTROY, 0, 0, 1, 0);
    REQUIRE(removeSubclassCalls == 1);

    std::puts("PASS: pure-hook launch guard policy");
    return 0;
}
