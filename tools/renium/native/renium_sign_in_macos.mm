#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include <atomic>
#include <fcntl.h>
#include <string>
#include <sys/file.h>
#include <sys/param.h>
#include <time.h>
#include <unistd.h>

// Studio keeps its sign-in in the shared cookie store. macOS writes a change to
// disk two seconds later, and a process sees another one's change only when its
// main run loop turns. A second Studio then renews with a token that was already
// used, is refused and signs the user out.
//
// Studio also reads its access token first and takes its renewal lock after
// that. When another Studio renewed in between, it finds the sign-in renewed,
// stays with the old token and is refused as well. So Studios take turns from
// that read until they hold the lock, and no turn begins while another Studio
// renews. The lock itself is only looked at.

@interface NSHTTPCookieStorage (ReniumSignIn)
- (void)_saveCookies;
@end

namespace {
constexpr useconds_t kPollUs = 5000;
constexpr uint64_t kRenewalNs = 25 * NSEC_PER_SEC;
// Studio renews a token that has less than a minute left.
constexpr time_t kExpiringSeconds = 120;
constexpr useconds_t kLateWriteUs = 50000;
constexpr int kLateWritePolls = 50;

using Change = void (*)(id, SEL, NSHTTPCookie*);
using Read = NSArray<NSHTTPCookie*>* (*)(id, SEL, NSURL*);
Change originalSet = nullptr;
Change originalDelete = nullptr;
Read originalRead = nullptr;
std::atomic<bool> signInSeen{false};
std::atomic<bool> storeKeeps{true};

NSString* signInKey(NSString* path)
{
    return [path hasPrefix:@"/RobloxStudioAuth/"] ? path.lastPathComponent : nil;
}

// Studio opens this file only when it first renews, but the one beside it
// before it signs in.
std::string renewalFile()
{
    constexpr std::string_view read = "oauth2RefreshToken";
    char path[MAXPATHLEN];
    for (int fd = 0, end = getdtablesize(); fd < end; ++fd)
    {
        if (fcntl(fd, F_GETPATH, path) != 0)
            continue;
        std::string name = path;
        if (const auto at = name.rfind(read); at != std::string::npos)
            return name.replace(at, read.size(), "RefreshingAccessTokenMutex");
    }
    return {};
}

// Closing any descriptor of a lock file gives up the lock Studio holds on it,
// so this one stays open.
bool otherRenews(const std::string& file)
{
    static int lock = -1;
    if (lock < 0)
        lock = open(file.c_str(), O_RDONLY | O_CLOEXEC);
    struct flock other{};
    other.l_type = F_WRLCK;
    other.l_whence = SEEK_SET;
    return fcntl(lock, F_GETLK, &other) == 0 && other.l_type != F_UNLCK;
}

bool otherStudioRuns()
{
    return [NSRunningApplication runningApplicationsWithBundleIdentifier:NSBundle.mainBundle.bundleIdentifier].count > 1;
}

// Studio takes the cookie whose path is its key's; others match the address too.
NSString* storedValue(NSArray<NSHTTPCookie*>* cookies, NSURL* url)
{
    for (NSHTTPCookie* cookie in cookies)
        if ([cookie.path isEqualToString:url.path])
            return cookie.value;
    return nil;
}

NSArray<NSHTTPCookie*>* readStored(id store, SEL selector, NSURL* url)
{
    if (storeKeeps)
        [store _saveCookies];
    return originalRead(store, selector, url);
}

// The turn is a lock on the folder of Studio's lock files.
void takeTurn(id store, SEL selector, NSURL* url)
{
    static std::string file;
    static int turn = -1;
    if (turn < 0)
    {
        file = renewalFile();
        turn = open(file.substr(0, file.rfind('/')).c_str(), O_RDONLY | O_CLOEXEC);
        if (turn < 0)
            return;
    }
    const uint64_t end = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + kRenewalNs;
    while (flock(turn, LOCK_EX | LOCK_NB) != 0 || otherRenews(file))
    {
        flock(turn, LOCK_UN);
        if (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) > end)
            return;
        usleep(kPollUs);
    }
    NSURL* expiry = [NSURL URLWithString:[url.absoluteString stringByReplacingOccurrencesOfString:@"accessToken" withString:@"expiresAtSecSinceEpoch"]];
    if (storedValue(readStored(store, selector, expiry), expiry).longLongValue > time(nullptr) + kExpiringSeconds)
        flock(turn, LOCK_UN);
    else // Studio takes its lock before its main loop turns.
        dispatch_async(dispatch_get_main_queue(), ^{ flock(turn, LOCK_UN); });
}

template <Change* original>
void changeCookie(id store, SEL selector, NSHTTPCookie* cookie)
{
    (*original)(store, selector, cookie);
    if (!signInKey(cookie.path) || !storeKeeps)
        return;
    NSURL* url = [NSURL URLWithString:[NSString stringWithFormat:@"https://%@%@", cookie.domain, cookie.path]];
    const auto value = [&] { return storedValue(originalRead(store, @selector(cookiesForURL:), url), url); };
    NSString* changed = value();
    [store _saveCookies];
    [store _saveCookies];
    NSString* kept = value();
    if (kept == changed || [kept isEqualToString:changed])
        return;
    // The disk is full: the second save took the old sign-in over from it.
    // Studio alone keeps the change until it closes.
    storeKeeps = false;
    (*original)(store, selector, cookie);
}

NSArray<NSHTTPCookie*>* readCookies(id store, SEL selector, NSURL* url)
{
    NSString* key = signInKey(url.path);
    if (!key)
        return originalRead(store, selector, url);
    signInSeen = true;
    if ([key hasPrefix:@"accessToken"] && NSThread.isMainThread)
        takeTurn(store, selector, url);
    NSArray<NSHTTPCookie*>* found = readStored(store, selector, url);
    // A renewal reads the expiry, then the token, and the token again when it
    // was refused. A Studio without this helper stores its new one late.
    static thread_local NSUInteger sent = 0;
    if ([key hasPrefix:@"expiresAtSecSinceEpoch"])
        sent = 0;
    else if ([key hasPrefix:@"oauth2RefreshToken"] && !NSThread.isMainThread)
    {
        if (sent && storedValue(found, url).hash == sent && otherStudioRuns())
            for (int poll = 0; poll < kLateWritePolls && storedValue(found, url).hash == sent; ++poll)
            {
                usleep(kLateWriteUs);
                found = readStored(store, selector, url);
            }
        sent = storedValue(found, url).hash;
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
    return signInSeen && storeKeeps;
}

extern "C" void ReniumKeepSignIn()
{
    if (![NSHTTPCookieStorage instancesRespondToSelector:@selector(_saveCookies)])
        return;
    replace(@selector(setCookie:), &originalSet, changeCookie<&originalSet>);
    replace(@selector(deleteCookie:), &originalDelete, changeCookie<&originalDelete>);
    replace(@selector(cookiesForURL:), &originalRead, readCookies);
}
