#pragma once

#include "renium_game_mouse.h"
#include "renium_studio_windows.h"

namespace renium_game_mouse
{
using renium_plugins::StudioQtSymbol;

static void* focused()
{
    return renium_plugins::Qt<void*()>(
        RENIUM_QT("Widgets", "?focusWidget@QApplication@@SAPEAVQWidget@@XZ", "_ZN12QApplication11focusWidgetEv"));
}

static void* under()
{
    renium_plugins::Spot at{};
    renium_plugins::Function(at, RENIUM_QT("Gui", "?pos@QCursor@@SA?AVQPoint@@XZ", "_ZN7QCursor3posEv"));
    return renium_plugins::Qt<void*(const renium_plugins::Spot*)>(
        RENIUM_QT("Widgets", "?widgetAt@QApplication@@SAPEAVQWidget@@AEBVQPoint@@@Z", "_ZN12QApplication8widgetAtERK6QPoint"), &at);
}

static void focus(void* widget) { renium_plugins::focus::Set(widget); }

static bool isGame(const void* widget)
{
    // Studio's ribbon and panels are of this kind too.
    return renium_plugins::IsEngine(widget) && renium_plugins::Reads(widget, "objectName") == "QEngineWidget";
}

static bool isShown(const void* widget)
{
    return renium_plugins::Lives(widget) && renium_plugins::Holds(widget, "visible");
}

static void* instead(const void* game, void* before)
{
    using namespace renium_plugins;
    void* const window = WindowOf(game);
    return before && Lives(before) && !isGame(before) && Holds(before, "visible") && WindowOf(before) == window ? before : window;
}

// What Qt calls for a function connected to a signal (its QSlotObjectBase).
struct Slot
{
    int references;
    void (*run)(int operation, Slot*, void* receiver, void** arguments, bool* equal);
};

// Qt's handle of a connection, kept for good.
struct Connection
{
    void* data = nullptr;
    ~Connection() {}
};

static void onFocusChanged(int operation, Slot*, void*, void** arguments, bool*)
{
    constexpr int kCall = 1;
    if (operation != kCall)
        return;
    try { onFocus(*static_cast<void**>(arguments[1]), *static_cast<void**>(arguments[2])); }
    catch (...) {}
}

// Hears of the focus from now on, if Studio's Qt has all that this takes.
static bool connect()
{
    static const bool connected = [] {
        try
        {
            constexpr int kDirect = 1;
            isGame(focused());
            under();
            static Slot slot{1, onFocusChanged};
            void* signal[]{
                RENIUM_QT("Widgets", "?focusChanged@QApplication@@QEAAXPEAVQWidget@@0@Z", "_ZN12QApplication12focusChangedEP7QWidgetS1_"),
                nullptr};
            void* const application = renium_plugins::quiet::Application();
            Connection connection;
            renium_plugins::Function(connection,
                RENIUM_QT("Core",
                    "?connectImpl@QObject@@CA?AVConnection@QMetaObject@@PEBV1@PEAPEAX01PEAVQSlotObjectBase@QtPrivate@@W4ConnectionType@Qt@@PEBHPEBU3@@Z",
                    "_ZN7QObject11connectImplEPKS_PPvS1_S3_PN9QtPrivate15QSlotObjectBaseEN2Qt14ConnectionTypeEPKiPK11QMetaObject"),
                static_cast<const void*>(application), static_cast<void**>(signal), static_cast<const void*>(application),
                static_cast<void**>(nullptr), &slot, kDirect, static_cast<const int*>(nullptr),
                static_cast<const void*>(
                    RENIUM_QT("Widgets", "?staticMetaObject@QApplication@@2UQMetaObject@@B", "_ZN12QApplication16staticMetaObjectE")));
            return connection.data != nullptr;
        }
        catch (...) { return false; }
    }();
    return connected;
}

// Runs one of the above, whose failure leaves all as it is in Studio.
template <class Step>
static void attempt(Step step)
{
    try { step(); }
    catch (...) {}
}
}
