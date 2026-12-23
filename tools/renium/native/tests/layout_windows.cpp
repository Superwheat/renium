#include "../renium_layout_windows.h"

#include <cstdio>

using namespace renium_layout;

static bool holdsForeground() { return false; }

static int failures = 0;
static void check(bool passed, const char* name)
{
    if (passed)
        return;
    std::fprintf(stderr, "layout: %s\n", name);
    ++failures;
}

struct Window : Keeper
{
    static inline std::map<Part, std::string> disk;
    static inline int writes = 0;
    std::map<Part, std::string> shown;

    explicit Window(std::map<Part, std::string> layout, std::uint64_t now = 1000)
        : shown(layout)
    {
        ownPanels = "ID=\"edit_";
        restored(now);
        for (Part part : parts)
            changed(part, now, false, false, false);
        settle(now + 400);
    }
    static std::optional<std::string> find(const std::map<Part, std::string>& layout, Part part)
    {
        const auto found = layout.find(part);
        return found == layout.end() ? std::nullopt : std::optional(found->second);
    }
    std::optional<std::string> stored(Part part) override { return find(disk, part); }
    std::optional<std::string> current(Part part) override { return find(shown, part); }
    void store(Part part, const std::string& value) override
    {
        disk[part] = value;
        ++writes;
    }
    using Keeper::settle;
    std::uint64_t settle(std::uint64_t now)
    {
        std::uint64_t wait = 0;
        for (Part part : parts)
            wait += Keeper::settle(part, now);
        return wait;
    }
    void set(Part part, std::string value, std::uint64_t now, bool held = false, bool active = false)
    {
        shown[part] = std::move(value);
        changed(part, now, held, pressed(now), active);
    }
    void click(std::uint64_t now) { pressedAt = now; }
};

static std::string docks(std::initializer_list<const char*> panels, const char* size = "300")
{
    std::string layout = "<Docks Size=\"" + std::string(size) + "\">";
    for (const char* panel : panels)
        layout += "<Panel ID=\"" + std::string(panel) + "\"><Layouts></Layouts></Panel>";
    return layout;
}

static const auto edit = docks({"output", "rplg_explorer", "edit_toolbox"});
static const auto wide = docks({"output", "rplg_explorer", "edit_toolbox"}, "450");
static const auto playing = docks({"output", "rplg_explorer"});
static const auto playingWide = docks({"output", "rplg_explorer"}, "450");

static void reset(std::map<Part, std::string> layout)
{
    Window::disk = std::move(layout);
    Window::writes = 0;
}

static void userChanges()
{
    reset({{Geometry, "old"}, {Toolbars, "bars"}, {Docks, edit}});
    Window studio(Window::disk);
    check(Window::writes == 0, "opening writes nothing");

    studio.click(100000);
    studio.set(Geometry, "dragging", 100100, true);
    studio.set(Geometry, "dragged", 105000, true);
    studio.settle(105400);
    check(Window::writes == 1 && Window::disk[Geometry] == "dragged", "a drag is saved once with its last value");

    studio.click(110000);
    studio.set(Docks, edit, 110010);
    studio.settle(110400);
    check(Window::writes == 1, "a click that changes nothing writes nothing");

    studio.set(Geometry, "snapped", 120000, false, true);
    studio.settle(120400);
    check(Window::disk[Geometry] == "snapped", "a size set with a shortcut or the snap menu is saved");

    studio.click(130000);
    studio.set(Docks, wide, 130010);
    studio.settle(130400);
    check(Window::disk[Docks] == wide, "a panel change is saved");

    studio.shown.erase(Geometry);
    studio.changed(Geometry, 140000, true, true, true);
    studio.settle(140400);
    studio.set(Geometry, "restored larger", 150000, true);
    studio.settle(150400);
    check(Window::disk[Geometry] == "restored larger", "a window that cannot be read keeps its change until it can");
}

static void otherChanges()
{
    reset({{Geometry, "his"}, {Toolbars, "bars"}, {Docks, edit}});
    Window studio(Window::disk);
    studio.set(Geometry, "capture size", 100000);
    studio.set(Docks, wide, 100000, false, true);
    studio.settle(100400);
    studio.click(110000);
    studio.changed(Geometry, 110010, false, true, true);
    studio.changed(Docks, 110010, false, true, true);
    studio.settle(110400);
    studio.switching(120000);
    check(Window::writes == 0, "changes made by a tool are never saved, also not by a later click or by closing");
}

static void severalWindows()
{
    reset({{Geometry, "first"}, {Toolbars, "first"}, {Docks, edit}});
    Window studio(Window::disk);
    reset({{Geometry, "newer"}, {Toolbars, "newer"}, {Docks, wide}});
    studio.click(100000);
    studio.switching(100010);
    studio.set(Docks, playing, 100020);
    studio.set(Toolbars, "closing", 100020);
    studio.settle(100420);
    check(Window::writes == 0, "closing an unchanged window keeps the newer layout of another one");

    studio.click(110000);
    studio.changed(Geometry, 110010, false, true, true);
    studio.settle(110400);
    check(Window::writes == 0, "so does a click in it");

    studio.click(120000);
    studio.set(Toolbars, "half closed", 120100);
    studio.switching(120120);
    check(Window::writes == 0, "the click that closes the place is not a layout change");

    studio.set(Geometry, "moved", 130000, true);
    studio.switching(130050);
    check(Window::writes == 1 && Window::disk[Geometry] == "moved", "a change right before closing is saved");

    studio.shown[Docks] = edit;
    studio.settle(140000);
    studio.click(150000);
    studio.set(Docks, wide + " ", 150100);
    studio.click(150300);
    studio.switching(150350);
    check(Window::disk[Docks] == wide + " ", "a panel change right before Play is saved");
}

static void playInTheSameWindow()
{
    reset({{Docks, edit}});
    Window studio({{Docks, edit}});
    studio.click(100000);
    studio.switching(100050);
    studio.click(103000);
    studio.set(Docks, playing, 103300);
    studio.settle(103700);
    studio.click(110000);
    studio.set(Docks, playingWide, 110100, true);
    studio.settle(110500);
    check(Window::writes == 0, "a layout without the Edit panels is not saved during Play");
    studio.click(120000);
    studio.switching(120050);
    studio.set(Docks, wide, 120080);
    studio.settle(120480);
    check(Window::disk[Docks] == wide, "a panel moved during Play is saved when Play stops");

    reset({{Docks, edit}});
    Window untouched({{Docks, edit}});
    untouched.click(100000);
    untouched.switching(100050);
    untouched.set(Docks, playing, 103300);
    untouched.settle(103700);
    untouched.click(120000);
    untouched.switching(120050);
    untouched.set(Docks, wide, 120080);
    untouched.settle(120480);
    check(Window::writes == 0, "what Studio rearranges around Play is not saved");
}

static void loadingPanels()
{
    reset({{Docks, edit}});
    Window studio({{Docks, docks({"edit_toolbox"})}});
    studio.click(3000);
    studio.set(Docks, docks({"edit_toolbox"}, "450"), 3100);
    const auto wait = studio.settle(3500);
    check(Window::writes == 0 && wait == 1000 + kOpeningMs - 3500, "a half-built layout waits for its panels");
    studio.set(Docks, wide, 7000);
    studio.settle(7400);
    check(Window::disk[Docks] == wide, "his change is saved once they are there");

    reset({{Docks, wide}});
    Window without({{Docks, docks({"edit_toolbox"})}});
    without.click(3000);
    without.set(Docks, docks({"edit_toolbox"}, "450"), 3100);
    without.settle(3500);
    check(without.settle(1000 + kOpeningMs) == 0 && Window::writes == 1, "a removed panel does not hold it forever");
}

static void lateConnection()
{
    const auto connect = [](bool newest) {
        Window studio({});
        studio.shown = {{Geometry, "moved before Renium connected"}, {Docks, wide}};
        for (Part part : parts)
            studio.attached(part, newest, 100000);
        return studio;
    };
    reset({{Geometry, "at start"}, {Docks, edit}});
    connect(true).settle(100400);
    check(Window::disk[Geometry] == "moved before Renium connected" && Window::disk[Docks] == wide, "earlier changes are kept");

    reset({{Geometry, "saved by a newer window"}, {Docks, edit}});
    auto older = connect(false);
    older.click(110000);
    older.changed(Geometry, 110010, false, true, true);
    older.settle(110400);
    check(Window::writes == 0, "an older window is not saved");

    auto newest = connect(true);
    Window::disk[Geometry] = "changed in another window since";
    newest.settle(100400);
    check(Window::disk[Geometry] == "changed in another window since", "a guess does not replace a newer layout");
}

static std::string settings(const char* theme, const char* font, const char* quality, const char* referent)
{
    return "<roblox>\n<Item class=\"Studio\" referent=\"" + std::string(referent) + "\">\n<token name=\"Theme\">" + theme
        + "</token>\n<QFont name=\"Font\"><Family><url>" + font + "</url></Family></QFont>\n<string name=\"Empty\"/></Item>\n"
        + "<Item class=\"RenderSettings\"><token name=\"Theme\">" + quality + "</token></Item>\n</roblox>";
}

static void settingsFilesOnDisk()
{
    const auto folder = std::filesystem::temp_directory_path() / ("renium-layout-" + std::to_string(GetCurrentProcessId()));
    std::filesystem::create_directories(folder);
    const auto target = folder / "GlobalSettings_13.xml";
    const auto written = folder / "GlobalSettings_13.xml.{3F2504E0-4F89-11D3-9A0C-0305E82C3301}.tmp";
    const auto save = [&](const std::string& value, bool input) {
        if (input)
            inputAt = GetTickCount64();
        else
            settingsFiles[target.filename().wstring()].savedAt = inputAt + kInputMs;
        std::ofstream(written, std::ios::binary) << value;
        check(onMoveFile(written.c_str(), target.c_str(), MOVEFILE_REPLACE_EXISTING), "Studio's save succeeds");
        check(!std::filesystem::exists(written), "no temporary file is left");
        return readFile(target);
    };
    studio.moveFile = MoveFileExW;
    const auto start = settings("0", "Arial", "1", "A");
    std::ofstream(target, std::ios::binary) << start;
    settingsFiles[target.filename().wstring()].last = start;

    const auto newer = settings("1", "Arial", "1", "B");
    std::ofstream(target, std::ios::binary) << newer;
    check(save(start, false) == newer, "closing an unchanged Studio keeps a newer file");
    const auto both = settings("1", "Consolas", "1", "C");
    check(save(settings("0", "Consolas", "1", "C"), true) == both, "his change joins a setting changed in another Studio");
    check(save(settings("0", "Consolas", "1", "D"), true) == both, "input without a change writes nothing");
    check(save(settings("0", "Consolas", "2", "D"), false) == settings("1", "Consolas", "2", "D"), "a quality set in Edit reaches the next test window");
    check(save(settings("0", "Consolas", "1", "D"), false) == settings("1", "Consolas", "1", "D"), "and is restored there");

    instance = L"_StudioPlayer_0";
    check(save(settings("3", "Consolas", "1", "D"), false) == settings("1", "Consolas", "1", "D"), "a setting changed by a test is not saved");
    check(save(settings("3", "Consolas", "1", "D"), true) == settings("1", "Consolas", "1", "D"), "it is not saved later either");
    check(save(settings("2", "Consolas", "1", "E"), true) == settings("2", "Consolas", "1", "E"), "his change in a test window is saved");

    window = CreateWindowExW(0, L"STATIC", nullptr, 0, 0, 0, 0, 0, HWND_MESSAGE, nullptr, nullptr, nullptr);
    check(!reniumChanging(), "Renium changes nothing yet");
    SetPropW(window, L"ReniumSettingsChange", reinterpret_cast<HANDLE>(static_cast<ULONG_PTR>(GetTickCount())));
    check(save(settings("4", "Consolas", "21", "F"), true) == settings("4", "Consolas", "1", "F"), "a quality Renium sets for one test window is not saved with it");
    keeper.pressedAt = GetTickCount64();
    check(!mayWrite(L"rbxDeviceSimulatorToolbarHidden"), "nor is a device simulated by Renium");
    RemovePropW(window, L"ReniumSettingsChange");
    check(mayWrite(L"rbxDeviceSimulatorToolbarHidden"), "a device he picks is saved");
    keeper.pressedAt = GetTickCount64() - kClickMs - 100;
    check(!mayWrite(L"preferredDeviceId"), "a device picked by a script is not saved");
    DestroyWindow(window);
    window = nullptr;

    instance.clear();
    std::filesystem::remove(target);
    check(save(start, false) == start, "the first settings file is written as Studio made it");
    std::filesystem::remove_all(folder);
}

static void input()
{
    const auto receive = [](UINT message, WPARAM parameter, WPARAM removed = PM_REMOVE) {
        inputAt = keeper.pressedAt = 0;
        MSG received{nullptr, message, parameter};
        watchInput(HC_ACTION, removed, reinterpret_cast<LPARAM>(&received));
        return std::pair(inputAt != 0, keeper.pressedAt != 0);
    };
    check(receive(WM_NCLBUTTONDOWN, HTCAPTION) == std::pair(true, true), "a press on the frame is his");
    check(receive(WM_LBUTTONUP, 0) == std::pair(true, true), "a click is his");
    check(receive(WM_LBUTTONUP, 0, PM_NOREMOVE) == std::pair(false, false), "a message Studio only looks at does not count");
    check(receive(WM_KEYDOWN, 'W') == std::pair(true, false), "typing is input but no click");
    check(receive(WM_MOUSEMOVE, MK_LBUTTON) == std::pair(true, false), "dragging a slider is input");
    check(receive(WM_MOUSEMOVE, 0) == std::pair(false, false), "moving the mouse is not");
}

int main()
{
    userChanges();
    otherChanges();
    severalWindows();
    playInTheSameWindow();
    loadingPanels();
    lateConnection();
    settingsFilesOnDisk();
    input();
    void** slot = importSlot(GetModuleHandleW(nullptr), "KERNEL32.dll", "MoveFileExW");
    check(slot && *slot == reinterpret_cast<void*>(GetProcAddress(GetModuleHandleW(L"kernel32.dll"), "MoveFileExW")), "imports are found by name");
    install();
    check(load() >= kFirstNeed && !uiThread && *slot != reinterpret_cast<void*>(onMoveFile), "a program without Studio's functions stays untouched");
    if (!failures)
        std::puts("layout: ok");
    return failures;
}
