// The buttons, menus and questions of the plugins in Studio, listed and pressed
// through Studio's own Qt 5, and the toolbar of its device emulator. Each
// helper runs `ReniumStudioPlugins` on the thread of Studio's windows. What is
// pressed is put into Qt's queue: it can open a dialog that only returns once
// somebody answers it.
#pragma once
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <new>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>
#ifdef _WIN32
#include <windows.h>
#define RENIUM_QT(library, windows, mac) StudioQtSymbol(L"Qt5" library L".dll", windows)
#else
#include <dlfcn.h>
#define RENIUM_QT(library, windows, mac) StudioQtSymbol(mac)
#endif

namespace renium_plugins {
#ifdef _WIN32
inline void* StudioQtSymbol(const wchar_t* library, const char* name) {
    const auto module = GetModuleHandleW(library);
    const auto symbol = module ? reinterpret_cast<void*>(GetProcAddress(module, name)) : nullptr;
#else
inline void* StudioQtSymbol(const char* name) {
    const auto symbol = dlsym(RTLD_DEFAULT, name);
#endif
    if (!symbol) throw std::runtime_error(std::string("Studio's Qt has no ") + name);
    return symbol;
}

template <typename Call, typename... Args>
auto Qt(void* symbol, Args... args) {
    return reinterpret_cast<Call*>(symbol)(args...);
}

// Whether the caller was the last holder of what Qt shares by counting.
inline bool Last(void* data) {
    const auto held = static_cast<std::atomic<std::int32_t>*>(data);
    return data && held->load() != -1 && held->fetch_sub(1) == 1;
}

struct QtString {
    unsigned char* data = nullptr;
    QtString() = default;
    QtString(const QtString&) = delete;
    ~QtString() {
        if (Last(data))
            Qt<void(void*, std::size_t, std::size_t)>(
                RENIUM_QT("Core", "?deallocate@QArrayData@@SAXPEAU1@_K1@Z", "_ZN10QArrayData10deallocateEPS_mm"),
                data, 2, 8);
    }
    std::int32_t length() const { return data ? *reinterpret_cast<std::int32_t*>(data + 4) : 0; }
    const char16_t* text() const {
        return reinterpret_cast<const char16_t*>(data + *reinterpret_cast<std::intptr_t*>(data + 16));
    }
};

struct QtVariant {
    void* data[2]{};
    QtVariant() = default;
    QtVariant(const QtVariant&) = delete;
    ~QtVariant() { Qt<void(void*)>(RENIUM_QT("Core", "??1QVariant@@QEAA@XZ", "_ZN8QVariantD1Ev"), this); }
};

struct QtList {
    struct Data { std::int32_t refs, allocated, begin, end; void* items[1]; };
    Data* data = nullptr;
    QtList() = default;
    QtList(const QtList&) = delete;
    ~QtList() {
        if (Last(data))
            Qt<void(void*)>(
                RENIUM_QT("Core", "?dispose@QListData@@SAXPEAUData@1@@Z", "_ZN9QListData7disposeEPNS_4DataE"), data);
    }
    std::vector<void*> items() const {
        if (!data) return {};
        if (data->begin < 0 || data->end < data->begin || data->end > data->allocated)
            throw std::runtime_error("Qt's lists have another form in this Studio");
        return std::vector<void*>(data->items + data->begin, data->items + data->end);
    }
};

// A method that returns an object: Windows takes the place for it second.
template <typename Result, typename... Args>
void Method(Result& result, void* symbol, const void* self, Args... args) {
#ifdef _WIN32
    Qt<void*(const void*, Result*, Args...)>(symbol, self, &result, args...);
#else
    result.~Result();
    new (&result) Result(reinterpret_cast<Result (*)(const void*, Args...)>(symbol)(self, args...));
#endif
}

template <typename Result, typename... Args>
void Function(Result& result, void* symbol, Args... args) {
#ifdef _WIN32
    Qt<void*(Result*, Args...)>(symbol, &result, args...);
#else
    result.~Result();
    new (&result) Result(reinterpret_cast<Result (*)(Args...)>(symbol)(args...));
#endif
}

inline void Text(QtString& result, const char* text) {
    Function(result, RENIUM_QT("Core", "?fromUtf8@QString@@SA?AV1@PEBDH@Z", "_ZN7QString15fromUtf8_helperEPKci"),
        text, text ? static_cast<int>(std::strlen(text)) : 0);
}

inline void Property(QtString& result, const void* object, const char* name) {
    QtVariant value;
    Method(value, RENIUM_QT("Core", "?property@QObject@@QEBA?AVQVariant@@PEBD@Z", "_ZNK7QObject8propertyEPKc"),
        object, name);
    Method(result, RENIUM_QT("Core", "?toString@QVariant@@QEBA?AVQString@@XZ", "_ZNK8QVariant8toStringEv"), &value);
}

inline bool Holds(const void* object, const char* name) {
    QtString value;
    Property(value, object, name);
    return value.length() == 4;
}

// `qt_metacast`, the second virtual function of every QObject.
inline bool Is(const void* object, const char* kind) {
    return object && (*static_cast<void* (*const* const*)(const void*, const char*)>(object))[1](object, kind);
}

// JSON names a character outside ASCII by the same units as QString.
inline void Quote(std::string& out, const QtString& value, std::int32_t most = INT32_MAX) {
    out += '"';
    for (std::int32_t at = 0; at < value.length() && at < most; ++at) {
        const auto unit = value.text()[at];
        if (unit >= 0x20 && unit < 0x7f && unit != '"' && unit != '\\') {
            out += static_cast<char>(unit);
            continue;
        }
        char escaped[8];
        std::snprintf(escaped, sizeof(escaped), "\\u%04x", unit);
        out += escaped;
    }
    out += '"';
}

inline void Field(std::string& out, const char* key, const void* object, const char* name) {
    QtString value;
    Property(value, object, name);
    out += std::string(",\"") + key + "\":";
    Quote(out, value);
}

// All of this kind inside `parent`, or those of this name.
inline std::vector<void*> Below(const void* parent, const char* name, void* kind) {
    QtString called;
    Text(called, name);
    QtList found;
    found.data = static_cast<QtList::Data*>(
        RENIUM_QT("Core", "?shared_null@QListData@@2UData@1@B", "_ZN9QListData11shared_nullE"));
    Qt<void(const void*, const QtString*, const void*, QtList*, int)>(
        RENIUM_QT("Core",
            "?qt_qFindChildren_helper@@YAXPEBVQObject@@AEBVQString@@AEBUQMetaObject@@PEAV?$QList@PEAX@@V?$QFlags@W4FindChildOption@Qt@@@@@Z",
            "_Z23qt_qFindChildren_helperPK7QObjectRK7QStringRK11QMetaObjectP5QListIPvE6QFlagsIN2Qt15FindChildOptionEE"),
        parent, &called, kind, &found, 1);
    return found.items();
}

inline std::vector<void*> MainWindows() {
    QtList windows;
    Function(windows, RENIUM_QT("Widgets", "?topLevelWidgets@QApplication@@SA?AV?$QList@PEAVQWidget@@@@XZ",
        "_ZN12QApplication15topLevelWidgetsEv"));
    auto main = windows.items();
    std::erase_if(main, [](void* window) { return !Is(window, "QMainWindow"); });
    return main;
}

inline std::vector<void*> Actions(const char* name = nullptr) {
    std::vector<void*> actions;
    for (const auto window : MainWindows()) {
        for (const auto action : Below(window, name,
                RENIUM_QT("Widgets", "?staticMetaObject@QAction@@2UQMetaObject@@B", "_ZN7QAction16staticMetaObjectE")))
            if (Is(action, "PluginQAction") && Holds(action, "visible")) actions.push_back(action);
    }
    return actions;
}

inline void* Submenu(void* action) {
    return Qt<void*(const void*)>(RENIUM_QT("Widgets", "?menu@QAction@@QEBAPEAVQMenu@@XZ", "_ZNK7QAction4menuEv"), action);
}

inline std::vector<void*> Items(void* menu) {
    QtList items;
    Method(items, RENIUM_QT("Widgets", "?actions@QWidget@@QEBA?AV?$QList@PEAVQAction@@@@XZ", "_ZNK7QWidget7actionsEv"), menu);
    return items.items();
}

inline bool IsOfPlugin(void* menu) {
    if (!Is(menu, "QMenu")) return false;
    for (const auto item : Items(menu))
        if (Is(item, "PluginQAction") || (Submenu(item) && IsOfPlugin(Submenu(item)))) return true;
    return false;
}

inline void* Menu() {
    const auto menu = Qt<void*()>(
        RENIUM_QT("Widgets", "?activePopupWidget@QApplication@@SAPEAVQWidget@@XZ", "_ZN12QApplication17activePopupWidgetEv"));
    return IsOfPlugin(menu) ? menu : nullptr;
}

// A dialog that is out of sight and would block Studio's other windows, and in
// which way. For Qt it blocks none until it shows.
struct Unseen { void* window; int blocks; };
inline std::vector<Unseen> unseen;

inline void* Question() {
    const auto shown = Qt<void*()>(
        RENIUM_QT("Widgets", "?activeModalWidget@QApplication@@SAPEAVQWidget@@XZ", "_ZN12QApplication17activeModalWidgetEv"));
    return shown || unseen.empty() ? shown : unseen.back().window;
}

inline std::vector<void*> Shown(void* window, void* kind) {
    std::vector<void*> shown;
    for (const auto widget : Below(window, nullptr, kind))
        if (Holds(widget, "visible")) shown.push_back(widget);
    return shown;
}

inline std::vector<void*> Answers(void* question) {
    if (Is(question, "QFileDialog")) return {};
    return Shown(question, RENIUM_QT("Widgets", "?staticMetaObject@QAbstractButton@@2UQMetaObject@@B",
        "_ZN15QAbstractButton16staticMetaObjectE"));
}

inline void ListItem(std::string& out, const std::string& id, void* object) {
    out += "{\"id\":" + id;
    Field(out, "text", object, "text");
    out += Holds(object, "enabled") ? "" : ",\"enabled\":false";
    out += Holds(object, "checked") ? ",\"checked\":true" : "";
}

inline void ListMenu(std::string& out, const std::string& id, void* menu) {
    out += '[';
    std::size_t at = 0;
    for (const auto item : Items(menu)) {
        const auto name = id + ":" + std::to_string(at++);
        QtString text;
        Property(text, item, "text");
        if (!text.length()) continue;
        if (out.back() == '}') out += ',';
        ListItem(out, "\"" + name + "\"", item);
        if (const auto below = Submenu(item)) {
            out += ",\"items\":";
            ListMenu(out, name, below);
        }
        out += '}';
    }
    out += ']';
}

inline void ListQuestion(std::string& out) {
    const auto question = Question();
    if (!question) return;
    out += ",\"question\":{\"id\":\"" + std::to_string(reinterpret_cast<std::uintptr_t>(question)) + "\",\"file\":";
    out += Is(question, "QFileDialog") ? "true" : "false";
    Field(out, "name", question, "objectName");
    Field(out, "title", question, "windowTitle");
    out += ",\"texts\":[";
    if (!Is(question, "QFileDialog")) {
        for (const auto label : Shown(question,
                RENIUM_QT("Widgets", "?staticMetaObject@QLabel@@2UQMetaObject@@B", "_ZN6QLabel16staticMetaObjectE"))) {
            QtString text;
            Property(text, label, "text");
            if (out.back() == '"') out += ',';
            Quote(out, text);
        }
    }
    out += "],\"answers\":[";
    std::size_t at = 0;
    for (const auto answer : Answers(question)) {
        if (out.back() == '}') out += ',';
        ListItem(out, "\"answer:" + std::to_string(at++) + "\"", answer);
        out += '}';
    }
    out += "]}";
}

inline std::string List() {
    std::string out = "{\"buttons\":[";
    for (const auto action : Actions()) {
        if (out.back() == '}') out += ',';
        QtString name;
        Property(name, action, "objectName");
        std::string id;
        Quote(id, name);
        ListItem(out, id, action);
        Field(out, "tooltip", action, "toolTip");
        out += '}';
    }
    out += ']';
    if (const auto menu = Menu()) {
        out += ",\"menu\":";
        ListMenu(out, "menu", menu);
    }
    ListQuestion(out);
    return out + '}';
}

inline void Later(void* object, const char* slot) {
    struct Argument { const void* data; const char* name; } none{};
    const auto queued = Qt<bool(void*, const char*, int, Argument, Argument, Argument, Argument, Argument, Argument,
        Argument, Argument, Argument, Argument, Argument)>(
        RENIUM_QT("Core",
            "?invokeMethod@QMetaObject@@SA_NPEAVQObject@@PEBDW4ConnectionType@Qt@@VQGenericReturnArgument@@VQGenericArgument@@444444444@Z",
            "_ZN11QMetaObject12invokeMethodEP7QObjectPKcN2Qt14ConnectionTypeE22QGenericReturnArgument16QGenericArgumentS7_S7_S7_S7_S7_S7_S7_S7_S7_"),
        object, slot, 2, none, none, none, none, none, none, none, none, none, none, none);
    if (!queued) throw std::runtime_error(std::string("Studio's Qt has no slot ") + slot);
}

// A menu gives its caller only what was chosen by a key or the mouse.
inline void Choose(const std::string& id) {
    auto menu = Menu();
    std::istringstream places(id.substr(id.find(':') + 1));
    for (std::string place; std::getline(places, place, ':');) {
        const auto items = menu ? Items(menu) : std::vector<void*>();
        const auto at = static_cast<std::size_t>(std::stoul(place));
        if (at >= items.size()) throw std::runtime_error("The menu has closed");
        const auto item = items[at];
        if (!Holds(item, "enabled")) throw std::runtime_error("The item is disabled right now");
        Qt<void(void*, void*)>(
            RENIUM_QT("Widgets", "?setActiveAction@QMenu@@QEAAXPEAVQAction@@@Z", "_ZN5QMenu15setActiveActionEP7QAction"),
            menu, item);
        const auto below = Submenu(item);
        QtString text;
        Text(text, "");
        alignas(16) unsigned char event[256]{};
        Qt<void(void*, int, int, int, const QtString*, bool, unsigned short)>(
            RENIUM_QT("Gui", "??0QKeyEvent@@QEAA@W4Type@QEvent@@HV?$QFlags@W4KeyboardModifier@Qt@@@@AEBVQString@@_NG@Z",
                "_ZN9QKeyEventC1EN6QEvent4TypeEi6QFlagsIN2Qt16KeyboardModifierEERK7QStringbt"),
            event, 6, 0x01000004, 0, &text, false, 1);
        Qt<bool(void*, void*)>(
            RENIUM_QT("Core", "?notifyInternal2@QCoreApplication@@CA_NPEAVQObject@@PEAVQEvent@@@Z",
                "_ZN16QCoreApplication15notifyInternal2EP7QObjectP6QEvent"),
            menu, event);
        Qt<void(void*)>(RENIUM_QT("Gui", "??1QKeyEvent@@UEAA@XZ", "_ZN9QKeyEventD1Ev"), event);
        menu = below;
    }
}

// The file dialog of the system takes no names from here, Qt's own does.
inline void UseOwnFileDialog(bool own) {
    Qt<void(int, bool)>(
        RENIUM_QT("Core", "?setAttribute@QCoreApplication@@SAXW4ApplicationAttribute@Qt@@_N@Z",
            "_ZN16QCoreApplication12setAttributeEN2Qt20ApplicationAttributeEb"),
        23, own);
}

inline void Fill(const std::string& files) {
    const auto dialog = Question();
    const auto lines = Is(dialog, "QFileDialog")
        ? Below(dialog, "fileNameEdit", RENIUM_QT("Core", "?staticMetaObject@QObject@@2UQMetaObject@@B", "_ZN7QObject16staticMetaObjectE"))
        : std::vector<void*>();
    if (lines.empty()) throw std::runtime_error("This is a file dialog of the system. Cancel it and press the button again");
    QtString text;
    Text(text, files.c_str());
    QtVariant value;
    Qt<void*(void*, const QtString*)>(
        RENIUM_QT("Core", "??0QVariant@@QEAA@AEBVQString@@@Z", "_ZN8QVariantC1ERK7QString"), &value, &text);
    Qt<bool(void*, const char*, const QtVariant*)>(
        RENIUM_QT("Core", "?setProperty@QObject@@QEAA_NPEBDAEBVQVariant@@@Z", "_ZN7QObject11setPropertyEPKcRK8QVariant"),
        lines.front(), "text", &value);
    Later(dialog, "accept");
}

inline void Press(const std::string& id) {
    if (id.starts_with("menu:")) return Choose(id);
    if (id == "cancel") {
        const auto question = Question();
        const auto open = question ? question : Menu();
        if (open) Later(open, Is(open, "QDialog") ? "reject" : "close");
        return;
    }
    if (id.starts_with("answer:")) {
        const auto question = Question();
        const auto answers = question ? Answers(question) : std::vector<void*>();
        const auto at = static_cast<std::size_t>(std::stoul(id.substr(7)));
        if (at >= answers.size()) throw std::runtime_error("The question is gone");
        return Later(answers[at], "click");
    }
    const auto actions = Actions(id.c_str());
    if (actions.empty()) throw std::runtime_error("The plugin's button is gone");
    if (!Holds(actions.front(), "enabled")) throw std::runtime_error("The button is disabled right now");
    Later(actions.front(), "trigger");
}

// The switch of the device emulator's toolbar, while that is shown. Pressed
// without it, the switch starts a device.
inline void* DeviceToolbar() {
    for (const auto window : MainWindows())
        for (const auto action : Below(window, "deviceEmulatorToggleAction",
                RENIUM_QT("Widgets", "?staticMetaObject@QAction@@2UQMetaObject@@B", "_ZN7QAction16staticMetaObjectE")))
            if (Holds(action, "checked")) return action;
    return nullptr;
}

// `request` is what to do and, on the lines after it, with what.
inline std::string ReniumStudioPlugins(const std::string& request) {
    const auto end = request.find('\n');
    const auto what = request.substr(0, end);
    const auto with = end == std::string::npos ? "" : request.substr(end + 1);
    if (what == "list") return List();
    if (what == "question") {
        std::string out = "{\"buttons\":[]";
        ListQuestion(out);
        return out + '}';
    }
    if (what == "device-toolbar") {
        const auto shown = DeviceToolbar();
        if (shown && with == "close") Later(shown, "trigger");
        return shown ? "true" : "false";
    }
    if (what == "press") Press(with);
    else if (what == "files") UseOwnFileDialog(with == "own");
    else if (what == "fill") Fill(with);
    else throw std::runtime_error("Unknown request about plugins");
    return "{}";
}
}
