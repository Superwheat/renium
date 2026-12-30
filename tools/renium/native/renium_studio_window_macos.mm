#import <AppKit/AppKit.h>
#include <libproc.h>
#include <sys/proc_info.h>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <functional>
#include <memory>
#include <mutex>
#include <optional>
#include <stdexcept>
#include <string>
#include <type_traits>
#include <vector>
#include <atomic>
#include <dlfcn.h>
#include "renium_studio_plugins.h"

namespace {
// Laid out like QtPrivate::QSlotObjectBase, which Qt frees after its call.
struct QtCall {
    std::atomic<int> references{1};
    void (*run)(int, QtCall*, void*, void**, bool*) = [](int what, QtCall* self, void*, void**, bool*) {
        if (what == 0) delete self;
        if (what == 1) self->task();
    };
    std::function<void()> task;
};

// Qt's Cocoa event source can keep servicing render events without draining
// libdispatch's main queue. Run-loop blocks run between those source batches,
// on the same UI thread that serializes closing a DataModel. Waking the loop
// neither activates a window nor injects input. A Studio without a window has
// an event loop of Qt's own, which runs no such blocks.
void QueueOnUiThread(std::function<void()> task) {
    if (getenv("RENIUM_NATIVE_DIR")) {
        const auto application = static_cast<void**>(dlsym(RTLD_DEFAULT, "_ZN16QCoreApplication4selfE"));
        const auto invoke = reinterpret_cast<bool(*)(void*, QtCall*, int, void*)>(dlsym(RTLD_DEFAULT,
            "_ZN11QMetaObject16invokeMethodImplEP7QObjectPN9QtPrivate15QSlotObjectBaseEN2Qt14ConnectionTypeEPv"));
        if (!application || !*application || !invoke) throw std::runtime_error("Qt's event queue is unavailable");
        invoke(*application, new QtCall{.task = std::move(task)}, 2, nullptr); // Qt::QueuedConnection
        return;
    }
    auto loop = CFRunLoopGetMain();
    CFRunLoopPerformBlock(loop, kCFRunLoopCommonModes, ^{ task(); });
    CFRunLoopWakeUp(loop);
}

template <typename Fn>
void RunOnUiThread(Fn&& fn, std::chrono::milliseconds limit = std::chrono::seconds(3)) {
    if ([NSThread isMainThread]) {
        fn();
        return;
    }
    struct State {
        std::mutex mutex;
        std::condition_variable cv;
        bool done = false;
        bool abandoned = false;
        std::string error;
    };
    auto state = std::make_shared<State>();
    auto task = std::make_shared<std::decay_t<Fn>>(std::forward<Fn>(fn));
    QueueOnUiThread([state, task] {
        std::unique_lock lock(state->mutex);
        if (state->abandoned) return;
        lock.unlock();
        std::string failure;
        @autoreleasepool {
            try { (*task)(); }
            catch (const std::exception& e) { failure = e.what(); }
            catch (...) { failure = "Studio UI task raised an unknown exception"; }
        }
        lock.lock();
        state->error = std::move(failure);
        state->done = true;
        state->cv.notify_one();
    });
    std::unique_lock lock(state->mutex);
    if (!state->cv.wait_for(lock, limit, [&] { return state->done; })) {
        state->abandoned = true;
        throw std::runtime_error("Studio UI thread did not respond in time");
    }
    if (!state->error.empty()) throw std::runtime_error(state->error);
}
struct QtObjects {
    struct Data { std::atomic<int> refs; int allocated, begin, end; void* items[1]; };
    Data* data = static_cast<Data*>(dlsym(RTLD_DEFAULT, "_ZN9QListData11shared_nullE"));
    ~QtObjects() {
        if (data && data->refs.load() != -1 && data->refs.fetch_sub(1) == 1) {
            const auto dispose = reinterpret_cast<void(*)(void*)>(dlsym(RTLD_DEFAULT, "_ZN9QListData7disposeEPNS_4DataE"));
            if (dispose) dispose(data);
        }
    }
    Data* checked() const {
        if (!data || data->begin < 0 || data->end < data->begin || data->end > data->allocated || data->allocated > 4096)
            throw std::runtime_error("Qt object list changed");
        return data;
    }
};
struct QtText {
    void* data = nullptr;
    ~QtText() {
        if (data) {
            auto refs = static_cast<std::atomic<int>*>(data);
            if (refs->load() != -1 && refs->fetch_sub(1) == 1) {
                const auto dispose = reinterpret_cast<void(*)(void*, std::size_t, std::size_t)>(
                    dlsym(RTLD_DEFAULT, "_ZN10QArrayData10deallocateEPS_mm"));
                if (dispose) dispose(data, 2, 8);
            }
        }
    }
};
struct Request {
    std::uint32_t version, size, action, window;
    std::uint64_t token;
    std::uint32_t hostPid, reserved;
    std::uint64_t hostSeconds, hostMicros;
    char ordinary[1024], next[1024];
};
static_assert(sizeof(Request) == 2096);
NSWindow* window(std::uint32_t number) {
    NSWindow* result = nil;
    for (NSWindow* candidate in NSApp.windows) {
        if (number ? candidate.windowNumber != number :
            (!candidate.visible || candidate.level != NSNormalWindowLevel || [candidate isKindOfClass:NSPanel.class]
                || !(candidate.styleMask & NSWindowStyleMaskTitled) || !(candidate.styleMask & NSWindowStyleMaskResizable)
                || !candidate.title.length)) continue;
        if (result) throw std::runtime_error("Studio has multiple document windows");
        result = candidate;
    }
    if (!result) throw std::runtime_error("Studio document window ended");
    return result;
}
void handle(Request& r) {
    if (r.version != 1 || r.size != sizeof(r) || r.action != 1 || r.reserved)
        throw std::runtime_error("Incompatible Mac Studio window request");
    const auto selected = window(r.window);
    const char* title = selected.title.UTF8String;
    if (!title || std::strlen(title) >= sizeof(r.ordinary)) throw std::runtime_error("Studio title exceeds its bound");
    r.window = static_cast<std::uint32_t>(selected.windowNumber);
    std::strcpy(r.ordinary, title);
}
}


void ReniumStudioUiTask(void* context, void (*task)(void*)) {
    QueueOnUiThread([context, task] { task(context); });
}

// Resolve Qt's existing top-level widget to the Cocoa window already owned by
// the daemon. Qt 5's public list/QString ABI is independent of Studio.
void* ReniumStudioWindowWidget(std::uint32_t number) {
    auto selected = std::make_shared<void*>(nullptr);
    RunOnUiThread([selected, number] {
        auto top = reinterpret_cast<QtObjects(*)()>(dlsym(RTLD_DEFAULT, "_ZN12QApplication15topLevelWidgetsEv"));
        auto winId = reinterpret_cast<void*(*)(void*)>(dlsym(RTLD_DEFAULT, "_ZNK7QWidget5winIdEv"));
        if (!top || !winId) throw std::runtime_error("Qt window lookup is unavailable");
        const auto widgets = top();
        auto data = widgets.checked();
        for (int i = data->begin; i < data->end; ++i) {
            auto widget = data->items[i];
            auto view = static_cast<NSView*>(winId(widget));
            if (view.window.windowNumber == number) {
                if (*selected) throw std::runtime_error("Client has duplicate native windows");
                *selected = widget;
            }
        }
    });
    return *selected;
}

void ReniumStudioAction(const std::string& payload, std::vector<unsigned char>& output) {
    struct Action { std::uint32_t version, size, window, found; char name[96]; };
    static_assert(sizeof(Action) == 112);
    if (payload.size() != sizeof(Action)) throw std::runtime_error("Truncated Mac Studio action");
    auto r = std::make_shared<Action>();
    std::memcpy(r.get(), payload.data(), sizeof(*r));
    // Version 2 is a read-only lookup. Older helpers reject it before looking
    // up or activating an action, so a compatibility probe cannot start Play.
    const bool probe = r->version == 2;
    if ((!probe && r->version != 1) || r->size != sizeof(*r) || !r->window || !r->name[0] || r->name[95])
        throw std::runtime_error("Invalid Mac Studio action");
    RunOnUiThread([r, probe] {
        auto root = ReniumStudioWindowWidget(r->window);
        auto text = reinterpret_cast<QtText(*)(const char*, int)>(dlsym(RTLD_DEFAULT, "_ZN7QString15fromUtf8_helperEPKci"));
        auto find = reinterpret_cast<void(*)(const void*, const QtText&, const void*, QtObjects*, int)>(
            dlsym(RTLD_DEFAULT, "_Z23qt_qFindChildren_helperPK7QObjectRK7QStringRK11QMetaObjectP5QListIPvE6QFlagsIN2Qt15FindChildOptionEE"));
        auto meta = dlsym(RTLD_DEFAULT, "_ZN7QAction16staticMetaObjectE");
        auto enabled = reinterpret_cast<bool(*)(const void*)>(dlsym(RTLD_DEFAULT, "_ZNK7QAction9isEnabledEv"));
        auto activate = reinterpret_cast<void(*)(void*, int)>(dlsym(RTLD_DEFAULT, "_ZN7QAction8activateENS_11ActionEventE"));
        QtObjects actions;
        if (!root || !text || !find || !meta || !enabled || !activate || !actions.data)
            throw std::runtime_error("Qt named Studio action lookup is unavailable");
        const auto name = text(r->name, static_cast<int>(std::strlen(r->name)));
        find(root, name, meta, &actions, 1); // Qt::FindChildrenRecursively
        const auto data = actions.checked();
        r->found = static_cast<std::uint32_t>(data->end - data->begin);
        if (r->found != 1) throw std::runtime_error("Studio action does not have one window owner");
        auto action = data->items[data->begin];
        if (!probe) {
            if (!enabled(action)) throw std::runtime_error("Studio action is disabled right now");
            // Studio saves inside its action, for seconds in a large place, so
            // the caller has its answer first.
            QueueOnUiThread([activate, action] {
                try { activate(action, 0); } catch (...) {} // QAction::Trigger
            });
        }
    });
    output.resize(sizeof(*r)); std::memcpy(output.data(), r.get(), sizeof(*r));
}

void ReniumStudioPluginsRequest(const std::string& payload, std::vector<unsigned char>& output) {
    auto answer = std::make_shared<std::string>();
    // This is asked again and again, and other requests wait for its end.
    const std::chrono::milliseconds limit(payload == "question" ? 250 : 3000);
    RunOnUiThread([answer, payload] { *answer = renium_plugins::ReniumStudioPlugins(payload); }, limit);
    output.assign(answer->begin(), answer->end());
}

namespace {
// Where the document's 3D view stands in its window, in the pixels of the
// screen; without a window while it is hidden or covered.
struct ViewPlace {
    // `scale` asks for a new search; then it is how many pixels of the screen
    // stand for one of Studio's.
    std::uint32_t version = 1, size = sizeof(ViewPlace), scale = 0, window = 0;
    std::uint64_t view = 0;
    std::int32_t width = 0, height = 0, left = 0, top = 0, across = 0, down = 0;
};
static_assert(sizeof(ViewPlace) == 48);
using Clock = std::chrono::steady_clock;
std::mutex viewMutex;
ViewPlace viewPlace;
Clock::time_point viewAsked;
bool viewWatched = false;

NSPointerArray* KnownView() {
    static NSPointerArray* known = [[NSPointerArray weakObjectsPointerArray] retain];
    return known;
}

ViewPlace PlaceOfView() {
    ViewPlace place;
    NSView* view = KnownView().count ? static_cast<NSView*>([KnownView() pointerAtIndex:0]) : nil;
    NSWindow* window = view.window;
    if (!window.visible || window.miniaturized || view.hiddenOrHasHiddenAncestor) return place;
    const NSRect shown = NSIntersectionRect(view.visibleRect, view.bounds);
    if (NSIsEmptyRect(shown)) return place;
    // Right over it lies the clear frame of a simulated phone, and over everything
    // a clear view that moves the window, which is not Qt's.
    for (NSView* branch = view.superview; branch.superview; branch = branch.superview) {
        bool above = false;
        for (NSView* other in branch.superview.subviews) {
            if (above && !other.hidden && [other isKindOfClass:view.class]
                && NSIntersectsRect([other convertRect:other.bounds toView:view], shown)) return place;
            above = above || other == branch;
        }
    }
    const CGFloat scale = window.backingScaleFactor;
    const auto pixels = [scale](CGFloat points) { return static_cast<std::int32_t>(std::lround(points * scale)); };
    const NSRect inside = [view convertRect:shown toView:nil];
    place.window = static_cast<std::uint32_t>(window.windowNumber);
    place.view = reinterpret_cast<std::uintptr_t>(view);
    place.scale = static_cast<std::uint32_t>(scale);
    place.width = pixels(view.bounds.size.width);
    place.height = pixels(view.bounds.size.height);
    place.left = pixels(NSMinX(inside));
    place.top = pixels(window.frame.size.height - NSMaxY(inside));
    place.across = pixels(inside.size.width);
    place.down = pixels(inside.size.height);
    return place;
}

// A game keeps the UI thread busy, so that thread notes the place whenever it
// has done some work, before anything of that is drawn, for as long as someone
// asks. Nobody has to wait for it then.
void WatchView() {
    if (viewWatched) return;
    viewWatched = true;
    auto watch = CFRunLoopObserverCreateWithHandler(nullptr, kCFRunLoopBeforeWaiting | kCFRunLoopBeforeSources, true, 0,
        ^(CFRunLoopObserverRef observer, CFRunLoopActivity) {
            std::lock_guard lock(viewMutex);
            const bool wanted = Clock::now() - viewAsked < std::chrono::seconds(2);
            viewPlace = wanted ? PlaceOfView() : ViewPlace{};
            if (wanted) return;
            viewWatched = false;
            CFRunLoopObserverInvalidate(observer);
        });
    CFRunLoopAddObserver(CFRunLoopGetMain(), watch, kCFRunLoopCommonModes);
    CFRelease(watch);
}

void FindView() {
    auto text = reinterpret_cast<QtText(*)(const char*, int)>(dlsym(RTLD_DEFAULT, "_ZN7QString15fromUtf8_helperEPKci"));
    auto find = reinterpret_cast<void(*)(const void*, const QtText&, const void*, QtObjects*, int)>(
        dlsym(RTLD_DEFAULT, "_Z23qt_qFindChildren_helperPK7QObjectRK7QStringRK11QMetaObjectP5QListIPvE6QFlagsIN2Qt15FindChildOptionEE"));
    auto meta = dlsym(RTLD_DEFAULT, "_ZN7QWidget16staticMetaObjectE");
    auto winId = reinterpret_cast<void*(*)(void*)>(dlsym(RTLD_DEFAULT, "_ZNK7QWidget5winIdEv"));
    auto root = ReniumStudioWindowWidget(static_cast<std::uint32_t>(window(0).windowNumber));
    QtObjects widgets;
    if (!root || !text || !find || !meta || !winId || !widgets.data)
        throw std::runtime_error("Qt view lookup is unavailable");
    constexpr char name[] = "QEngineWidget";
    find(root, text(name, sizeof(name) - 1), meta, &widgets, 1); // Qt::FindChildrenRecursively
    KnownView().count = 0;
    const auto data = widgets.checked();
    for (int i = data->begin; i < data->end; ++i) {
        auto view = static_cast<NSView*>(winId(data->items[i]));
        if (view.hiddenOrHasHiddenAncestor) continue;
        if (KnownView().count) throw std::runtime_error("Studio shows several 3D views");
        [KnownView() addPointer:view];
    }
}
}

void ReniumStudioView(const std::string& payload, std::vector<unsigned char>& output) {
    ViewPlace asked;
    if (payload.size() != sizeof(asked)) throw std::runtime_error("Truncated Mac Studio view request");
    std::memcpy(&asked, payload.data(), sizeof(asked));
    if (asked.version != 1 || asked.size != sizeof(asked)) throw std::runtime_error("Incompatible Mac Studio view request");
    { std::lock_guard lock(viewMutex); viewAsked = Clock::now(); }
    if (asked.scale) RunOnUiThread([] {
        FindView();
        WatchView();
        std::lock_guard lock(viewMutex);
        viewPlace = PlaceOfView();
    });
    std::lock_guard lock(viewMutex);
    output.resize(sizeof(viewPlace));
    std::memcpy(output.data(), &viewPlace, sizeof(viewPlace));
}

// AppKit work is restricted to reading this process's existing window on its
// UI thread. No activation, ordering, resizing, or Accessibility permission is involved.
void ReniumStudioWindow(const std::string& payload, std::vector<unsigned char>& output) {
    if (payload.size() != sizeof(Request)) throw std::runtime_error("Truncated Mac Studio window request");
    auto r = std::make_shared<Request>();
    std::memcpy(r.get(), payload.data(), sizeof(*r));
    RunOnUiThread([r] { handle(*r); });
    output.resize(sizeof(*r));
    std::memcpy(output.data(), r.get(), sizeof(*r));
}
