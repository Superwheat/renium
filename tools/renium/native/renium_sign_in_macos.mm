#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include <atomic>
#include <fcntl.h>
#include <string>
#include <sys/param.h>
#include <unistd.h>

// Studio keeps its sign-in in the shared cookie store. macOS writes a change to
// disk two seconds later, and a process sees another one's change only when its
// main run loop turns. A second Studio then renews with a token that was already
// used, is refused and signs the user out.

@interface NSHTTPCookieStorage (ReniumSignIn)
- (void)_saveCookies;
@end

namespace {
constexpr useconds_t kPollUs = 5000;
constexpr int kRenewalPolls = 5000;
constexpr useconds_t kLateWriteUs = 50000;
constexpr int kLateWritePolls = 50;

using Change = void (*)(id, SEL, NSHTTPCookie*);
using Read = NSArray<NSHTTPCookie*>* (*)(id, SEL, NSURL*);
Change originalSet = nullptr;
Change originalDelete = nullptr;
Read originalRead = nullptr;
std::atomic<bool> signInSeen{false};

NSString* signInKey(NSString* path)
{
    return [path hasPrefix:@"/RobloxStudioAuth/"] ? path.lastPathComponent : nil;
}

// Closing any descriptor of a lock file gives up the lock Studio holds on it,
// so this one stays open. Studio opens its own only when it first renews.
int renewalLock()
{
    static int lock = -1;
    constexpr std::string_view read = "oauth2RefreshToken";
    char path[MAXPATHLEN];
    for (int fd = 0, end = getdtablesize(); lock < 0 && fd < end; ++fd)
    {
        if (fcntl(fd, F_GETPATH, path) != 0)
            continue;
        std::string name = path;
        if (const auto at = name.rfind(read); at != std::string::npos)
            lock = open(name.replace(at, read.size(), "RefreshingAccessTokenMutex").c_str(), O_RDONLY | O_CLOEXEC);
    }
    return lock;
}

void waitForRenewal()
{
    const int lock = renewalLock();
    for (int poll = 0; poll < kRenewalPolls; ++poll)
    {
        struct flock other{};
        other.l_type = F_WRLCK;
        other.l_whence = SEEK_SET;
        if (fcntl(lock, F_GETLK, &other) != 0 || other.l_type == F_UNLCK)
            return;
        usleep(kPollUs);
    }
}

bool otherStudioRuns()
{
    return [NSRunningApplication runningApplicationsWithBundleIdentifier:NSBundle.mainBundle.bundleIdentifier].count > 1;
}

// Studio takes the cookie whose path is its key's; others match the address too.
NSUInteger storedValue(NSArray<NSHTTPCookie*>* cookies, NSURL* url)
{
    for (NSHTTPCookie* cookie in cookies)
        if ([cookie.path isEqualToString:url.path])
            return cookie.value.hash;
    return 0;
}

template <Change* original>
void changeCookie(id store, SEL selector, NSHTTPCookie* cookie)
{
    (*original)(store, selector, cookie);
    if (signInKey(cookie.path))
        [store _saveCookies];
}

NSArray<NSHTTPCookie*>* readCookies(id store, SEL selector, NSURL* url)
{
    NSString* key = signInKey(url.path);
    if (!key)
        return originalRead(store, selector, url);
    signInSeen.store(true, std::memory_order_relaxed);
    if ([key hasPrefix:@"accessToken"])
        waitForRenewal();
    const auto read = [&] {
        [store _saveCookies];
        return originalRead(store, selector, url);
    };
    NSArray<NSHTTPCookie*>* found = read();
    // A renewal reads the expiry, then the token, and the token again when it
    // was refused. A Studio without this helper stores its new one late.
    static thread_local NSUInteger sent = 0;
    if ([key hasPrefix:@"expiresAtSecSinceEpoch"])
        sent = 0;
    else if ([key hasPrefix:@"oauth2RefreshToken"] && !NSThread.isMainThread)
    {
        if (sent && storedValue(found, url) == sent && otherStudioRuns())
            for (int poll = 0; poll < kLateWritePolls && storedValue(found, url) == sent; ++poll)
            {
                usleep(kLateWriteUs);
                found = read();
            }
        sent = storedValue(found, url);
    }
    return found;
}

template <typename Function>
void replace(SEL selector, Function* original, Function replacement)
{
    *original = reinterpret_cast<Function>(method_setImplementation(
        class_getInstanceMethod(NSHTTPCookieStorage.class, selector), reinterpret_cast<IMP>(replacement)));
}
}

extern "C" bool ReniumSignInKept()
{
    return signInSeen.load(std::memory_order_relaxed);
}

extern "C" void ReniumKeepSignIn()
{
    if (![NSHTTPCookieStorage instancesRespondToSelector:@selector(_saveCookies)])
        return;
    replace(@selector(setCookie:), &originalSet, changeCookie<&originalSet>);
    replace(@selector(deleteCookie:), &originalDelete, changeCookie<&originalDelete>);
    replace(@selector(cookiesForURL:), &originalRead, readCookies);
}
