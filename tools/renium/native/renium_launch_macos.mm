#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include <atomic>
#include <cerrno>
#include <mutex>
#include <cstdlib>
#include <cstring>
#include <limits.h>
#include <mach-o/dyld.h>
#include <spawn.h>
#include <unistd.h>

#if defined(__arm64__)
#include "renium_mesh_wait_macos.h"
#include "renium_panels_macos.h"
#include "renium_player_input.h"
#include "renium_saves_macos.h"
#include "renium_settings_wait.h"
#endif
#include "renium_connection_macos.h"
#include "renium_game_mouse_qt.h"
#include "renium_players_macos.h"
#include "renium_test_copy.h"

// Studio's calls of Qt, which this library is not linked with.
extern "C" bool studioRead(void* stream)
    __asm__("__ZN11QDataStream17commitTransactionEv") __attribute__((weak_import));
extern "C" void studioConnect(void* socket, const void* name, int mode)
    __asm__("__ZN12QLocalSocket15connectToServerERK7QString6QFlagsIN9QIODevice12OpenModeFlagEE") __attribute__((weak_import));

namespace {
std::atomic<bool> guarded{false};
char enginePath[PATH_MAX] = {};
char launcherPath[PATH_MAX] = {};

void configurePlayArguments()
{
    // AppKit converts file-looking command arguments into open-document events.
    // A late event can overwrite Studio's StartServer task with EditFile. Qt
    // filters these duplicates only while its application is still launching.
    // These child tasks already parse -localProjectFile themselves; suppress
    // only AppKit's argument conversion, without changing real file-open events
    // or any persistent user preferences.
    @autoreleasepool {
        NSArray<NSString*>* arguments = NSProcessInfo.processInfo.arguments;
        for (NSUInteger index = 1; index + 1 < arguments.count; ++index)
        {
            if (([arguments[index] isEqualToString:@"-task"] ||
                 [arguments[index] isEqualToString:@"--task"]) &&
                ([arguments[index + 1] isEqualToString:@"StartServer"] ||
                 [arguments[index + 1] isEqualToString:@"StartClient"]))
            {
                NSUserDefaults* defaults = NSUserDefaults.standardUserDefaults;
                NSMutableDictionary* domain = [[defaults volatileDomainForName:NSArgumentDomain] mutableCopy];
                domain[@"NSTreatUnknownArgumentsAsOpen"] = @NO;
                [defaults setVolatileDomain:domain forName:NSArgumentDomain];
                [domain release];
                return;
            }
        }
    }
}

void startPlayers()
{
    if (!studioRead || !studioConnect) return;
    renium_players::Arguments server;
    @autoreleasepool {
        for (NSString* argument in NSProcessInfo.processInfo.arguments)
            server.emplace_back(argument.UTF8String);
    }
    renium_test_copy::start(server);
    renium_players::start(server, enginePath, launcherPath);
}

void startPanels()
{
#if defined(__arm64__)
    @autoreleasepool {
        std::string task;
        NSString* before = nil;
        for (NSString* argument in NSProcessInfo.processInfo.arguments)
        {
            if ([before isEqualToString:@"-task"] || [before isEqualToString:@"--task"])
                task = argument.UTF8String;
            before = argument;
        }
        renium_panels::start(task);
        renium_mesh_wait::install();
        renium_settings_wait::install();
        renium_test_copy::install();
        renium_player_input::install();
    }
#endif
}

const char* childExecutable(const char* path)
{
    // QProcess uses the running image path (RobloxStudio.bin), bypassing our
    // signed launcher. Redirect only that exact image through its launcher so
    // Play inherits the same helper. No allocation/locks after fork or vfork.
    return enginePath[0] && std::strcmp(path, enginePath) == 0 ? launcherPath : path;
}

bool backgroundRequest()
{
    // Like the Windows guard, this lasts for the process's lifetime: late
    // dialogs, Play windows and the engine's own focus grabs stay behind
    // until the user selects Studio themselves.
    if (!guarded.load(std::memory_order_relaxed))
        return false;
    NSRunningApplication* foreground = NSWorkspace.sharedWorkspace.frontmostApplication;
    if (!foreground || foreground.processIdentifier == getpid())
        return false;
    // AppKit's user activation remains intact (Dock, Cmd-Tab, clicking a
    // window). Only Studio's own unsolicited requests are suppressed.
    NSEvent* event = NSApp.currentEvent;
    if (event && renium_game_mouse::seconds() - event.timestamp < 0.5)
        switch (event.type)
        {
            case NSEventTypeLeftMouseDown:
            case NSEventTypeRightMouseDown:
            case NSEventTypeKeyDown:
                return false;
            default:
                break;
        }
    return true;
}

// A Play session locks and hides the pointer through CoreGraphics, which acts
// on the whole session regardless of which application is active. Studio's
// own calls are honoured only while Studio is the active application; the
// requested state is remembered and applied when the user switches to Studio,
// and undone when they switch away.
std::mutex pointerLock;
bool pointerOwner = false;
bool associationRequested = true;
int hiddenDisplayCursor = 0;
int hiddenCursor = 0;
void (*originalHide)(id, SEL);
void (*originalUnhide)(id, SEL);

void applyPointerOwnership(bool owner)
{
    std::lock_guard<std::mutex> guard(pointerLock);
    if (pointerOwner == owner) return;
    pointerOwner = owner;
    if (!associationRequested) CGAssociateMouseAndMouseCursorPosition(!owner);
    for (int count = hiddenDisplayCursor; count > 0; --count)
    {
        if (owner) CGDisplayHideCursor(kCGDirectMainDisplay);
        else CGDisplayShowCursor(kCGDirectMainDisplay);
    }
    for (int count = hiddenCursor; count > 0; --count)
    {
        if (owner) originalHide(NSCursor.class, @selector(hide));
        else originalUnhide(NSCursor.class, @selector(unhide));
    }
}

void applyPointerOwnership()
{
    applyPointerOwnership(NSApp.active && !renium_game_mouse::isWithheld());
}

// A game wants the pointer that is kept from it.
void askInVain()
{
    static std::atomic<bool> asked{false};
    if (!NSApp.active || !renium_game_mouse::isWithheld() || asked.exchange(true)) return;
    dispatch_async(dispatch_get_main_queue(), ^{
        asked = false;
        renium_game_mouse::attempt(renium_game_mouse::onAsk);
    });
}

CGError pointerWarp(CGPoint point)
{
    askInVain();
    std::lock_guard<std::mutex> guard(pointerLock);
    return pointerOwner ? CGWarpMouseCursorPosition(point) : kCGErrorSuccess;
}
CGError pointerMove(CGDirectDisplayID display, CGPoint point)
{
    askInVain();
    std::lock_guard<std::mutex> guard(pointerLock);
    return pointerOwner ? CGDisplayMoveCursorToPoint(display, point) : kCGErrorSuccess;
}
CGError pointerAssociate(boolean_t connected)
{
    if (!connected) askInVain();
    std::lock_guard<std::mutex> guard(pointerLock);
    associationRequested = connected;
    return pointerOwner ? CGAssociateMouseAndMouseCursorPosition(connected) : kCGErrorSuccess;
}
CGError pointerHideDisplayCursor(CGDirectDisplayID display)
{
    std::lock_guard<std::mutex> guard(pointerLock);
    ++hiddenDisplayCursor;
    return pointerOwner ? CGDisplayHideCursor(display) : kCGErrorSuccess;
}
CGError pointerShowDisplayCursor(CGDirectDisplayID display)
{
    std::lock_guard<std::mutex> guard(pointerLock);
    if (hiddenDisplayCursor > 0) --hiddenDisplayCursor;
    return pointerOwner ? CGDisplayShowCursor(display) : kCGErrorSuccess;
}
void pointerHide(id cursorClass, SEL selector)
{
    std::lock_guard<std::mutex> guard(pointerLock);
    ++hiddenCursor;
    if (pointerOwner) originalHide(cursorClass, selector);
}
void pointerUnhide(id cursorClass, SEL selector)
{
    std::lock_guard<std::mutex> guard(pointerLock);
    if (hiddenCursor > 0) --hiddenCursor;
    if (pointerOwner) originalUnhide(cursorClass, selector);
}

void installPointerGuard()
{
    originalHide = reinterpret_cast<void (*)(id, SEL)>(method_setImplementation(
        class_getClassMethod(NSCursor.class, @selector(hide)), reinterpret_cast<IMP>(pointerHide)));
    originalUnhide = reinterpret_cast<void (*)(id, SEL)>(method_setImplementation(
        class_getClassMethod(NSCursor.class, @selector(unhide)), reinterpret_cast<IMP>(pointerUnhide)));
    NSNotificationCenter* center = NSNotificationCenter.defaultCenter;
    [center addObserverForName:NSApplicationDidBecomeActiveNotification
                        object:nil
                         queue:nil
                    usingBlock:^(NSNotification*) {
                        // Studio's own requests were suppressed, so the
                        // application became active through the user (Dock,
                        // Cmd-Tab, a click) or the system: the guard is over.
                        guarded.store(false, std::memory_order_relaxed);
                        applyPointerOwnership(!renium_game_mouse::isWithheld());
                        // What it asked for in the background stands.
                        if (!associationRequested) askInVain();
                    }];
    [center addObserverForName:NSApplicationWillResignActiveNotification
                        object:nil
                         queue:nil
                    usingBlock:^(NSNotification*) { applyPointerOwnership(false); }];
}

// The tests that Renium runs here, and whether somebody has clicked into the
// game of the last one.
std::atomic<int> tests{0};
std::atomic<bool> clicked{false};
std::atomic<bool> watchesClicks{false};

// On the thread of Studio's windows.
bool watchClicks()
{
    if (!watchesClicks && renium_game_mouse::connect())
        watchesClicks = [NSEvent
            addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseDown | NSEventMaskRightMouseDown | NSEventMaskOtherMouseDown | NSEventMaskKeyDown
                                         handler:^NSEvent*(NSEvent* event) {
                                             const double at = event.timestamp;
                                             if (event.type == NSEventTypeKeyDown) renium_game_mouse::attempt(renium_game_mouse::onKey);
                                             else renium_game_mouse::attempt([at] { renium_game_mouse::onPress(at); });
                                             return event;
                                         }] != nil;
    return watchesClicks;
}

using Activate = void (*)(id, SEL, BOOL);
using RunningActivate = BOOL (*)(id, SEL, NSApplicationActivationOptions);
using WindowAction = void (*)(id, SEL, id);
using WindowOrder = void (*)(id, SEL, NSWindowOrderingMode, NSInteger);
Activate originalActivate;
RunningActivate originalRunningActivate;
WindowAction originalKeyFront;
void (*originalFrontRegardless)(id, SEL);
WindowOrder originalOrder;

void activate(id app, SEL selector, BOOL ignoreOthers)
{
    if (!backgroundRequest()) originalActivate(app, selector, ignoreOthers);
}
BOOL runningActivate(id app, SEL selector, NSApplicationActivationOptions options)
{
    if ([app processIdentifier] == getpid() && backgroundRequest()) return NO;
    return originalRunningActivate(app, selector, options);
}
void order(id window, SEL selector, NSWindowOrderingMode mode, NSInteger relative)
{
    if (mode == NSWindowAbove && backgroundRequest())
    {
        mode = NSWindowBelow;
        relative = 0;
    }
    originalOrder(window, selector, mode, relative);
}
void keyFront(id window, SEL selector, id sender)
{
    if (backgroundRequest())
        originalOrder(window, @selector(orderWindow:relativeTo:), NSWindowBelow, 0);
    else originalKeyFront(window, selector, sender);
}
void frontRegardless(id window, SEL selector)
{
    if (backgroundRequest())
        originalOrder(window, @selector(orderWindow:relativeTo:), NSWindowBelow, 0);
    else originalFrontRegardless(window, selector);
}
}

namespace renium_game_mouse
{
static bool isWithheld() { return watchesClicks && tests > 0 && !clicked; }

static void give()
{
    clicked = true;
    applyPointerOwnership();
}

static double seconds() { return NSProcessInfo.processInfo.systemUptime; }

static std::atomic<bool> plays{false};
static void tell(bool now) { plays = now; }
}

// Whether what somebody presses goes to the game.
extern "C" bool ReniumPlays() { return renium_game_mouse::plays; }

extern "C" bool ReniumArmLaunchGuard()
{
    // Inherited only by children of this exact Studio. A manually opened,
    // unrelated Studio never receives this opt-in.
    if (setenv("RENIUM_BACKGROUND_LAUNCH", "1", 1) != 0) return false;
    guarded.store(true, std::memory_order_relaxed);
    return true;
}

extern "C" bool ReniumLaunchGuardInstalled()
{
    return originalActivate && originalRunningActivate && originalOrder && originalKeyFront && originalFrontRegardless;
}

// For a Studio that began before the calls in it were known.
extern "C" bool ReniumFindPanels()
{
#if defined(__arm64__)
    const bool changed[] = {renium_panels::install(), renium_mesh_wait::install(), renium_settings_wait::install(),
        renium_test_copy::install(), renium_player_input::install()};
    return std::all_of(std::begin(changed), std::end(changed), [](bool each) { return each; });
#else
    return false;
#endif
}

// A Studio without a window needs nothing else of it.
extern "C" bool ReniumKeepPlayerInput()
{
#if defined(__arm64__)
    return renium_player_input::install();
#else
    return false;
#endif
}

// Renium starts a test here from now on, until it closes this connection.
extern "C" void ReniumHoldPanels()
{
#if defined(__arm64__)
    renium_panels::hold();
#endif
}

extern "C" bool ReniumWantPanels()
{
#if defined(__arm64__)
    renium_panels::wanted = true;
    return !renium_panels::complete(false);
#else
    return false;
#endif
}

extern "C" void ReniumReleasePanelsAfter(int connection)
{
#if defined(__arm64__)
    whenClosed(connection, renium_panels::release);
#else
    close(connection);
#endif
}

// Renium starts a test here, or one that it started runs here now, until it
// closes this connection.
extern "C" void ReniumHoldMouse(bool starts, int connection)
{
    ++tests;
    if (starts) clicked = false;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!watchClicks()) return;
        applyPointerOwnership();
        renium_game_mouse::attempt(starts ? renium_game_mouse::onStart : renium_game_mouse::onJoin);
    });
    whenClosed(connection, [] {
        --tests;
        dispatch_async(dispatch_get_main_queue(), ^{ applyPointerOwnership(); });
    });
}

// Kind 1 separates the saves of this Studio and its tests as the order says, and
// kind 2 ends that.
const char* ReniumSaves(const std::string& order, unsigned kind, std::uint64_t& port)
{
#if defined(__arm64__)
    const char* problem = kind == 1 ? renium_saves::start(order) : kind == 2 ? renium_saves::stop() : nullptr;
    const auto* target = renium_saves::target.load();
    port = target ? target->port : 0;
    return problem;
#else
    (void)order, (void)kind, (void)port;
    return "separate saves need a Mac with an Apple chip";
#endif
}

extern "C" bool ReniumTakeOverSaves()
{
#if defined(__arm64__)
    const char* order = getenv(renium_saves::kOrder);
    return !order || !renium_saves::start(order);
#else
    return true;
#endif
}

extern "C" void ReniumInitializeLaunchGuard()
{
    configurePlayArguments();
    startPanels();
    uint32_t size = sizeof(enginePath);
    if (_NSGetExecutablePath(enginePath, &size) == 0)
    {
        const size_t length = std::strlen(enginePath);
        if (length > 4 && std::strcmp(enginePath + length - 4, ".bin") == 0)
        {
            std::memcpy(launcherPath, enginePath, length - 4);
            launcherPath[length - 4] = '\0';
            if (access(launcherPath, X_OK) != 0) enginePath[0] = '\0';
            else startPlayers();
        }
        else enginePath[0] = '\0';
    }
    else enginePath[0] = '\0';
    originalActivate = reinterpret_cast<Activate>(method_setImplementation(
        class_getInstanceMethod(NSApplication.class, @selector(activateIgnoringOtherApps:)),
        reinterpret_cast<IMP>(activate)));
    originalRunningActivate = reinterpret_cast<RunningActivate>(method_setImplementation(
        class_getInstanceMethod(NSRunningApplication.class, @selector(activateWithOptions:)),
        reinterpret_cast<IMP>(runningActivate)));
    originalOrder = reinterpret_cast<WindowOrder>(method_setImplementation(
        class_getInstanceMethod(NSWindow.class, @selector(orderWindow:relativeTo:)),
        reinterpret_cast<IMP>(order)));
    originalKeyFront = reinterpret_cast<WindowAction>(method_setImplementation(
        class_getInstanceMethod(NSWindow.class, @selector(makeKeyAndOrderFront:)),
        reinterpret_cast<IMP>(keyFront)));
    originalFrontRegardless = reinterpret_cast<decltype(originalFrontRegardless)>(method_setImplementation(
        class_getInstanceMethod(NSWindow.class, @selector(orderFrontRegardless)),
        reinterpret_cast<IMP>(frontRegardless)));
    installPointerGuard();
    if (const char* enabled = getenv("RENIUM_BACKGROUND_LAUNCH"); enabled && *enabled == '1')
        ReniumArmLaunchGuard();
}

static int launchExecv(const char* path, char* const args[])
{
    return execv(childExecutable(path), args);
}
static int launchExecve(const char* path, char* const args[], char* const environment[])
{
    return execve(childExecutable(path), args, environment);
}
static int launchSpawn(pid_t* pid, const char* path, const posix_spawn_file_actions_t* actions,
    const posix_spawnattr_t* attributes, char* const args[], char* const environment[])
{
    if (renium_players::handOver(pid, args)) return 0;
    return posix_spawn(pid, childExecutable(path), actions, attributes, args, environment);
}

static FILE* playerFile(const char* path, const char* mode)
{
    renium_players::onFile(path);
    return fopen(path, mode);
}

static int playerSocket(int family, int kind, int protocol)
{
    renium_players::onSocket(family, kind);
    return socket(family, kind, protocol);
}
static void playerConnect(void* socket, const void* name, int mode)
{
    renium_players::onMessage(name);
    studioConnect(socket, name, mode);
}
static bool playerRead(void* stream)
{
    const bool whole = studioRead(stream);
    renium_players::onRead(whole);
    return whole;
}

// dyld interposition applies to callers outside this image; calls above reach
// libc itself. It requires no writable executable pages or instruction patch.
__attribute__((used, section("__DATA,__interpose")))
static const struct { const void* replacement; const void* original; } spawnInterposes[] = {
    { reinterpret_cast<const void*>(launchExecv), reinterpret_cast<const void*>(execv) },
    { reinterpret_cast<const void*>(launchExecve), reinterpret_cast<const void*>(execve) },
    { reinterpret_cast<const void*>(launchSpawn), reinterpret_cast<const void*>(posix_spawn) },
    { reinterpret_cast<const void*>(renium_players::bindTo), reinterpret_cast<const void*>(bind) },
    { reinterpret_cast<const void*>(playerSocket), reinterpret_cast<const void*>(socket) },
    { reinterpret_cast<const void*>(playerFile), reinterpret_cast<const void*>(fopen) },
    { reinterpret_cast<const void*>(playerConnect), reinterpret_cast<const void*>(studioConnect) },
    { reinterpret_cast<const void*>(playerRead), reinterpret_cast<const void*>(studioRead) },
    { reinterpret_cast<const void*>(pointerWarp), reinterpret_cast<const void*>(CGWarpMouseCursorPosition) },
    { reinterpret_cast<const void*>(pointerMove), reinterpret_cast<const void*>(CGDisplayMoveCursorToPoint) },
    { reinterpret_cast<const void*>(pointerAssociate), reinterpret_cast<const void*>(CGAssociateMouseAndMouseCursorPosition) },
    { reinterpret_cast<const void*>(pointerHideDisplayCursor), reinterpret_cast<const void*>(CGDisplayHideCursor) },
    { reinterpret_cast<const void*>(pointerShowDisplayCursor), reinterpret_cast<const void*>(CGDisplayShowCursor) },
};
