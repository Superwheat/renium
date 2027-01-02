// This program plays Studio on a Mac, in front of the user's windows and behind
// them: what it asks of its windows and of the pointer goes through the guard.
#import <AppKit/AppKit.h>
#include <cstdio>
#include <sys/socket.h>

static struct
{
    int warps = 0, hidden = 0, cursor = 0;
    bool connected = true;
} pointer;

static CGError warp(CGPoint) { ++pointer.warps; return kCGErrorSuccess; }
static CGError moveTo(CGDirectDisplayID, CGPoint) { ++pointer.warps; return kCGErrorSuccess; }
static CGError associate(boolean_t connected) { pointer.connected = connected; return kCGErrorSuccess; }
static CGError hideOn(CGDirectDisplayID) { ++pointer.hidden; return kCGErrorSuccess; }
static CGError showOn(CGDirectDisplayID) { --pointer.hidden; return kCGErrorSuccess; }

@interface Played : NSObject
@property BOOL active;
@property pid_t processIdentifier;
@property(retain) NSEvent* currentEvent;
@property(retain) NSMenu* mainMenu;
@end
@implementation Played
@end
static Played* studio = [Played new];
static Played* inFront = [Played new];

extern "C" bool ReniumStudioIsActive() { return studio.active; }

static double usedAgo = 5;
static double sinceLast(CGEventSourceStateID, CGEventType) { return usedAgo; }

#define CGEventSourceSecondsSinceLastEventType sinceLast
#define NSApp studio
#define CGWarpMouseCursorPosition warp
#define CGDisplayMoveCursorToPoint moveTo
#define CGAssociateMouseAndMouseCursorPosition associate
#define CGDisplayHideCursor hideOn
#define CGDisplayShowCursor showOn
#include "../renium_launch_macos.mm"

static int failures = 0;

static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

static void come()
{
    inFront.processIdentifier = getpid();
    studio.active = YES;
    [NSNotificationCenter.defaultCenter postNotificationName:NSApplicationDidBecomeActiveNotification object:nil];
}

static void leave()
{
    [NSNotificationCenter.defaultCenter postNotificationName:NSApplicationWillResignActiveNotification object:nil];
    studio.active = NO;
    inFront.processIdentifier = 1;
}

// What a game does that turns its camera with the mouse, and when it ends.
static void lock()
{
    pointerAssociate(false);
    pointerHideDisplayCursor(0);
    [NSCursor hide];
    pointerWarp({});
    pointerMove(0, {});
}

static void unlock()
{
    pointerAssociate(true);
    pointerShowDisplayCursor(0);
    [NSCursor unhide];
}

static bool isFree() { return pointer.connected && !pointer.hidden && !pointer.cursor; }
static bool isHeld() { return !pointer.connected && pointer.hidden == 1 && pointer.cursor == 1; }

static void thePointerIsOfWhoIsInFront()
{
    lock();
    check(isFree() && !pointer.warps, "a game in the background takes the pointer");
    come();
    check(isHeld(), "a game does not get the pointer once somebody comes to it");
    pointerWarp({});
    check(pointer.warps == 1, "a game in front does not move the pointer");
    leave();
    check(isFree(), "a game keeps the pointer of somebody who left");
    unlock();
    come();
    check(isFree(), "a game that let go in the background takes the pointer later");
    lock();
    check(isHeld(), "a game in front does not get the pointer");
    unlock();
    check(isFree(), "a game in front does not let go of the pointer");
    leave();
}

// Runs all that the main queue has to do until now, however busy the Mac is.
static void runMainQueue()
{
    __block bool ran = false;
    dispatch_async(dispatch_get_main_queue(), ^{ ran = true; });
    for (int turn = 0; turn < 3 && !ran; ++turn)
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 10, true);
    check(ran, "the main queue does nothing for 30 seconds");
}

static void aTestHasItOnlyOfSomebodyWhoClicked()
{
    int ends[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, ends);
    watchesClicks = true;
    come();
    ReniumHoldMouse(true, ends[1]);
    runMainQueue();
    lock();
    check(isFree(), "a test takes the pointer of somebody who is in Studio");
    leave();
    come();
    check(isFree(), "a test takes the pointer of somebody who comes to Studio");
    renium_game_mouse::give();
    check(isHeld(), "a click into a test does not give it the pointer");
    leave();
    come();
    check(isHeld(), "a test forgets that somebody clicked into it");
    unlock();
    int next[2];
    socketpair(AF_UNIX, SOCK_STREAM, 0, next);
    ReniumHoldMouse(true, next[1]);
    runMainQueue();
    lock();
    check(isFree(), "the next test has the pointer by the click into the one before");
    close(ends[0]);
    close(next[0]);
    // Other threads notice that the connections closed.
    for (int turn = 0; turn < 2000 && !isHeld(); ++turn)
    {
        usleep(5000);
        runMainQueue();
    }
    check(isHeld(), "a game of the user does not get the pointer after a test");
    unlock();
    leave();
}

// The panels for people load once somebody comes to the window, without a click,
// and not for a window that is in front with nobody there.
static void panelsWaitForSomebody()
{
#if defined(__arm64__)
    for (const bool withTest : {false, true})
        for (const bool front : {false, true})
            for (const double ago : {0.1, 5.0})
            {
                renium_panels::cameWithTest = withTest;
                studio.active = front;
                usedAgo = ago;
                check(renium_panels::isLookedAt() == (front && ago < 1), "the panels for people come at the wrong moment");
            }
    renium_panels::cameWithTest = false;
    studio.active = NO;
#endif
}

static NSString* asked = @"";

static NSEvent* clickAt(double time)
{
    return [NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSZeroPoint modifierFlags:0 timestamp:time
                          windowNumber:0 context:nil eventNumber:0 clickCount:1 pressure:1];
}

static NSString* studioAsks()
{
    asked = @"";
    activate(nil, nullptr, YES);
    runningActivate(studio, nullptr, 0);
    keyFront(nil, nullptr, nil);
    frontRegardless(nil, nullptr);
    order(nil, nullptr, NSWindowAbove, 7);
    return asked;
}

static void windowsStayBehindUntilSomebodyComes()
{
    originalActivate = [](id, SEL, BOOL) { asked = [asked stringByAppendingString:@"activate "]; };
    originalRunningActivate = [](id, SEL, NSApplicationActivationOptions) -> BOOL { asked = [asked stringByAppendingString:@"running "]; return YES; };
    originalKeyFront = [](id, SEL, id) { asked = [asked stringByAppendingString:@"key "]; };
    originalFrontRegardless = [](id, SEL) { asked = [asked stringByAppendingString:@"front "]; };
    originalOrder = [](id, SEL, NSWindowOrderingMode mode, NSInteger relative) {
        asked = [asked stringByAppendingFormat:@"%s%ld ", mode == NSWindowAbove ? "above" : "below", static_cast<long>(relative)];
    };
    NSString* const all = @"activate running key front above7 ";
    studio.processIdentifier = getpid();
    check([studioAsks() isEqual:all], "a Studio of the user does not come to the front");
    check(ReniumArmLaunchGuard() && !std::strcmp(getenv("RENIUM_BACKGROUND_LAUNCH"), "1"), "the windows of a test are not guarded");
    check([studioAsks() isEqual:@"below0 below0 below0 "], "a Studio in the background comes to the front");
    const double now = NSProcessInfo.processInfo.systemUptime;
    studio.currentEvent = clickAt(now - 5);
    check([studioAsks() isEqual:@"below0 below0 below0 "], "a Studio comes to the front by a click of before");
    studio.currentEvent = clickAt(now);
    check([studioAsks() isEqual:all], "a click of the user does not bring a window to the front");
    studio.currentEvent = nil;
    come();
    leave();
    check([studioAsks() isEqual:all], "a Studio that the user chose still stays behind");
}

int main()
{
    @autoreleasepool {
        inFront.processIdentifier = 1;
        method_setImplementation(class_getInstanceMethod(NSWorkspace.class, @selector(frontmostApplication)),
            imp_implementationWithBlock(^id(id) { return inFront; }));
        installPointerGuard();
        originalHide = [](id, SEL) { ++pointer.cursor; };
        originalUnhide = [](id, SEL) { --pointer.cursor; };
        thePointerIsOfWhoIsInFront();
        aTestHasItOnlyOfSomebodyWhoClicked();
        panelsWaitForSomebody();
        windowsStayBehindUntilSomebodyComes();
    }
    return failures;
}
