#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include <atomic>
#include <fcntl.h>
#include <string>
#include <sys/file.h>
#include <sys/param.h>
#include <time.h>
#include <unistd.h>

// Studio keeps its sign-in in the shared cookie store, one cookie for each key:
// all have the same path, and the name holds the key and the account. macOS
// writes a change to disk two seconds later, and a process sees another one's
// change only when its main run loop turns. A second Studio then renews with a
// token that was already used, is refused and signs the user out.
//
// Studio also reads its access token first and takes its renewal lock after
// that. When another Studio renewed in between, it finds the sign-in renewed,
// stays with the old token and is refused as well. So once the sign-in is about
// to expire, Studios take turns from that read until they hold the lock, and no
// turn begins while another Studio renews. The lock itself is only looked at.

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
NSString* const kSignIn = @"/RobloxStudioAuth";

using Change = void (*)(id, SEL, NSHTTPCookie*);
using Read = NSArray<NSHTTPCookie*>* (*)(id, SEL, NSURL*);
Change originalSet = nullptr;
Change originalDelete = nullptr;
Read originalRead = nullptr;
std::atomic<bool> signInSeen{false};
std::atomic<bool> storeKeeps{true};
// How often the renewal under way has read the sign-in; negative without one.
std::atomic<int> renewalReads{-1};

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

NSString* storedValue(NSArray<NSHTTPCookie*>* cookies, NSString* name)
{
    for (NSHTTPCookie* cookie in cookies)
        if ([cookie.name isEqualToString:name] && [cookie.path isEqualToString:kSignIn])
            return cookie.value;
    return nil;
}

NSString* storedKey(NSArray<NSHTTPCookie*>* cookies, NSString* key)
{
    return storedValue(cookies, [NSString stringWithFormat:@"%@/%@", kSignIn, key]);
}

bool expiring(NSArray<NSHTTPCookie*>* cookies)
{
    NSString* user = storedKey(cookies, @"userid");
    NSString* expiry = user ? storedKey(cookies, [@"expiresAtSecSinceEpoch" stringByAppendingString:user]) : nil;
    if (!expiry)
        return false;
    signInSeen = true;
    return expiry.longLongValue <= time(nullptr) + kExpiringSeconds;
}

NSArray<NSHTTPCookie*>* readStored(id store, SEL selector, NSURL* url)
{
    if (storeKeeps)
        [store _saveCookies];
    return originalRead(store, selector, url);
}

// The turn is a lock on the folder of Studio's lock files. It ends when the
// main loop turns: Studio has taken its own lock before that, and reads its
// sign-in several times until then, for which it waits once.
NSArray<NSHTTPCookie*>* readInTurn(id store, SEL selector, NSURL* url, NSArray<NSHTTPCookie*>* found)
{
    static std::string file;
    static int turn = -1;
    static bool waited = false;
    if (waited)
        return found;
    if (turn < 0)
    {
        file = renewalFile();
        turn = open(file.substr(0, file.rfind('/')).c_str(), O_RDONLY | O_CLOEXEC);
        if (turn < 0)
            return found;
    }
    waited = true;
    dispatch_async(dispatch_get_main_queue(), ^{
        flock(turn, LOCK_UN);
        waited = false;
    });
    const uint64_t end = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + kRenewalNs;
    while (flock(turn, LOCK_EX | LOCK_NB) != 0 || otherRenews(file))
    {
        flock(turn, LOCK_UN);
        if (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) > end)
            return found;
        usleep(kPollUs);
    }
    found = readStored(store, selector, url);
    if (expiring(found))
        renewalReads = 0;
    else
        flock(turn, LOCK_UN);
    return found;
}

template <Change* original>
void changeCookie(id store, SEL selector, NSHTTPCookie* cookie)
{
    (*original)(store, selector, cookie);
    if (![cookie.path isEqualToString:kSignIn] || !storeKeeps)
        return;
    NSURL* url = [NSURL URLWithString:[NSString stringWithFormat:@"https://%@%@", cookie.domain, cookie.path]];
    const auto value = [&] { return storedValue(originalRead(store, @selector(cookiesForURL:), url), cookie.name); };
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
    if (![url.path isEqualToString:kSignIn])
        return originalRead(store, selector, url);
    NSArray<NSHTTPCookie*>* found = readStored(store, selector, url);
    if (!expiring(found))
        return found;
    if (NSThread.isMainThread)
        return readInTurn(store, selector, url, found);
    // A renewal reads the expiry, then the token, and the token again when it
    // was refused. A Studio without this helper stores its new one late.
    if (renewalReads >= 0 && ++renewalReads == 3 && otherStudioRuns())
        for (int poll = 0; poll < kLateWritePolls && expiring(found); ++poll)
        {
            usleep(kLateWriteUs);
            found = readStored(store, selector, url);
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
