#pragma once

#include "renium_layout_policy.h"

#include <Windows.h>
#include <shellapi.h>
#include <shellscalingapi.h>

#include <atomic>
#include <cmath>
#include <cstring>
#include <cwchar>
#include <filesystem>
#include <fstream>
#include <iterator>
#include <utility>

#pragma comment(lib, "advapi32.lib")
#pragma comment(lib, "shell32.lib")
#pragma comment(lib, "shcore.lib")
#pragma comment(lib, "user32.lib")

static bool holdsForeground();

namespace renium_layout
{
struct QtObjects
{
    int ref, alloc, begin, end;
    void* items[1];
};

// What Qt calls for a function connected to a signal (its QSlotObjectBase).
struct Slot
{
    int references;
    void (*run)(int operation, Slot*, void* receiver, void** arguments, bool* equal);
};

struct Qt
{
    void* (*openSettings)(void*, void*);
    void (*closeSettings)(void*);
    void* (*readSetting)(const void*, void*, const void*, const void*);
    void* (*emptyVariant)(void*);
    void* (*bytesVariant)(void*, const void*);
    void (*freeVariant)(void*);
    void* (*variantBytes)(const void*, void*);
    void* (*newText)(void*, const wchar_t*, int);
    void (*freeText)(void*);
    int (*textSize)(const void*);
    const wchar_t* (*textData)(const void*);
    void* (*newBytes)(void*, const char*, int);
    void (*freeBytes)(void*);
    int (*bytesSize)(const void*);
    const char* (*bytesData)(const void*);
    void* (*newBuffer)(void*, void*, void*);
    void (*freeBuffer)(void*);
    bool (*openBuffer)(void*, int);
    int (*eventType)(const void*);
    bool (*inherits)(const void*, const char*);
    const QtObjects* const* (*children)(const void*);
    void* (*findWidget)(std::uintptr_t);
    std::uintptr_t (*windowOf)(const void*);
    void* (*saveGeometry)(const void*, void*);
    void* (*saveToolbars)(const void*, void*, int);
    bool (*saveDocks)(void*, void*);
    void* (*application)();
    int (*applicationState)();
    void (*stateChanged)(void*, int);
    const void* applicationClass;
    void* (*connect)(void*, const void*, void**, const void*, void**, Slot*, int, const int*, const void*);
};

struct Hooks
{
    bool (*notify)(void*, void*, void*);
    void (*writeSetting)(void*, const void*, const void*);
    bool (*loadDocks)(void*, void*);
    BOOL(WINAPI* moveFile)(LPCWSTR, LPCWSTR, DWORD);
};

struct Need
{
    const char* module;
    const char* name;
    void* address;
    void* hook;
};

struct SettingsFile
{
    std::string last;
    ULONGLONG savedAt = 0;
};

constexpr int kKept = 1;
constexpr int kDocksNeed = 2;
constexpr int kFirstNeed = 3;
constexpr DWORD kReniumMs = 3000;
constexpr UINT kQuietMs = 400;

static Qt qt;
static Hooks studio;
static HWND window = nullptr;
static DWORD uiThread = 0;
static UINT_PTR timer = 0;
static bool readsDocks = false;
static std::atomic<ULONGLONG> inputAt = 0;
static std::string mode = "edit_";
static std::wstring instance;
static auto& settingsFiles = *new std::map<std::wstring, SettingsFile>;

struct Bytes
{
    void* data = nullptr;
    Bytes() = default;
    explicit Bytes(std::string_view value) { qt.newBytes(this, value.data(), static_cast<int>(value.size())); }
    Bytes(const Bytes&) = delete;
    ~Bytes() { qt.freeBytes(this); }
    std::string value() const { return {qt.bytesData(this), static_cast<std::size_t>(qt.bytesSize(this))}; }
};

struct Text
{
    void* data = nullptr;
    explicit Text(std::wstring_view value) { qt.newText(this, value.data(), static_cast<int>(value.size())); }
    Text(const Text&) = delete;
    ~Text() { qt.freeText(this); }
};

struct Variant
{
    alignas(void*) char data[32];
    Variant() { qt.emptyVariant(this); }
    explicit Variant(const Bytes& value) { qt.bytesVariant(this, &value); }
    Variant(const Variant&) = delete;
    ~Variant() { qt.freeVariant(this); }
};

struct Settings
{
    alignas(void*) char data[32];
    Settings() { qt.openSettings(this, nullptr); }
    Settings(const Settings&) = delete;
    ~Settings() { qt.closeSettings(this); }
};

struct Buffer
{
    alignas(void*) char data[64];
    explicit Buffer(Bytes& target)
    {
        constexpr int writeOnly = 2;
        qt.newBuffer(this, &target, nullptr);
        qt.openBuffer(this, writeOnly);
    }
    Buffer(const Buffer&) = delete;
    ~Buffer() { qt.freeBuffer(this); }
};

static std::optional<std::string> readKey(const std::wstring& key)
{
    Settings settings;
    Text name(key);
    Variant missing;
    alignas(Variant) char found[sizeof(Variant)];
    qt.readSetting(&settings, found, &name, &missing);
    Bytes bytes;
    qt.variantBytes(found, &bytes);
    qt.freeVariant(found);
    auto value = bytes.value();
    return value.empty() ? std::nullopt : std::optional(std::move(value));
}

static std::wstring docksFolder()
{
    const auto revision = readKey(L"LayoutSettings/Docking/Revision");
    return revision ? L"LayoutSettings/Docking/" + std::wstring(revision->begin(), revision->end()) : L"";
}

static std::wstring keyOf(Part part)
{
    if (part == Geometry)
        return L"LayoutSettings/window_geometry_ribbon" + instance;
    if (part == Toolbars)
        return L"LayoutSettings/window_state_beta_ribbon" + instance;
    const auto folder = docksFolder();
    return folder.empty() ? folder : folder + L"/" + std::wstring(mode.begin(), mode.end());
}

static bool isMainWindow(const void* object)
{
    return qt.inherits(object, "RBX::Studio::MainWindow") && qt.inherits(object, "QMainWindow");
}

static bool isDockPart(const void* object)
{
    for (const char* type : {"Qtitan::DockWidgetPanel", "Qtitan::DockWindowBase", "Qtitan::DockAreaTabBar", "QToolBar", "QDockWidget"})
        if (qt.inherits(object, type))
            return !qt.inherits(object, "Qtitan::DockDocumentPanel")
                && !qt.inherits(object, "Qtitan::DockDocumentAreaTabBar");
    return false;
}

static void report(HWND target, int status)
{
    SetPropW(target, L"ReniumLayout", reinterpret_cast<HANDLE>(static_cast<INT_PTR>(status)));
}

static void watch(HWND main)
{
    if (!main || main == window)
        return;
    window = main;
    report(window, kKept);
}

static void* mainWidget()
{
    return qt.findWidget(reinterpret_cast<std::uintptr_t>(window));
}

static void* dockManager()
{
    std::vector<void*> objects;
    if (void* main = mainWidget())
        objects.push_back(main);
    for (std::size_t at = 0; at < objects.size(); ++at)
    {
        if (qt.inherits(objects[at], "Qtitan::DockPanelManager"))
        {
            readsDocks = true;
            return objects[at];
        }
        const QtObjects* children = *qt.children(objects[at]);
        objects.insert(objects.end(), children->items + children->begin, children->items + children->end);
    }
    return nullptr;
}

// In what Qt's saveGeometry writes: a big-endian frame, inclusive of its last
// pixels, and whether the window was maximized.
constexpr std::size_t kSavedFrame = 8, kSavedMaximized = 44;
constexpr char kMaximized = 2;

// Qt shifts a frame down to keep its title bar on screen, so only sizes count.
static bool fillsWorkArea(LONG width, LONG height, const MONITORINFO& monitor, double scale)
{
    const RECT& work = monitor.rcWork;
    return std::abs(width - (work.right - work.left) / scale) <= 1
        && std::abs(height - (work.bottom - work.top) / scale) <= 1;
}

static bool fillsWorkArea(HWND target)
{
    RECT rect{};
    MONITORINFO monitor{sizeof(monitor)};
    return GetWindowRect(target, &rect)
        && GetMonitorInfoW(MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST), &monitor)
        && fillsWorkArea(rect.right - rect.left, rect.bottom - rect.top, monitor, 1);
}

static bool savedFrameFills(const wchar_t* saved, const MONITORINFO& monitor, double scale)
{
    LONG frame[4]{};
    for (std::size_t at = 0; at < sizeof(frame); ++at)
        frame[at / 4] = static_cast<LONG>(static_cast<ULONG>(frame[at / 4]) << 8 | (saved[kSavedFrame + at] & 0xFF));
    return fillsWorkArea(frame[2] - frame[0] + 1, frame[3] - frame[1] + 1, monitor, scale);
}

// A Studio can save its maximized window as a normal one of that size. Each
// one that opens later would then stay so, and save it again.
static void repairSavedFrame()
{
    constexpr wchar_t kKey[] = L"Software\\Roblox\\RobloxStudio\\LayoutSettings", kName[] = L"window_geometry_ribbon";
    constexpr std::wstring_view kPrefix = L"@ByteArray(";
    wchar_t data[128]{};
    DWORD size = sizeof(data);
    if (RegGetValueW(HKEY_CURRENT_USER, kKey, kName, RRF_RT_REG_BINARY, nullptr, data, &size) != ERROR_SUCCESS
        || size / sizeof(wchar_t) <= kPrefix.size() + kSavedMaximized || !std::wstring_view(data).starts_with(kPrefix))
        return;
    wchar_t* saved = data + kPrefix.size();
    if (saved[kSavedMaximized] & kMaximized)
        return;
    std::pair<const wchar_t*, bool> wanted{saved, false};
    EnumDisplayMonitors(
        nullptr,
        nullptr,
        [](HMONITOR handle, HDC, LPRECT, LPARAM value) -> BOOL {
            auto& [frame, fills] = *reinterpret_cast<decltype(wanted)*>(value);
            MONITORINFO monitor{sizeof(monitor)};
            UINT dpi = USER_DEFAULT_SCREEN_DPI, vertical = dpi;
            GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &dpi, &vertical);
            fills = GetMonitorInfoW(handle, &monitor)
                && savedFrameFills(frame, monitor, static_cast<double>(dpi) / USER_DEFAULT_SCREEN_DPI);
            return !fills;
        },
        reinterpret_cast<LPARAM>(&wanted));
    if (!wanted.second)
        return;
    saved[kSavedMaximized] |= kMaximized;
    RegSetKeyValueW(HKEY_CURRENT_USER, kKey, kName, REG_BINARY, data, size);
}

static bool showsPlace()
{
    wchar_t title[1024]{};
    GetWindowTextW(window, title, ARRAYSIZE(title));
    return !instance.empty() || std::wcsstr(title, L" - Roblox Studio");
}

struct StudioKeeper : Keeper
{
    std::optional<std::string> stored(Part part) override
    {
        const auto key = keyOf(part);
        return key.empty() ? std::nullopt : readKey(key);
    }

    std::optional<std::string> current(Part part) override
    {
        void* main = mainWidget();
        if (!main || IsIconic(window) || !IsWindowVisible(window) || (part != Geometry && !showsPlace()))
            return std::nullopt;
        if (part == Docks)
        {
            void* manager = dockManager();
            report(window, readsDocks ? kKept : kDocksNeed);
            Bytes layout("");
            Buffer device(layout);
            return manager && qt.saveDocks(manager, &device) ? std::optional(layout.value()) : std::nullopt;
        }
        Bytes layout;
        if (part == Geometry)
            qt.saveGeometry(main, &layout);
        else
            qt.saveToolbars(main, &layout, 0);
        auto value = layout.value();
        if (part == Geometry && value.size() > kSavedMaximized && (IsZoomed(window) || fillsWorkArea(window)))
            value[kSavedMaximized] |= kMaximized;
        return value;
    }

    void store(Part part, const std::string& value) override
    {
        const auto key = keyOf(part);
        if (key.empty())
            return;
        Settings settings;
        const Text name(key);
        const Bytes bytes(value);
        const Variant variant(bytes);
        studio.writeSetting(&settings, &name, &variant);
    }
};
static auto& keeper = *new StudioKeeper;

static bool reniumChanging()
{
    const auto marked = static_cast<DWORD>(reinterpret_cast<ULONG_PTR>(GetPropW(window, L"ReniumSettingsChange")));
    return marked && GetTickCount() - marked <= kReniumMs;
}

static void CALLBACK saveWhenQuiet(HWND, UINT, UINT_PTR, DWORD);

static void waitForQuiet(UINT wait = kQuietMs)
{
    timer = SetTimer(nullptr, timer, wait, saveWhenQuiet);
}

static void CALLBACK saveWhenQuiet(HWND, UINT, UINT_PTR, DWORD)
{
    if (GetAsyncKeyState(VK_LBUTTON) & 0x8000)
        return waitForQuiet();
    KillTimer(nullptr, timer);
    timer = 0;
    std::uint64_t wait = 0;
    for (Part part : parts)
        if (const auto more = keeper.settle(part, GetTickCount64()))
            wait = more;
    if (wait)
        waitForQuiet(static_cast<UINT>(wait));
}

static LRESULT CALLBACK watchInput(int code, WPARAM removed, LPARAM parameter)
{
    const auto& message = *reinterpret_cast<const MSG*>(parameter);
    if (code == HC_ACTION && removed == PM_REMOVE)
        switch (message.message)
        {
        case WM_LBUTTONDOWN:
        case WM_LBUTTONUP:
        case WM_LBUTTONDBLCLK:
        case WM_NCLBUTTONDOWN:
        case WM_NCLBUTTONUP:
        case WM_NCLBUTTONDBLCLK:
        case WM_POINTERDOWN:
        case WM_POINTERUP:
        case WM_NCPOINTERDOWN:
        case WM_NCPOINTERUP:
            keeper.pressedAt = inputAt = GetTickCount64();
            break;
        case WM_MOUSEMOVE:
            if (!message.wParam)
                break;
            [[fallthrough]];
        case WM_KEYDOWN:
        case WM_SYSKEYDOWN:
        case WM_MOUSEWHEEL:
            inputAt = GetTickCount64();
        }
    return CallNextHookEx(nullptr, code, removed, parameter);
}

static void observe(void* receiver, const void* event)
{
    enum
    {
        MouseRelease = 3,
        Move = 13,
        Resize = 14,
        Show = 17,
        Hide = 18,
        Close = 19,
        ParentChange = 21,
        WindowStateChange = 105,
        Shortcut = 117,
    };
    const ULONGLONG now = GetTickCount64();
    switch (qt.eventType(event))
    {
    case Shortcut:
        if (now - inputAt <= kInputMs)
            keeper.pressedAt = now;
        return;
    case Close:
        if (isMainWindow(receiver))
            keeper.switching(now);
        return;
    case MouseRelease:
    case Move:
    case Resize:
    case Show:
    case Hide:
    case ParentChange:
    case WindowStateChange:
        break;
    default:
        return;
    }
    const bool main = isMainWindow(receiver);
    if (!main && !isDockPart(receiver))
        return;
    if (main)
        watch(reinterpret_cast<HWND>(qt.windowOf(receiver)));
    if (IsIconic(window))
        return;
    LASTINPUTINFO input{sizeof(input)};
    const bool foreground = holdsForeground();
    const bool held = foreground
        && ((GetAsyncKeyState(VK_LBUTTON) | GetAsyncKeyState(VK_LWIN) | GetAsyncKeyState(VK_RWIN)) & 0x8000);
    const bool active = foreground && GetLastInputInfo(&input) && GetTickCount() - input.dwTime <= kInputMs;
    const bool clicked = keeper.pressed(now) && !reniumChanging();
    for (Part part : parts)
        if (main == (part == Geometry))
            keeper.changed(part, now, held, clicked, active);
    waitForQuiet();
}

static bool mayWrite(const std::wstring& key)
{
    const ULONGLONG now = GetTickCount64();
    for (std::wstring_view simulated : {L"rbxLastEmulatedDeviceId", L"preferredDeviceId", L"rbxDeviceSimulatorToolbar", L"rbxEmulationDeviceOrientationMode"})
        if (key.find(simulated) != key.npos)
            return keeper.pressed(now) && !reniumChanging();
    const bool toolbars = key == keyOf(Toolbars);
    const bool docks = key.starts_with(L"LayoutSettings/Docking/") && !key.ends_with(L"/Revision");
    if (!window || !(toolbars || docks || key == keyOf(Geometry)) || (docks && !readsDocks && !dockManager()))
        return true;
    if (toolbars)
        keeper.switching(now);
    return !readKey(key);
}

static bool onNotify(void* application, void* receiver, void* event)
{
    if (GetCurrentThreadId() == uiThread)
        observe(receiver, event);
    return studio.notify(application, receiver, event);
}

static void onWriteSetting(void* settings, const void* key, const void* value)
{
    if (GetCurrentThreadId() != uiThread
        || mayWrite({qt.textData(key), static_cast<std::size_t>(qt.textSize(key))}))
        studio.writeSetting(settings, key, value);
}

static bool onLoadDocks(void* manager, void* device)
{
    const bool loaded = studio.loadDocks(manager, device);
    keeper.restored(GetTickCount64());
    waitForQuiet();
    return loaded;
}

static bool isSettingsFile(const std::filesystem::path& path)
{
    const auto name = path.filename().wstring();
    return (name.starts_with(L"GlobalSettings_") || name.starts_with(L"GlobalBasicSettings_")) && name.ends_with(L".xml");
}

static std::string readFile(const std::filesystem::path& path)
{
    std::ifstream file(path, std::ios::binary);
    return {std::istreambuf_iterator<char>(file), {}};
}

static BOOL saveSettings(LPCWSTR written, LPCWSTR target, DWORD flags)
{
    auto& file = settingsFiles[std::filesystem::path(target).filename().wstring()];
    auto own = readFile(written);
    const auto disk = readFile(target);
    BOOL saved = FALSE;
    if (file.last.empty() || own.empty() || disk.empty())
        saved = studio.moveFile(written, target, flags);
    else
    {
        const bool renium = reniumChanging();
        const auto merged = mergeSettings(file.last, own, disk, [&](std::string_view owner) {
            return instance.empty()
                || (inputAt && inputAt + kInputMs > file.savedAt
                    && !(renium && (owner == "RenderSettings" || owner == "NetworkSettings")));
        });
        if (merged)
        {
            std::ofstream output(written, std::ios::binary);
            output << *merged;
            output.close();
            saved = output && studio.moveFile(written, target, flags);
        }
        else
            saved = DeleteFileW(written);
    }
    if (saved)
        file = {std::move(own), GetTickCount64()};
    return saved;
}

static BOOL WINAPI onMoveFile(LPCWSTR from, LPCWSTR to, DWORD flags)
{
    if (!from || !to || !isSettingsFile(to))
        return studio.moveFile(from, to, flags);
    static const HANDLE turn = CreateMutexW(nullptr, FALSE, L"Local\\ReniumStudioSettings");
    const DWORD waited = WaitForSingleObject(turn, 1000);
    if (waited != WAIT_OBJECT_0 && waited != WAIT_ABANDONED)
        return studio.moveFile(from, to, flags);
    const BOOL saved = saveSettings(from, to, flags);
    const DWORD error = GetLastError();
    ReleaseMutex(turn);
    SetLastError(error);
    return saved;
}

static const Need needs[] = {
    {"Qt5Widgets.dll", "?notify@QApplication@@UEAA_NPEAVQObject@@PEAVQEvent@@@Z", &studio.notify, reinterpret_cast<void*>(onNotify)},
    {"Qt5Core.dll", "?setValue@QSettings@@QEAAXAEBVQString@@AEBVQVariant@@@Z", &studio.writeSetting, reinterpret_cast<void*>(onWriteSetting)},
    {"QtitanDocking.dll", "?loadStateFromDevice@DockPanelManager@Qtitan@@QEAA_NPEAVQIODevice@@@Z", &studio.loadDocks, reinterpret_cast<void*>(onLoadDocks)},
    {"KERNEL32.dll", "MoveFileExW", &studio.moveFile, reinterpret_cast<void*>(onMoveFile)},
    {"Qt5Core.dll", "??0QSettings@@QEAA@PEAVQObject@@@Z", &qt.openSettings},
    {"Qt5Core.dll", "??1QSettings@@UEAA@XZ", &qt.closeSettings},
    {"Qt5Core.dll", "?value@QSettings@@QEBA?AVQVariant@@AEBVQString@@AEBV2@@Z", &qt.readSetting},
    {"Qt5Core.dll", "??0QVariant@@QEAA@XZ", &qt.emptyVariant},
    {"Qt5Core.dll", "??0QVariant@@QEAA@AEBVQByteArray@@@Z", &qt.bytesVariant},
    {"Qt5Core.dll", "??1QVariant@@QEAA@XZ", &qt.freeVariant},
    {"Qt5Core.dll", "?toByteArray@QVariant@@QEBA?AVQByteArray@@XZ", &qt.variantBytes},
    {"Qt5Core.dll", "??0QString@@QEAA@PEBVQChar@@H@Z", &qt.newText},
    {"Qt5Core.dll", "??1QString@@QEAA@XZ", &qt.freeText},
    {"Qt5Core.dll", "?size@QString@@QEBAHXZ", &qt.textSize},
    {"Qt5Core.dll", "?constData@QString@@QEBAPEBVQChar@@XZ", &qt.textData},
    {"Qt5Core.dll", "??0QByteArray@@QEAA@PEBDH@Z", &qt.newBytes},
    {"Qt5Core.dll", "??1QByteArray@@QEAA@XZ", &qt.freeBytes},
    {"Qt5Core.dll", "?size@QByteArray@@QEBAHXZ", &qt.bytesSize},
    {"Qt5Core.dll", "?constData@QByteArray@@QEBAPEBDXZ", &qt.bytesData},
    {"Qt5Core.dll", "??0QBuffer@@QEAA@PEAVQByteArray@@PEAVQObject@@@Z", &qt.newBuffer},
    {"Qt5Core.dll", "??1QBuffer@@UEAA@XZ", &qt.freeBuffer},
    {"Qt5Core.dll", "?open@QBuffer@@UEAA_NV?$QFlags@W4OpenModeFlag@QIODevice@@@@@Z", &qt.openBuffer},
    {"Qt5Core.dll", "?type@QEvent@@QEBA?AW4Type@1@XZ", &qt.eventType},
    {"Qt5Core.dll", "?inherits@QObject@@QEBA_NPEBD@Z", &qt.inherits},
    {"Qt5Core.dll", "?children@QObject@@QEBAAEBV?$QList@PEAVQObject@@@@XZ", &qt.children},
    {"Qt5Widgets.dll", "?find@QWidget@@SAPEAV1@_K@Z", &qt.findWidget},
    {"Qt5Widgets.dll", "?internalWinId@QWidget@@QEBA_KXZ", &qt.windowOf},
    {"Qt5Widgets.dll", "?saveGeometry@QWidget@@QEBA?AVQByteArray@@XZ", &qt.saveGeometry},
    {"Qt5Widgets.dll", "?saveState@QMainWindow@@QEBA?AVQByteArray@@H@Z", &qt.saveToolbars},
    {"QtitanDocking.dll", "?saveStateToDevice@DockPanelManager@Qtitan@@QEAA_NPEAVQIODevice@@@Z", &qt.saveDocks},
    {"Qt5Core.dll", "?instance@QCoreApplication@@SAPEAV1@XZ", &qt.application},
    {"Qt5Gui.dll", "?applicationState@QGuiApplication@@SA?AW4ApplicationState@Qt@@XZ", &qt.applicationState},
    {"Qt5Gui.dll", "?applicationStateChanged@QGuiApplication@@QEAAXW4ApplicationState@Qt@@@Z", &qt.stateChanged},
    {"Qt5Gui.dll", "?staticMetaObject@QGuiApplication@@2UQMetaObject@@B", &qt.applicationClass},
    {"Qt5Core.dll", "?connectImpl@QObject@@CA?AVConnection@QMetaObject@@PEBV1@PEAPEAX01PEAVQSlotObjectBase@QtPrivate@@W4ConnectionType@Qt@@PEBHPEBU3@@Z", &qt.connect},
};

// Whichever library it is imported from: Windows spreads its functions over several.
static void** importSlot(HMODULE importer, const char* name)
{
    auto* image = reinterpret_cast<BYTE*>(importer);
    const auto* header = reinterpret_cast<const IMAGE_NT_HEADERS*>(image + reinterpret_cast<const IMAGE_DOS_HEADER*>(image)->e_lfanew);
    const auto imports = header->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT].VirtualAddress;
    if (!imports)
        return nullptr;
    for (auto* dll = reinterpret_cast<const IMAGE_IMPORT_DESCRIPTOR*>(image + imports); dll->Name; ++dll)
    {
        if (!dll->OriginalFirstThunk)
            continue;
        auto* slot = reinterpret_cast<void**>(image + dll->FirstThunk);
        const auto library = GetModuleHandleA(reinterpret_cast<const char*>(image + dll->Name));
        for (auto* entry = reinterpret_cast<const IMAGE_THUNK_DATA*>(image + dll->OriginalFirstThunk); entry->u1.AddressOfData; ++entry, ++slot)
            if (IMAGE_SNAP_BY_ORDINAL(entry->u1.Ordinal)
                    ? *slot == reinterpret_cast<void*>(GetProcAddress(library, name))
                    : !std::strcmp(reinterpret_cast<const IMAGE_IMPORT_BY_NAME*>(image + entry->u1.AddressOfData)->Name, name))
                return slot;
    }
    return nullptr;
}

static bool replaceImport(void** slot, void* hook)
{
    DWORD access = 0;
    if (!slot || !VirtualProtect(slot, sizeof(*slot), PAGE_READWRITE, &access))
        return false;
    InterlockedExchangePointer(slot, hook);
    VirtualProtect(slot, sizeof(*slot), access, &access);
    return true;
}

static void readCommandLine()
{
    int count = 0;
    LPWSTR* arguments = CommandLineToArgvW(GetCommandLineW(), &count);
    for (int at = 0; at + 1 < count; ++at)
    {
        const std::wstring_view name = arguments[at], value = arguments[at + 1];
        if (name == L"-instanceId")
            instance = L"_" + std::wstring(value);
        else if (name == L"-task" && value == L"StartServer")
            mode = "pserv_";
        else if (name == L"-task" && (value == L"StartClient" || value == L"StartTeamTest"))
            mode = "play_";
    }
    LocalFree(arguments);
    keeper.ownPanels = "ID=\"" + mode;
}

static int load()
{
    static int status = 0;
    if (status)
        return status;
    for (int at = 0; at < ARRAYSIZE(needs); ++at)
    {
        const Need& need = needs[at];
        const HMODULE module = GetModuleHandleA(need.module);
        void* address = module ? reinterpret_cast<void*>(GetProcAddress(module, need.name)) : nullptr;
        void** slot = need.hook ? importSlot(GetModuleHandleW(nullptr), need.name) : &address;
        if (!address || !slot)
            return status = kFirstNeed + at;
        *static_cast<void**>(need.address) = *slot;
    }
    return status = kKept;
}

static void install()
{
    if (uiThread || load() != kKept)
        return;
    readCommandLine();
    wchar_t local[MAX_PATH]{};
    GetEnvironmentVariableW(L"LOCALAPPDATA", local, ARRAYSIZE(local));
    std::error_code error;
    for (const auto& file : std::filesystem::directory_iterator(std::filesystem::path(local) / L"Roblox", error))
        if (isSettingsFile(file.path()))
            settingsFiles[file.path().filename().wstring()] = {readFile(file.path())};
    uiThread = GetCurrentThreadId();
    SetWindowsHookExW(WH_GETMESSAGE, watchInput, nullptr, uiThread);
    for (const Need& need : needs)
        if (need.hook && !replaceImport(importSlot(GetModuleHandleW(nullptr), need.name), need.hook))
            return;
}

static bool savedBeforeStart(Part part)
{
    auto path = L"Software/Roblox/RobloxStudio/" + (part == Docks ? docksFolder() : L"LayoutSettings");
    for (auto& letter : path)
        if (letter == L'/')
            letter = L'\\';
    HKEY key = nullptr;
    FILETIME written{}, started{}, ignored{};
    if (RegOpenKeyExW(HKEY_CURRENT_USER, path.c_str(), 0, KEY_QUERY_VALUE, &key) != ERROR_SUCCESS)
        return true;
    RegQueryInfoKeyW(key, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, &written);
    RegCloseKey(key);
    return GetProcessTimes(GetCurrentProcess(), &started, &ignored, &ignored, &ignored)
        && CompareFileTime(&written, &started) < 0;
}

static void attach(HWND target)
{
    if (const int status = load(); status != kKept)
        return report(target, status);
    if (uiThread)
        return;
    EnumThreadWindows(
        GetCurrentThreadId(),
        [](HWND handle, LPARAM) -> BOOL {
            void* widget = qt.findWidget(reinterpret_cast<std::uintptr_t>(handle));
            if (!widget || !isMainWindow(widget))
                return TRUE;
            watch(handle);
            return FALSE;
        },
        0);
    if (!window)
        return;
    install();
    const ULONGLONG now = inputAt = GetTickCount64();
    for (Part part : parts)
        keeper.attached(part, savedBeforeStart(part), now);
    waitForQuiet();
}
}
