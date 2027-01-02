// Studio's own windows, panels and bars: what Qt shows in them, and input for
// them. What an engine draws in one is read from that engine.
#pragma once
#include "renium_opened_windows.h"
#include "renium_studio_plugins.h"
#include <algorithm>
#include <chrono>
#include <type_traits>
#include <utility>

#ifndef _WIN32
extern "C" bool ReniumWantPanels();
#endif

namespace renium_plugins {
using Clock = std::chrono::steady_clock;
struct Spot { std::int32_t x, y; };
struct Point { double x, y; };
// A QRect, whose right and bottom are its last pixels.
struct Area { std::int32_t left, top, right, bottom; };
// How many functions of a class are its destructor.
#ifdef _WIN32
constexpr int kDestructors = 1;
#else
constexpr int kDestructors = 2;
#endif

inline void* WidgetKind() {
    return RENIUM_QT("Widgets", "?staticMetaObject@QWidget@@2UQMetaObject@@B", "_ZN7QWidget16staticMetaObjectE");
}

inline std::string Reads(const void* object, const char* name) {
    QtString value;
    Property(value, object, name);
    return std::string(value.text(), value.text() + value.length());
}

inline void* WindowOf(const void* widget) {
    return Qt<void*(const void*)>(RENIUM_QT("Widgets", "?window@QWidget@@QEBAPEAV1@XZ", "_ZNK7QWidget6windowEv"), widget);
}

inline Spot ToldOnScreen(const void* widget, Spot at) {
    Spot result{};
    Method(result, RENIUM_QT("Widgets", "?mapToGlobal@QWidget@@QEBA?AVQPoint@@AEBV2@@Z", "_ZNK7QWidget11mapToGlobalERK6QPoint"),
        widget, &at);
    return result;
}

// While a window is hidden, a part of it with a handle of its own tells the
// place where the window was when it had been shown last.
inline Spot OnScreen(const void* widget, Spot at) {
    const void* const window = WindowOf(widget);
    Spot inside{};
    Method(inside, RENIUM_QT("Widgets", "?mapTo@QWidget@@QEBA?AVQPoint@@PEBV1@AEBV2@@Z", "_ZNK7QWidget5mapToEPKS_RK6QPoint"),
        widget, window, &at);
    return ToldOnScreen(window, inside);
}

inline void At(std::string& out, int left, int top, int width, int height) {
    out += ",\"at\":[" + std::to_string(left) + ',' + std::to_string(top) + ',' + std::to_string(width) + ',' +
        std::to_string(height) + ']';
}

inline void At(std::string& out, const void* widget) {
    const auto corner = OnScreen(widget, {0, 0});
    At(out, corner.x, corner.y, std::stoi(Reads(widget, "width")), std::stoi(Reads(widget, "height")));
}

inline void Id(std::string& out, const char* key, const void* object) {
    out += std::string("\"") + key + "\":\"" + std::to_string(reinterpret_cast<std::uintptr_t>(object)) + '"';
}

inline void* HandleOf(const void* window) {
    return Qt<void*(const void*)>(
        RENIUM_QT("Widgets", "?windowHandle@QWidget@@QEBAPEAVQWindow@@XZ", "_ZNK7QWidget12windowHandleEv"), window);
}

inline std::vector<void*> Widgets() {
    QtList all;
    Function(all, RENIUM_QT("Widgets", "?allWidgets@QApplication@@SA?AV?$QList@PEAVQWidget@@@@XZ", "_ZN12QApplication10allWidgetsEv"));
    return all.items();
}

inline bool Lives(const void* widget) {
    const auto widgets = Widgets();
    return std::find(widgets.begin(), widgets.end(), widget) != widgets.end();
}

// The widget of this ID while it exists.
inline void* Widget(const std::string& id) {
    const auto wanted = reinterpret_cast<void*>(static_cast<std::uintptr_t>(std::stoull(id)));
    if (!Lives(wanted)) throw std::runtime_error("It has closed");
    return wanted;
}

// A person can be typing in Studio, so an agent has the focus there only while
// it works.
namespace focus {
inline void *persons = nullptr, *agents = nullptr;
// Whether an agent works, and whether its person has clicked elsewhere since.
inline bool lent = false, moved = false;

inline void* In(const void* window) {
    return Qt<void*(const void*)>(
        RENIUM_QT("Widgets", "?focusWidget@QWidget@@QEBAPEAV1@XZ", "_ZNK7QWidget11focusWidgetEv"), window);
}

inline void Set(void* widget) {
    constexpr int kOtherReason = 7;
    Qt<void(void*, int)>(
        RENIUM_QT("Widgets", "?setFocus@QWidget@@QEAAXW4FocusReason@Qt@@@Z", "_ZN7QWidget8setFocusEN2Qt11FocusReasonE"),
        widget, kOtherReason);
}

inline void Lend() {
    if (std::exchange(lent, true) && !moved) return;
    moved = false;
    persons = Qt<void*()>(RENIUM_QT("Widgets", "?focusWidget@QApplication@@SAPEAVQWidget@@XZ", "_ZN12QApplication11focusWidgetEv"));
    const auto windows = MainWindows();
    if (!persons && !windows.empty()) persons = In(windows[0]);
}

inline void GiveBack(bool isDone = true) {
    if (isDone) lent = false;
    if (!persons || moved || !Lives(persons)) return;
    const auto now = In(WindowOf(persons));
    if (now == persons) return;
    agents = now;
    Set(persons);
}

// Keys are for what an agent names, and there for what had the focus last.
inline void KeepIn(void* widget) {
    const auto window = WindowOf(widget);
    if (widget == window) return;
    const auto has = [&](const void* focused) {
        return focused && (focused == widget || Qt<bool(const void*, const void*)>(
            RENIUM_QT("Widgets", "?isAncestorOf@QWidget@@QEBA_NPEBV1@@Z", "_ZNK7QWidget12isAncestorOfEPKS_"),
            static_cast<const void*>(widget), focused));
    };
    if (!has(In(window))) Set(agents && Lives(agents) && has(agents) ? agents : widget);
}
}

// Far from the times of a person's input, for two clicks close together are a
// double click.
constexpr auto kOurs = static_cast<unsigned long>(sizeof(long) == 8 ? 1ull << 40 : 0xC0000000ull);

inline unsigned long Now() {
    static const auto begun = Clock::now();
    return kOurs + static_cast<unsigned long>(std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - begun).count());
}

enum Mouse { Pressed = 2, Released = 3 };

// Qt's function for the mouse, that comes back once the window had the event or
// before.
inline void* MouseEvent(bool waits) {
    return waits
        ? RENIUM_QT("Gui",
            "??$handleMouseEvent@USynchronousDelivery@QWindowSystemInterface@@@QWindowSystemInterface@@SA_NPEAVQWindow@@KAEBVQPointF@@1V?$QFlags@W4MouseButton@Qt@@@@W4MouseButton@Qt@@W4Type@QEvent@@V?$QFlags@W4KeyboardModifier@Qt@@@@W4MouseEventSource@5@@Z",
            "_ZN22QWindowSystemInterface16handleMouseEventINS_19SynchronousDeliveryEEEbP7QWindowmRK7QPointFS6_6QFlagsIN2Qt11MouseButtonEES9_N6QEvent4TypeES7_INS8_16KeyboardModifierEENS8_16MouseEventSourceE")
        : RENIUM_QT("Gui",
            "??$handleMouseEvent@UAsynchronousDelivery@QWindowSystemInterface@@@QWindowSystemInterface@@SA_NPEAVQWindow@@KAEBVQPointF@@1V?$QFlags@W4MouseButton@Qt@@@@W4MouseButton@Qt@@W4Type@QEvent@@V?$QFlags@W4KeyboardModifier@Qt@@@@W4MouseEventSource@5@@Z",
            "_ZN22QWindowSystemInterface16handleMouseEventINS_20AsynchronousDeliveryEEEbP7QWindowmRK7QPointFS6_6QFlagsIN2Qt11MouseButtonEES9_N6QEvent4TypeES7_INS8_16KeyboardModifierEENS8_16MouseEventSourceE");
}

// `held` are the buttons that are down after it.
inline void Send(bool waits, void* handle, const Point& local, const Point& global, int held, int button, int event, int keys) {
    Qt<bool(void*, unsigned long, const Point*, const Point*, int, int, int, int, int)>(
        MouseEvent(waits), handle, Now(), &local, &global, held, button, event, keys, 0);
}

inline bool IsPanel(const void* widget) { return Is(widget, "Qtitan::DockWidgetPanel"); }
inline bool IsEngine(const void* widget) { return Is(widget, "RBX::Studio::QEngineWidget"); }

// What kind of window Qt has it as.
enum Kind { Popup = 9, Tool = 11, ToolTip = 13 };
inline int KindOf(const void* window) {
    const void* const handle = HandleOf(window);
    return handle ? Qt<int(const void*)>(
        RENIUM_QT("Gui", "?type@QWindow@@QEBA?AW4WindowType@Qt@@XZ", "_ZNK7QWindow4typeEv"), handle) : 0;
}

// Whether it is a menu, of Qt's or one that Studio draws: that goes away with a
// click beside it. A panel that stands alone is a tool window too.
inline bool IsMenu(const void* window) {
    const auto kind = KindOf(window);
    if (kind != Tool) return kind == Popup || (kind == ToolTip && !Is(window, "QTipLabel"));
    const auto inside = Below(window, nullptr, WidgetKind());
    return std::none_of(inside.begin(), inside.end(), IsPanel);
}

// Whoever opened a menu hears of a click beside it.
inline void ClickBeside(void* menu) {
    constexpr Point kBeside{-30000, -30000};
    const auto windows = MainWindows();
    const auto main = HandleOf(windows.empty() ? menu : windows[0]);
    Send(true, KindOf(menu) == Popup ? HandleOf(menu) : main, kBeside, kBeside, 1, 1, Pressed, 0);
    Send(true, main, kBeside, kBeside, 0, 1, Released, 0);
}

// The widget with a window of its own that the mouse of an agent is over. The
// system tells such a one of the mouse, and that it comes and goes.
namespace mouse {
inline void* over = nullptr;
inline int held = 0;

inline void* Under(const void* window, Spot at) {
    const auto child = Qt<void*(const void*, const Spot*)>(
        RENIUM_QT("Widgets", "?childAt@QWidget@@QEBAPEAV1@AEBVQPoint@@@Z", "_ZNK7QWidget7childAtERK6QPoint"), window, &at);
    if (!child || HandleOf(child)) return child;
    return Qt<void*(const void*)>(
        RENIUM_QT("Widgets", "?nativeParentWidget@QWidget@@QEBAPEAV1@XZ", "_ZNK7QWidget18nativeParentWidgetEv"), child);
}

inline void Leave() {
    if (const auto left = std::exchange(over, nullptr); left && Lives(left) && HandleOf(left))
        Qt<void(void*)>(
            RENIUM_QT("Gui", "??$handleLeaveEvent@UAsynchronousDelivery@QWindowSystemInterface@@@QWindowSystemInterface@@SAXPEAVQWindow@@@Z",
                "_ZN22QWindowSystemInterface16handleLeaveEventINS_20AsynchronousDeliveryEEEvP7QWindow"),
            HandleOf(left));
}

inline void Enter(void* widget, const Point& local, const Point& global) {
    if (widget == over) return;
    Leave();
    over = widget;
    Qt<void(void*, const Point*, const Point*)>(
        RENIUM_QT("Gui", "??$handleEnterEvent@UAsynchronousDelivery@QWindowSystemInterface@@@QWindowSystemInterface@@SAXPEAVQWindow@@AEBVQPointF@@1@Z",
            "_ZN22QWindowSystemInterface16handleEnterEventINS_20AsynchronousDeliveryEEEvP7QWindowRK7QPointFS6_"),
        HandleOf(widget), &local, &global);
}
}

// Windows that open while an agent works stay out of sight until somebody comes
// to Studio. A filter in front of all of Qt's events sees them before they show.
namespace quiet {
// What runtimes keep in front of the functions of a class.
constexpr int kBefore = 2;

struct Hidden { void* window; Clock::time_point used; };
inline std::vector<Hidden> hidden;
inline Inputs inputs;
alignas(16) inline void* filter[8];
inline void* functions[kBefore + 16];
inline void* inputFunctions[kDestructors + 1];
inline void* inputFilter[2]{inputFunctions, nullptr};
inline bool installed = false;
// Whether a person has just come to Studio.
inline bool came = false;

inline void* Application() {
    return *static_cast<void**>(RENIUM_QT("Core", "?self@QCoreApplication@@0PEAV1@EA", "_ZN16QCoreApplication4selfE"));
}

// Qt keeps a window with this from the system when it opens, and its events
// from the window.
inline void StaysOffScreen(void* window, bool stays) {
    constexpr int kDoesNotShow = 103;
    Qt<void(void*, int, bool)>(
        RENIUM_QT("Widgets", "?setAttribute@QWidget@@QEAAXW4WidgetAttribute@Qt@@_N@Z", "_ZN7QWidget12setAttributeEN2Qt15WidgetAttributeEb"),
        window, kDoesNotShow, stays);
}

// How the window blocked others, which it does no more.
inline int Forget(const void* window) {
    const auto found = std::find_if(unseen.begin(), unseen.end(), [&](const Unseen& one) { return one.window == window; });
    if (found == unseen.end()) return 0;
    const auto blocks = found->blocks;
    unseen.erase(found);
    return blocks;
}

// The person goes on in the other windows while it is out of sight, so it
// blocks none before Qt hears that it does not show.
inline void Keep(void* window, bool kept) {
    constexpr int kTakesNoFocus = 0x00200000;
    const auto handle = HandleOf(window);
    const auto blocks = !kept ? Forget(window) : Qt<int(const void*)>(
        RENIUM_QT("Gui", "?modality@QWindow@@QEBA?AW4WindowModality@Qt@@XZ", "_ZNK7QWindow8modalityEv"),
        static_cast<const void*>(handle));
    if (blocks) Qt<void(void*, int)>(
        RENIUM_QT("Widgets", "?setWindowModality@QWidget@@QEAAXW4WindowModality@Qt@@@Z", "_ZN7QWidget17setWindowModalityEN2Qt14WindowModalityE"),
        window, kept ? 0 : blocks);
    if (blocks && kept) unseen.push_back({window, blocks});
    StaysOffScreen(window, kept);
    Qt<void(void*, int, bool)>(
        RENIUM_QT("Gui", "?setFlag@QWindow@@QEAAXW4WindowType@Qt@@_N@Z", "_ZN7QWindow7setFlagEN2Qt10WindowTypeEb"),
        handle, kTakesNoFocus, kept);
}

inline auto Find(const void* window) {
    return std::find_if(hidden.begin(), hidden.end(), [&](const Hidden& one) { return one.window == window; });
}

inline bool IsHidden(const void* window) { return Find(window) != hidden.end(); }

inline void Use(const void* window) {
    const auto found = Find(window);
    if (found != hidden.end()) found->used = Clock::now();
}

inline void CloseMenu(void* menu) {
    ClickBeside(menu);
}

// Closes the menus of an agent, which would take a person's input.
inline void CloseMenus() {
    const auto all = hidden;
    for (const auto& [window, used] : all)
        if (IsHidden(window) && IsMenu(window)) CloseMenu(window);
}

template <class Which>
void Show(Which which) {
    const auto all = hidden;
    for (const auto& one : all) {
        const auto window = one.window;
        if (!which(one) || !IsHidden(window)) continue;
        hidden.erase(Find(window));
        Keep(window, false);
        const auto own = static_cast<void**>(window)[1];
        Qt<void(void*)>(RENIUM_QT("Widgets", "?show_sys@QWidgetPrivate@@QEAAXXZ", "_ZN14QWidgetPrivate8show_sysEv"), own);
    }
}

inline void ShowAll() {
    Show([](const Hidden&) { return true; });
}

// A panel that floats makes Studio active, too, also while it is out of sight.
inline bool IsPersonHere() {
#ifdef _WIN32
    const auto front = GetForegroundWindow();
    DWORD owner = 0;
    GetWindowThreadProcessId(front, &owner);
    return owner == GetCurrentProcessId() && IsWindowVisible(front);
#else
    return true;
#endif
}

// With Ctrl and the like a key is a command.
enum class Press { None, Letter, Command, Button };
inline Press pressed = Press::None;

// A person's input is for what they see, also while an agent works.
inline void MakeWay(Press press) {
    const auto now = Clock::now(), acted = inputs.ours;
    CloseMenus();
    inputs.ours = acted;
    (press == Press::Letter ? inputs.typed : inputs.theirs) = now;
    // A click puts the focus where they want it now.
    if (press == Press::Button) focus::moved = true;
    else if (focus::lent) focus::GiveBack(false);
    Show([&](const Hidden& one) { return inputs.shows(one.used, now); });
}

// What an editor shows beside the cursor, such as the words that fit, belongs to it.
inline bool IsOfEditor(const void* window) {
    if (KindOf(window) != ToolTip) return false;
    const auto editor = focus::lent ? focus::persons : Qt<void*()>(
        RENIUM_QT("Widgets", "?focusWidget@QApplication@@SAPEAVQWidget@@XZ", "_ZN12QApplication11focusWidgetEv"));
    if (!editor || !Lives(editor)) return false;
    const auto inside = Below(editor, nullptr, WidgetKind());
    return std::find(inside.begin(), inside.end(), window) != inside.end();
}

// When Qt was given the input that this event tells of.
inline unsigned long GivenAt(const void* event) {
#ifdef _WIN32
    constexpr int kBehind = 28;
#else
    constexpr int kBehind = 24;
#endif
    return *reinterpret_cast<const unsigned long*>(static_cast<const char*>(event) + kBehind);
}

inline void See(void* object, void* event) {
    const auto kind = *reinterpret_cast<const std::uint16_t*>(static_cast<const char*>(event) + 16);
    const auto now = Clock::now();
    const auto held = Find(object);
    switch (kind) {
    case 2: // MouseButtonPress
    case 3: // MouseButtonRelease
    case 4: // MouseButtonDblClick
    case 6: // KeyPress
    case 51: // ShortcutOverride, before a key
        // Input waits in Qt, and what an agent did before it can have opened a menu
        // since the system told of it.
        if (!Is(object, "QWindow")) break;
        if (GivenAt(event) >= kOurs) inputs.ours = now;
        else if (kind != 3) MakeWay(kind == 6 || kind == 51 ? pressed : Press::Button);
        break;
    case 17: // Show
        if (held == hidden.end() && Is(object, "QWidget") && WindowOf(object) == object &&
            !Is(object, "QMainWindow") && inputs.isAgents(now) && !IsOfEditor(object)) {
            hidden.push_back({object, now});
            Keep(object, true);
        }
        break;
    case 16: // Destroy
        if (held != hidden.end()) hidden.erase(held);
        Forget(object);
        break;
    case 18: // Hide
        if (held != hidden.end()) {
            hidden.erase(held);
            if (mouse::over && Lives(mouse::over) && WindowOf(mouse::over) == object) mouse::Leave();
            Keep(object, false);
        }
        break;
    }
    // Qt tells of it only where Studio was not active before.
    constexpr int kApplicationActivate = 121;
    if (std::exchange(came, false) || (kind == kApplicationActivate && IsPersonHere())) {
        CloseMenus();
        ShowAll();
    }
    if (hidden.empty() && now - inputs.ours > kOpensWithin) {
        installed = false;
        // An agent that was ended in its work has not done so.
        if (focus::lent) focus::GiveBack();
        Qt<void(void*, void*)>(
            RENIUM_QT("Core", "?removeEventFilter@QObject@@QEAAXPEAV1@@Z", "_ZN7QObject17removeEventFilterEPS_"),
            Application(), filter);
        Qt<void(void*, void*)>(
            RENIUM_QT("Core", "?removeNativeEventFilter@QCoreApplication@@QEAAXPEAVQAbstractNativeEventFilter@@@Z",
                "_ZN16QCoreApplication23removeNativeEventFilterEP26QAbstractNativeEventFilter"),
            Application(), inputFilter);
    }
}

inline bool Sees(void*, void* object, void* event) {
    try { See(object, event); }
    catch (...) {}
    return false;
}

inline Press PressOf(const void* message) {
#ifdef _WIN32
    const auto& told = *static_cast<const MSG*>(message);
    const auto isDown = [](int key) { return GetKeyState(key) < 0; };
    switch (told.message) {
    case WM_SYSKEYDOWN: return Press::Command;
    case WM_KEYDOWN:
        // AltGr, which some letters take, is both.
        return isDown(VK_CONTROL) != isDown(VK_MENU) || (told.wParam >= VK_F1 && told.wParam <= VK_F24) ? Press::Command : Press::Letter;
    case WM_LBUTTONDOWN: case WM_RBUTTONDOWN: case WM_MBUTTONDOWN: case WM_NCLBUTTONDOWN: return Press::Button;
    default: return Press::None;
    }
#else
    const auto event = (__bridge NSEvent*)message;
    constexpr auto kCommands = NSEventModifierFlagCommand | NSEventModifierFlagControl | NSEventModifierFlagFunction;
    switch ([event type]) {
    case NSEventTypeKeyDown: return [event modifierFlags] & kCommands ? Press::Command : Press::Letter;
    case NSEventTypeLeftMouseDown: case NSEventTypeRightMouseDown: case NSEventTypeOtherMouseDown: return Press::Button;
    default: return Press::None;
    }
#endif
}

// Input from the system is a person's: that of an agent begins in Qt.
inline bool SeesInput(void*, const void*, void* message, long*) {
#ifdef _WIN32
    const auto& told = *static_cast<const MSG*>(message);
    const auto left = reinterpret_cast<HWND>(told.lParam);
    if (told.message == WM_ACTIVATE && LOWORD(told.wParam) != WA_INACTIVE && !IsWindowVisible(left) && IsPersonHere()) came = true;
#endif
    const auto press = PressOf(message);
    if (press == Press::None) return false;
    pressed = press;
    try { MakeWay(press); }
    catch (...) {}
    return false;
}

// What opens from now on comes of what an agent does.
inline void Begin() {
    inputs.ours = Clock::now();
    if (installed) return;
    if (!filter[0]) {
        Qt<void*(void*, void*)>(RENIUM_QT("Core", "??0QObject@@QEAA@PEAV0@@Z", "_ZN7QObjectC1EPS_"), filter, nullptr);
        std::memcpy(functions, static_cast<void**>(filter[0]) - kBefore, sizeof(functions));
        functions[kBefore + 4 + kDestructors] = reinterpret_cast<void*>(Sees);
        filter[0] = functions + kBefore;
        inputFunctions[kDestructors] = reinterpret_cast<void*>(SeesInput);
    }
    Qt<void(void*, void*)>(
        RENIUM_QT("Core", "?installEventFilter@QObject@@QEAAXPEAV1@@Z", "_ZN7QObject18installEventFilterEPS_"),
        Application(), filter);
    Qt<void(void*, void*)>(
        RENIUM_QT("Core", "?installNativeEventFilter@QCoreApplication@@QEAAXPEAVQAbstractNativeEventFilter@@@Z",
            "_ZN16QCoreApplication24installNativeEventFilterEP26QAbstractNativeEventFilter"),
        Application(), inputFilter);
    installed = true;
}
}

inline void ListWindow(std::string& out, const char* kind, void* widget) {
    if (out.back() == '}') out += ',';
    out += '{';
    Id(out, "id", widget);
    out += std::string(",\"kind\":\"") + kind + "\",\"shown\":" + (Holds(widget, "visible") ? "true" : "false");
    const auto titled = Reads(widget, "caption").empty() ? "windowTitle" : "caption";
    Field(out, "title", widget, titled);
    Field(out, "name", widget, "objectName");
    At(out, widget);
    out += '}';
}

// Every window that is open, with the panels and bars in it that have not been
// closed.
inline std::string ListWindows() {
    QtList windows;
    Function(windows, RENIUM_QT("Widgets", "?topLevelWidgets@QApplication@@SA?AV?$QList@PEAVQWidget@@@@XZ",
        "_ZN12QApplication15topLevelWidgetsEv"));
    std::string out = "[";
    for (const auto window : windows.items()) {
        if (!Holds(window, "visible") || Is(window, "QTipLabel")) continue;
        const bool main = Is(window, "QMainWindow");
        const bool own = !main && quiet::IsHidden(window);
        const bool menu = !main && IsMenu(window) && (own || KindOf(window) != Tool);
        // What panels float in is nothing of its own, and one that is empty stays open.
        if (!Is(window, "Qtitan::DockWindowBase"))
            ListWindow(out, main ? "main" : !menu ? "window" : own ? "menu" : "theirs", window);
        std::vector<void*> engines;
        const auto inside = Below(window, nullptr, WidgetKind());
        for (const auto widget : inside) {
            // A menu or a dialog belongs to the window under it, and is one of its own.
            if (!IsPanel(widget) || WindowOf(widget) != window) continue;
            for (const auto engine : Below(widget, nullptr, WidgetKind())) if (IsEngine(engine)) engines.push_back(engine);
            if (!Holds(widget, "closed"))
                ListWindow(out, Is(widget, "Qtitan::DockDocumentPanel") ? "page" : "panel", widget);
        }
        if (!main) continue;
        for (const auto widget : inside)
            if (IsEngine(widget) && Holds(widget, "visible") && WindowOf(widget) == window &&
                std::find(engines.begin(), engines.end(), widget) == engines.end())
                ListWindow(out, "bar", widget);
    }
    return out + ']';
}

inline std::string ListCommands() {
    std::string out = "[";
    for (const auto window : MainWindows()) {
        for (const auto action : Below(window, nullptr,
                RENIUM_QT("Widgets", "?staticMetaObject@QAction@@2UQMetaObject@@B", "_ZN7QAction16staticMetaObjectE"))) {
            QtString name, text;
            Property(name, action, "objectName");
            Property(text, action, "text");
            if (!name.length() || !text.length() || Is(action, "PluginQAction") || !Holds(action, "visible")) continue;
            if (out.back() == '}') out += ',';
            std::string id;
            Quote(id, name);
            ListItem(out, id, action);
            out += '}';
        }
    }
    return out + ']';
}

// Goes through what Qt tells a screen reader of a widget.
class Reader {
public:
    explicit Reader(void* root) : root_(root) { Read(Item(root), 0); }
    std::string answer() const { return "{\"items\":[" + out_ + "],\"cut\":" + (cut_ ? "true" : "false") + '}'; }

private:
    static constexpr int kMostChildren = 500;
    static constexpr int kMostText = 4000;
    // The functions of a QAccessibleInterface, behind its destructors.
    enum Asked { IsValid, Object, Window, Relations, FocusChild, ChildAt, Parent, ChildAtIndex, ChildCount, IndexOfChild, Text, SetText, Rect, Role, State };

    static void* Item(void* widget) {
        return Qt<void*(void*)>(
            RENIUM_QT("Gui", "?queryAccessibleInterface@QAccessible@@SAPEAVQAccessibleInterface@@PEAVQObject@@@Z",
                "_ZN11QAccessible24queryAccessibleInterfaceEP7QObject"),
            widget);
    }

    template <typename Result, typename... Args>
    static void Ask(Result& result, const void* item, Asked function, Args... args) {
        const auto call = (*static_cast<void* const* const*>(item))[function + kDestructors];
        if constexpr (std::is_scalar_v<Result>) result = reinterpret_cast<Result (*)(const void*, Args...)>(call)(item, args...);
        else Method(result, call, item, args...);
    }

    // Qt goes on telling of an entry as in the first menu that had it, also once
    // that one is gone.
    static void* Child(const void* item, int at, bool menu) {
        void* child = nullptr;
        Ask(child, item, ChildAtIndex, at);
        void* parent = nullptr;
        if (menu && child) Ask(parent, child, Parent);
        if (!menu || !child || parent == item) return child;
        const auto id = Qt<unsigned(void*)>(
            RENIUM_QT("Gui", "?uniqueId@QAccessible@@SAIPEAVQAccessibleInterface@@@Z",
                "_ZN11QAccessible8uniqueIdEP20QAccessibleInterface"),
            child);
        Qt<void(unsigned)>(
            RENIUM_QT("Gui", "?deleteAccessibleInterface@QAccessible@@SAXI@Z", "_ZN11QAccessible25deleteAccessibleInterfaceEj"), id);
        Ask(child, item, ChildAtIndex, at);
        return child;
    }

    void Say(const char* key, const void* item, int text) {
        QtString said;
        Ask(said, item, Text, text);
        if (!said.length()) return;
        out_ += std::string(",\"") + key + "\":";
        Quote(out_, said, kMostText);
    }

    // `off` is how far what the widget around it tells is from its place.
    void Read(const void* item, std::size_t up, Spot off = {}) {
        bool valid = false;
        if (item) Ask(valid, item, IsValid);
        if (!valid) return;
        void* object = nullptr;
        Ask(object, item, Object);
        const bool widget = object && Is(object, "QWidget");
        if (object != root_ && widget && (!Holds(object, "visible") || IsPanel(object))) return;
        if (Clock::now() > until_ || out_.size() > 900000) {
            cut_ = true;
            return;
        }
        struct Bits { std::uint64_t set; } state{};
        Area area{};
        int role = 0, children = 0;
        Ask(role, item, Role);
        Ask(state, item, State);
        Ask(area, item, Rect);
        Ask(children, item, ChildCount);
        if (count_++) out_ += ',';
        const auto place = count_;
        if (widget) {
            const auto is = OnScreen(object, {0, 0}), told = ToldOnScreen(object, {0, 0});
            off = {is.x - told.x, is.y - told.y};
        }
        out_ += "{\"up\":" + std::to_string(up) + ",\"role\":" + std::to_string(role) + ",\"state\":" + std::to_string(state.set);
        At(out_, area.left + off.x, area.top + off.y, area.right - area.left + 1, area.bottom - area.top + 1);
        if (object) Field(out_, "name", object, "objectName");
        Say("text", item, 0);
        Say("about", item, 1);
        Say("value", item, 2);
        if (widget && Is(object, "QLineEdit")) {
            Field(out_, "hint", object, "placeholderText");
            out_ += ",\"line\":true";
        }
        const bool engine = widget && IsEngine(object);
        out_ += engine ? ",\"drawn\":true}" : "}";
        if (engine) return;
        for (int at = 0; at < children && at < kMostChildren; ++at) {
            Read(Child(item, at, widget && Is(object, "QMenu")), place, off);
        }
        // A list tells of its rows, but not of the widgets that stand in them.
        if (widget && Is(object, "QAbstractItemView"))
            for (const auto viewport : Below(object, "qt_scrollarea_viewport", WidgetKind())) {
                Read(Item(viewport), place);
                break;
            }
        cut_ = cut_ || children > kMostChildren;
    }

    void* root_;
    std::string out_;
    std::size_t count_ = 0;
    bool cut_ = false;
    // Studio stands still for as long.
    Clock::time_point until_ = Clock::now() + std::chrono::milliseconds(300);
};

// Puts input for the window of a widget into Qt's queue, as the system does. A
// line for each: what, and the numbers it takes, places as on the screen.
inline void Input(const std::string& with) {
    std::istringstream lines(with);
    std::string line;
    std::getline(lines, line);
    const auto widget = Widget(line);
    const auto window = WindowOf(widget);
    const auto handle = HandleOf(window);
    if (!handle) throw std::runtime_error("Its window is not shown");
    quiet::Use(window);
    quiet::StaysOffScreen(window, false);
    const auto corner = OnScreen(window, {0, 0});
    // Windows tells Qt the pixels of the screen.
    struct { double factor; Spot origin; } scale{1, {0, 0}};
#ifdef _WIN32
    Function(scale, StudioQtSymbol(L"Qt5Gui.dll", "?scaleAndOrigin@QHighDpiScaling@@SA?AUScaleAndOrigin@1@PEBVQWindow@@PEAVQPoint@@@Z"),
        static_cast<const void*>(handle), static_cast<void*>(nullptr));
#endif
    while (std::getline(lines, line)) {
        std::istringstream parts(line);
        std::string what;
        parts >> what;
        if (what == "leave") {
            mouse::Leave();
            continue;
        }
        if (what == "key") {
            focus::KeepIn(widget);
            int type, key, held;
            unsigned code, extended;
            parts >> type >> key >> code >> extended >> held;
            parts.get();
            std::string typed;
            std::getline(parts, typed);
            QtString text;
            Text(text, typed.c_str());
            // An engine knows most keys only by the names that the system has for them.
#ifdef _WIN32
            const unsigned scan = MapVirtualKeyW(code, MAPVK_VK_TO_VSC) | extended << 8, also = extended << 12;
#else
            const unsigned scan = 1, also = 0;
#endif
            Qt<bool(void*, unsigned long, int, int, int, unsigned, unsigned, unsigned, const QtString*, bool, unsigned short, bool)>(
                RENIUM_QT("Gui",
                    "?handleExtendedKeyEvent@QWindowSystemInterface@@SA_NPEAVQWindow@@KW4Type@QEvent@@HV?$QFlags@W4KeyboardModifier@Qt@@@@IIIAEBVQString@@_NG4@Z",
                    "_ZN22QWindowSystemInterface22handleExtendedKeyEventEP7QWindowmN6QEvent4TypeEi6QFlagsIN2Qt16KeyboardModifierEEjjjRK7QStringbtb"),
                handle, Now(), type, key, held, scan, code, also, &text, false, 1, true);
            continue;
        }
        Point screen{};
        int held, first, second, keys = 0;
        parts >> screen.x >> screen.y >> held >> first >> second;
        if (what == "mouse") parts >> keys;
        if (!parts) throw std::runtime_error("Unknown input for a window");
        // What a button is held down on keeps the mouse.
        auto under = mouse::held && mouse::over && Lives(mouse::over) ? mouse::over
            : mouse::Under(window, {static_cast<std::int32_t>(screen.x) - corner.x, static_cast<std::int32_t>(screen.y) - corner.y});
        if (!under) under = window;
        const auto inner = OnScreen(under, {0, 0});
        const Point local{(screen.x - inner.x) * scale.factor, (screen.y - inner.y) * scale.factor};
        const Point global{(screen.x - scale.origin.x) * scale.factor + scale.origin.x,
            (screen.y - scale.origin.y) * scale.factor + scale.origin.y};
        mouse::Enter(under, local, global);
        if (what == "wheel") {
            const auto turned = static_cast<std::uint64_t>(static_cast<std::uint32_t>(second)) << 32 | static_cast<std::uint32_t>(first);
            Qt<bool(void*, unsigned long, const Point*, const Point*, std::uint64_t, std::uint64_t, int, int, int, bool)>(
                RENIUM_QT("Gui",
                    "?handleWheelEvent@QWindowSystemInterface@@SA_NPEAVQWindow@@KAEBVQPointF@@1VQPoint@@2V?$QFlags@W4KeyboardModifier@Qt@@@@W4ScrollPhase@Qt@@W4MouseEventSource@7@_N@Z",
                    "_ZN22QWindowSystemInterface16handleWheelEventEP7QWindowmRK7QPointFS4_6QPointS5_6QFlagsIN2Qt16KeyboardModifierEENS7_11ScrollPhaseENS7_16MouseEventSourceEb"),
                HandleOf(under), Now(), &local, &global, 0, turned, held, 0, 0, false);
            continue;
        }
        mouse::held = held;
        Send(false, HandleOf(under), local, global, held, second, first, keys);
    }
}

struct QtPixmap {
    void* data[4]{};
    QtPixmap() = default;
    QtPixmap(const QtPixmap&) = delete;
    ~QtPixmap() {
        if (data[0]) Qt<void(void*)>(RENIUM_QT("Gui", "??1QPixmap@@UEAA@XZ", "_ZN7QPixmapD1Ev"), this);
    }
};

// Has Qt paint a widget into a PNG file, and tells which engines draw in it and
// where, since Qt has nothing of those.
inline std::string Picture(const std::string& with) {
    const auto end = with.find('\n');
    const auto widget = Widget(with.substr(0, end));
    const Area whole{0, 0, -2, -2};
    QtPixmap picture;
    Method(picture, RENIUM_QT("Widgets", "?grab@QWidget@@QEAA?AVQPixmap@@AEBVQRect@@@Z", "_ZN7QWidget4grabERK5QRect"),
        widget, &whole);
    QtString file;
    Text(file, with.substr(end + 1).c_str());
    if (!Qt<bool(const void*, const QtString*, const char*, int)>(
            RENIUM_QT("Gui", "?save@QPixmap@@QEBA_NAEBVQString@@PEBDH@Z", "_ZNK7QPixmap4saveERK7QStringPKci"),
            &picture, &file, "PNG", 100))
        throw std::runtime_error("Studio could not write the picture");
    auto engines = Below(widget, nullptr, WidgetKind());
    engines.push_back(widget);
    std::string out = "{\"width\":" + Reads(widget, "width") + ",\"height\":" + Reads(widget, "height") + ",\"engines\":[";
    const auto corner = OnScreen(widget, {0, 0});
    for (const auto engine : engines) {
        if (!IsEngine(engine) || !Holds(engine, "visible") || WindowOf(engine) != WindowOf(widget)) continue;
        if (out.back() == '}') out += ',';
        const auto place = OnScreen(engine, {0, 0});
        out += "{\"view\":" + std::to_string(Qt<std::uintptr_t(const void*)>(
            RENIUM_QT("Widgets", "?winId@QWidget@@QEBA_KXZ", "_ZNK7QWidget5winIdEv"), static_cast<const void*>(engine)));
        Field(out, "name", engine, "objectName");
        At(out, place.x - corner.x, place.y - corner.y, std::stoi(Reads(engine, "width")), std::stoi(Reads(engine, "height")));
        out += '}';
    }
    return out + "]}";
}

inline void Close(void* widget) {
    if (WindowOf(widget) == widget && IsMenu(widget)) {
        quiet::CloseMenu(widget);
        if (KindOf(widget) != Tool) return;
    }
    if (!IsPanel(widget)) return Later(widget, "close");
    for (const auto button : Shown(widget, WidgetKind()))
        if (Is(button, "Qtitan::DockWidgetTitleButton") && Reads(button, "toolTip") == "Close") return Later(button, "click");
    throw std::runtime_error("It has no button to close it");
}

#ifndef _WIN32
// The menus at the top of the Mac's screen, which are none of Qt's.
inline void ListMenus(std::string& out, const std::string& id, NSMenu* menu) {
    // Studio fills some when they open.
    if ([menu.delegate respondsToSelector:@selector(menuNeedsUpdate:)]) [menu.delegate menuNeedsUpdate:menu];
    [menu update];
    out += '[';
    for (NSInteger at = 0; at < menu.numberOfItems; ++at) {
        NSMenuItem* const item = [menu itemAtIndex:at];
        if (item.hidden || item.separatorItem || !item.title.length) continue;
        if (out.back() == '}') out += ',';
        const auto name = id + std::to_string(at);
        QtString text;
        Text(text, item.title.UTF8String);
        out += "{\"id\":\"" + name + "\",\"text\":";
        Quote(out, text);
        out += item.enabled ? "" : ",\"enabled\":false";
        out += item.state == NSControlStateValueOn ? ",\"checked\":true" : "";
        if (item.submenu) {
            out += ",\"items\":";
            ListMenus(out, name + ':', item.submenu);
        }
        out += '}';
    }
    out += ']';
}

inline void TriggerInMenu(const std::string& id) {
    NSMenu* menu = nil;
    NSInteger at = 0;
    std::istringstream places(id);
    for (std::string place; std::getline(places, place, ':');) {
        menu = menu ? [menu itemAtIndex:at].submenu : NSApp.mainMenu;
        at = std::stoi(place);
        if (at >= menu.numberOfItems) throw std::runtime_error("The menu has changed");
    }
    if (![menu itemAtIndex:at].enabled) throw std::runtime_error("The item is disabled right now");
    dispatch_async(dispatch_get_main_queue(), ^{ [menu performActionForItemAtIndex:at]; });
}
#endif

inline std::string ListMenus() {
    std::string out;
#ifdef _WIN32
    out = "[]";
#else
    ListMenus(out, "bar:", NSApp.mainMenu);
#endif
    return out;
}

inline void Trigger(const std::string& name) {
#ifndef _WIN32
    if (name.starts_with("bar:")) return TriggerInMenu(name.substr(4));
#endif
    for (const auto window : MainWindows())
        for (const auto action : Below(window, name.c_str(),
                RENIUM_QT("Widgets", "?staticMetaObject@QAction@@2UQMetaObject@@B", "_ZN7QAction16staticMetaObjectE"))) {
            if (!Holds(action, "enabled")) throw std::runtime_error("The command is disabled right now");
            return Later(action, "trigger");
        }
    throw std::runtime_error("Studio has no such command now");
}

// A test that Renium starts lacks some of Studio's panels until somebody uses
// its window. The answer is whether some are still to come.
inline bool WantPanels() {
#ifdef _WIN32
    const auto own = std::to_string(GetCurrentProcessId());
    static const HANDLE wanted = CreateEventA(nullptr, TRUE, FALSE, ("Local\\renium-panels-wanted-" + own).c_str());
    const HANDLE coming = OpenEventA(SYNCHRONIZE, FALSE, ("Local\\renium-panels-coming-" + own).c_str());
    return wanted && coming && CloseHandle(coming);
#else
    return ReniumWantPanels();
#endif
}

inline std::string ReniumStudioWindows(const std::string& request) {
    const auto end = request.find('\n');
    const auto what = request.substr(0, end);
    const auto with = end == std::string::npos ? "" : request.substr(end + 1);
    if (what == "windows") {
        const auto coming = WantPanels() ? "true" : "false";
        return std::string("{\"coming\":") + coming + ",\"windows\":" + ListWindows() + '}';
    }
    if (what == "commands") return ListCommands();
    if (what == "menus") return ListMenus();
    if (what == "read") {
        const auto widget = Widget(with);
        quiet::Use(WindowOf(widget));
        return Reader(widget).answer();
    }
    if (what == "picture") return Picture(with);
    if (what == "press" || what == "input" || what == "trigger") {
        quiet::Begin();
        focus::Lend();
    }
    if (what == "input") Input(with);
    else if (what == "trigger") Trigger(with);
    else if (what == "close") Close(Widget(with));
    else if (what == "done") focus::GiveBack();
    else return ReniumStudioPlugins(request);
    return "{}";
}
}
