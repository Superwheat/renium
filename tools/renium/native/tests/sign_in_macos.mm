// Several processes play Studio's sign-in against a cookie store of their own,
// made-up values and a server that takes every refresh token once. The cookies
// have the form in which Studio 0.751 stores them.
#include "../renium_sign_in_macos.mm"

#include <cstdio>
#include <initializer_list>
#include <mach-o/dyld.h>
#include <spawn.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <thread>
#include <vector>

extern char** environ;

namespace {
struct Server
{
    std::atomic<int> valid, renewals, refused, studios;
};
Server* server = nullptr;
std::string folder;
int renewal = -1;

NSURL* address() { return [NSURL URLWithString:@"https://www.example.test/RobloxStudioAuth"]; }

NSArray<NSHTTPCookie*>* cookies() { return [NSHTTPCookieStorage.sharedHTTPCookieStorage cookiesForURL:address()]; }

int load(NSString* key)
{
    NSString* name = [@"/RobloxStudioAuth/" stringByAppendingString:key];
    for (NSHTTPCookie* cookie in cookies())
        if ([cookie.name isEqualToString:name])
            return cookie.value.intValue;
    return 0;
}

void save(NSString* key, long value)
{
    [NSHTTPCookieStorage.sharedHTTPCookieStorage setCookie:[NSHTTPCookie cookieWithProperties:@{
        NSHTTPCookieDomain: address().host,
        NSHTTPCookiePath: address().path,
        NSHTTPCookieExpires: [NSDate dateWithTimeIntervalSinceNow:3600],
        NSHTTPCookieName: [@"/RobloxStudioAuth/" stringByAppendingString:key],
        NSHTTPCookieValue: [NSString stringWithFormat:@"%ld", value],
    }]];
}

void store(int token, long expiry)
{
    save(@"userid", 7);
    save(@"oauth2RefreshToken7", token);
    save(@"accessToken7", token);
    save(@"expiresAtSecSinceEpoch7", expiry);
}

bool expired() { return load(@"expiresAtSecSinceEpoch7") <= time(nullptr) + 60; }

int openLock(const char* name)
{
    return open((folder + "/www.example.test-" + name + "-Studio.w").c_str(), O_CREAT | O_WRONLY, 0644);
}

bool lock(short type)
{
    struct flock own{};
    own.l_type = type;
    own.l_whence = SEEK_SET;
    return fcntl(renewal, F_SETLK, &own) == 0;
}

bool renew(int& access)
{
    if (!expired())
        return true;
    int sent = load(@"oauth2RefreshToken7");
    for (;;)
    {
        usleep(200000);
        int valid = sent;
        if (server->valid.compare_exchange_strong(valid, sent + 1))
            break;
        ++server->refused;
        int stored = 0;
        std::thread([&] { @autoreleasepool { stored = load(@"oauth2RefreshToken7"); } }).join();
        if (stored == sent)
            return false;
        sent = stored;
    }
    ++server->renewals;
    access = sent + 1;
    store(access, time(nullptr) + 900);
    return true;
}

int studio(bool helped, int delayMs, int pauseMs, int stayMs)
{
    if (helped)
        ReniumKeepSignIn();
    load(@"userid");
    openLock("oauth2RefreshToken");
    usleep(delayMs * 1000);
    int access = load(@"accessToken7");
    usleep(pauseMs * 1000);
    bool signedIn = true;
    if (expired())
    {
        renewal = openLock("RefreshingAccessTokenMutex");
        while (!lock(F_WRLCK))
            usleep(5000);
        std::atomic<bool> done{false};
        std::thread worker([&] { @autoreleasepool { signedIn = renew(access); } done = true; });
        while (!done)
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.005, false);
        worker.join();
        lock(F_UNLCK);
    }
    signedIn = signedIn && access == server->valid;
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, stayMs / 1000.0, false);
    return signedIn ? 0 : 1;
}

NSArray* running(id, SEL, NSString*) { return server->studios > 1 ? @[@1, @2] : @[@1]; }

struct Start
{
    bool helped;
    int delayMs, pauseMs, stayMs;
};

struct Case
{
    const char* name;
    std::initializer_list<Start> starts;
    bool revoked;
    int signedOut, renewals, refused;
};

const Case cases[] = {
    {"six at once", {{true, 100}, {true, 100}, {true, 100}, {true, 100}, {true, 100}, {true, 100}}, false, 0, 1, 0},
    {"one after another", {{true, 100}, {true, 180}, {true, 260}, {true, 340}, {true, 420}}, false, 0, 1, 0},
    {"looks at the expiry after another stored it", {{true, 100}, {true, 200, 300}}, false, 0, 1, 0},
    {"renews between another's first look and its lock", {{true, 100, 60}, {true, 130}}, false, 0, 1, 0},
    {"after a Studio without the helper", {{false, 100, 0, 2300}, {true, 700}}, false, 0, 2, 1},
    {"a really revoked sign-in", {{true, 0}}, true, 1, 0, 1},
};
}

int main(int count, char** arguments)
{
    @autoreleasepool {
        folder = count > 1 ? arguments[1] : "/tmp/renium-sign-in-" + std::to_string(getpid());
        mkdir(folder.c_str(), 0700);
        const int shared = open((folder + "/server").c_str(), O_CREAT | O_RDWR, 0600);
        ftruncate(shared, sizeof(Server));
        server = static_cast<Server*>(mmap(nullptr, sizeof(Server), PROT_READ | PROT_WRITE, MAP_SHARED, shared, 0));
        if (count > 1)
        {
            method_setImplementation(
                class_getClassMethod(NSRunningApplication.class, @selector(runningApplicationsWithBundleIdentifier:)),
                reinterpret_cast<IMP>(running));
            return studio(atoi(arguments[2]), atoi(arguments[3]), atoi(arguments[4]), atoi(arguments[5]));
        }

        ReniumKeepSignIn();
        int failures = 0;
        for (const Case& test : cases)
        {
            store(1, time(nullptr) - 10);
            server->valid = test.revoked ? 9 : 1;
            server->renewals = server->refused = 0;
            server->studios = static_cast<int>(test.starts.size());
            std::vector<pid_t> children;
            for (const Start& start : test.starts)
            {
                std::string text[] = {arguments[0], folder, std::to_string(start.helped), std::to_string(start.delayMs), std::to_string(start.pauseMs), std::to_string(start.stayMs)};
                char* child[] = {text[0].data(), text[1].data(), text[2].data(), text[3].data(), text[4].data(), text[5].data(), nullptr};
                posix_spawn(&children.emplace_back(), arguments[0], nullptr, nullptr, child, environ);
            }
            int signedOut = 0;
            for (pid_t child : children)
            {
                int status = 0;
                waitpid(child, &status, 0);
                signedOut += status != 0;
            }
            if (signedOut == test.signedOut && server->renewals == test.renewals && server->refused == test.refused)
                continue;
            ++failures;
            std::fprintf(stderr, "sign-in, %s: %d signed out, %d renewals, %d refused\n",
                test.name, signedOut, server->renewals.load(), server->refused.load());
        }
        NSString* file = [NSString stringWithFormat:@"%@/Library/HTTPStorages/%@.binarycookies", NSHomeDirectory(), NSProcessInfo.processInfo.processName];
        const bool locked = chflags(file.fileSystemRepresentation, UF_IMMUTABLE) == 0;
        save(@"accessToken7", 77);
        if (!locked || load(@"accessToken7") != 77 || ReniumSignInKept())
        {
            ++failures;
            std::fprintf(stderr, "sign-in, a store that cannot be written: %d\n", load(@"accessToken7"));
        }
        chflags(file.fileSystemRepresentation, 0);
        for (NSHTTPCookie* cookie in cookies())
            [NSHTTPCookieStorage.sharedHTTPCookieStorage deleteCookie:cookie];
        [NSHTTPCookieStorage.sharedHTTPCookieStorage _saveCookies];
        [NSFileManager.defaultManager removeItemAtPath:@(folder.c_str()) error:nil];
        return failures;
    }
}
