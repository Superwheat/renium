// The clock of a test for Studio on a Mac. How it goes stands in `renium_pace.h`.
#import <CoreGraphics/CoreGraphics.h>
#import <QuartzCore/CAMetalLayer.h>
#include <objc/runtime.h>
#include <algorithm>
#include <cerrno>
#include <chrono>
#include <condition_variable>
#include <dlfcn.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <mach-o/loader.h>
#include <mach-o/nlist.h>
#include <mach/clock.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <netdb.h>
#include <netinet/in.h>
#include <pthread.h>
#include <string>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <thread>
#include <unistd.h>
#include <utility>
#include <vector>
#include "renium_pace_process.h"

extern "C" int __ulock_wait(std::uint32_t operation, void* address, std::uint64_t value, std::uint32_t micros);
extern "C" int __ulock_wake(std::uint32_t operation, void* address, std::uint64_t value);
extern "C" bool ReniumStudioIsActive();

namespace {
constexpr std::uint32_t kCompare = 1, kCompareShared = 3, kCompare64 = 5, kOperation = 0xff, kWakeAll = 0x100, kNoErrno = 0x1000000;
constexpr std::uint32_t kCondition = 0;
constexpr std::int64_t kNanos = 1'000'000'000;
constexpr double kPresentSeconds = 60;

using RealTime = std::chrono::time_point<std::chrono::system_clock, std::chrono::nanoseconds>;
mach_timebase_info_data_t timebase;
const mach_header_64* studio = nullptr;
clock_serv_t uptimeClock = MACH_PORT_NULL;

// What the helper calls itself has a start that is right before Studio is looked at.
decltype(&mach_absolute_time) realTicks = &mach_absolute_time;
decltype(&clock_gettime) realClock = &clock_gettime;
decltype(&clock_gettime_nsec_np) realClockNanos;
decltype(&clock_get_time) realHostClock;
double (*realMediaTime)();
std::int64_t (*realSteady)();
std::int64_t (*realSystem)();
decltype(&gettimeofday) realTimeOfDay;
decltype(&time) realTime;
decltype(&gmtime_r) realDate;
decltype(&__ulock_wait) realAddressWait = &__ulock_wait;
decltype(&pthread_cond_timedwait) realConditionWait;
decltype(&pthread_cond_timedwait_relative_np) realRelativeWait;
void (*realTimedWait)(std::condition_variable*, std::unique_lock<std::mutex>*, RealTime);
decltype(&nanosleep) realSleep;
void (*realSleepFor)(const std::chrono::nanoseconds*);
decltype(&getaddrinfo) realSearch;
decltype(&connect) realConnect;
decltype(&send) realSend;
decltype(&recv) realReceive;
decltype(&close) realClose;

std::int64_t Now() { return static_cast<std::int64_t>(realTicks()); }
std::int64_t Ticks(std::int64_t nanos) { return static_cast<std::int64_t>(static_cast<__int128>(nanos) * timebase.denom / timebase.numer); }
std::int64_t Nanos(std::int64_t ticks) { return static_cast<std::int64_t>(static_cast<__int128>(ticks) * timebase.numer / timebase.denom); }
std::int64_t Nanos(const timespec& time) { return time.tv_sec * kNanos + time.tv_nsec; }
timespec Spec(std::int64_t nanos) { return {static_cast<time_t>(nanos / kNanos), static_cast<long>(nanos % kNanos)}; }

std::atomic<std::uint32_t> wakes{0}, woken{0};

void Wake() {
    wakes.fetch_add(1);
    __ulock_wake(kCompare | kWakeAll | kNoErrno, &wakes, 0);
    WakeListed([](void* address, std::uint32_t kind) {
        if (kind == kCondition) pthread_cond_broadcast(static_cast<pthread_cond_t*>(address));
        else __ulock_wake(kind | kWakeAll | kNoErrno, address, 0);
    });
}

void Skipped() {
    woken = shared->skips.fetch_add(1) + 1;
    Wake();
    if (shared->processes > 1) __ulock_wake(kCompareShared | kWakeAll | kNoErrno, &shared->skips, 0);
}

int OnAddressWait(std::uint32_t operation, void* address, std::uint64_t value, std::uint32_t micros) {
    const auto kind = operation & kOperation;
    const auto length = Ticks(std::int64_t{micros} * 1000);
    if ((kind != kCompare && kind != kCompare64) || !Follows(length)) return realAddressWait(operation, address, value, micros);
    const auto end = Now() + Ahead() + length;
    const Listed listed(address, kind);
    const auto left = static_cast<std::uint32_t>((Nanos(Left(end)) + 999) / 1000);
    if (left) {
        const int result = realAddressWait(operation, address, value, left);
        const bool same = kind == kCompare ? *static_cast<volatile std::uint32_t*>(address) == static_cast<std::uint32_t>(value)
                                           : *static_cast<volatile std::uint64_t*>(address) == value;
        if (result < 0 || !same || Left(end)) return result;
    }
    if (operation & kNoErrno) return -ETIMEDOUT;
    errno = ETIMEDOUT;
    return -1;
}

// `wait` gets how long it may take. A skip ends it for everyone who waits there.
template <typename Waits>
int FollowCondition(pthread_cond_t* condition, std::int64_t length, Waits wait) {
    const auto end = Now() + Ahead() + length;
    const Listed listed(condition, kCondition);
    const auto seen = wakes.load();
    const auto left = Left(end);
    const int result = left ? wait(left) : ETIMEDOUT;
    return !result && !Left(end) && wakes != seen ? ETIMEDOUT : result;
}

int OnRelativeWait(pthread_cond_t* condition, pthread_mutex_t* mutex, const timespec* length) {
    const auto ticks = Ticks(Nanos(*length));
    if (!Follows(ticks)) return realRelativeWait(condition, mutex, length);
    return FollowCondition(condition, ticks, [&](std::int64_t left) {
        const auto spec = Spec(Nanos(left));
        return realRelativeWait(condition, mutex, &spec);
    });
}

std::int64_t RealNanos() {
    timespec now;
    realClock(CLOCK_REALTIME, &now);
    return Nanos(now);
}

int OnConditionWait(pthread_cond_t* condition, pthread_mutex_t* mutex, const timespec* till) {
    const auto ticks = Ticks(Nanos(*till) - RealNanos());
    if (!Follows(ticks)) return realConditionWait(condition, mutex, till);
    return FollowCondition(condition, ticks, [&](std::int64_t left) {
        const auto spec = Spec(RealNanos() + Nanos(left));
        return realConditionWait(condition, mutex, &spec);
    });
}

void OnTimedWait(std::condition_variable* condition, std::unique_lock<std::mutex>* lock, RealTime till) {
    const auto ticks = Ticks(till.time_since_epoch().count() - RealNanos());
    if (!Follows(ticks)) return realTimedWait(condition, lock, till);
    FollowCondition(condition->native_handle(), ticks, [&](std::int64_t left) {
        realTimedWait(condition, lock, RealTime(std::chrono::nanoseconds(RealNanos() + Nanos(left))));
        return 0;
    });
}

void SleepTicks(std::int64_t length) {
    const auto end = Now() + Ahead() + length;
    for (;;) {
        const auto seen = wakes.load();
        const auto left = Left(end);
        if (!left) return;
        realAddressWait(kCompare | kNoErrno, &wakes, seen, static_cast<std::uint32_t>((Nanos(left) + 999) / 1000));
    }
}

int OnSleep(const timespec* length, timespec* left) {
    const auto ticks = Ticks(Nanos(*length));
    if (!Follows(ticks)) return realSleep(length, left);
    SleepTicks(ticks);
    return 0;
}

void OnSleepFor(const std::chrono::nanoseconds* length) {
    const auto ticks = Ticks(length->count());
    if (!Follows(ticks)) return realSleepFor(length);
    SleepTicks(ticks);
}

std::uint64_t OnTicks() { return static_cast<std::uint64_t>(Now() + Ahead()); }
double OnMediaTime() { return realMediaTime() + static_cast<double>(Nanos(Ahead())) / kNanos; }
std::int64_t OnSteady() { return realSteady() + Nanos(Ahead()); }

Range Section(const char* wanted) {
    unsigned long size = 0;
    const auto* begin = reinterpret_cast<const char*>(getsectiondata(studio, "__TEXT", wanted, &size));
    return {begin, begin + size};
}
Range StudioCode() { return Section("__text"); }
Range StudioTexts() { return Section("__cstring"); }

// The functions of Studio that this call came through, from the innermost.
__attribute__((always_inline)) inline std::int64_t WallNanosAhead(std::uint32_t callers) {
    if (!AsksForCaller()) return 0;
    Caller caller{{__builtin_return_address(0), nullptr}};
    if (callers > 1) {
        const auto* frame = static_cast<void* const*>(*static_cast<void* const*>(__builtin_frame_address(0)));
        caller.frames[1] = frame ? frame[1] : nullptr;
    }
    return Nanos(WallAhead(caller));
}

__attribute__((noinline)) time_t OnTime(time_t* out) {
    const auto ahead = WallNanosAhead(kTimeCallers);
    if (!ahead) return realTime(out);
    const auto now = static_cast<time_t>((RealNanos() + ahead) / kNanos);
    if (out) *out = now;
    return now;
}

__attribute__((noinline)) int OnTimeOfDay(timeval* time, void* zone) {
    const auto ahead = WallNanosAhead(kDateCallers);
    const int result = realTimeOfDay(time, zone);
    if (ahead && time) {
        const auto micros = time->tv_sec * 1'000'000LL + time->tv_usec + ahead / 1000;
        *time = {static_cast<time_t>(micros / 1'000'000), static_cast<suseconds_t>(micros % 1'000'000)};
    }
    return result;
}

__attribute__((noinline)) std::int64_t OnSystem() { return realSystem() + WallNanosAhead(kDateCallers) / 1000; }

__attribute__((noinline)) int OnClock(clockid_t clock, timespec* time) {
    const auto ahead = clock == CLOCK_REALTIME ? WallNanosAhead(kDateCallers)
        : clock == CLOCK_PROCESS_CPUTIME_ID || clock == CLOCK_THREAD_CPUTIME_ID ? 0 : Nanos(Ahead());
    const int result = realClock(clock, time);
    if (!result && ahead) *time = Spec(Nanos(*time) + ahead);
    return result;
}

std::uint64_t OnClockNanos(clockid_t clock) {
    const bool moves = clock != CLOCK_REALTIME && clock != CLOCK_PROCESS_CPUTIME_ID && clock != CLOCK_THREAD_CPUTIME_ID;
    return realClockNanos(clock) + (moves ? static_cast<std::uint64_t>(Nanos(Ahead())) : 0);
}

kern_return_t OnHostClock(clock_serv_t clock, mach_timespec_t* time) {
    const auto result = realHostClock(clock, time);
    if (result == KERN_SUCCESS && clock == uptimeClock) {
        const auto now = Spec(time->tv_sec * kNanos + time->tv_nsec + Nanos(Ahead()));
        *time = {static_cast<unsigned>(now.tv_sec), static_cast<clock_res_t>(now.tv_nsec)};
    }
    return result;
}

std::uint64_t Connection(int socket) { return static_cast<std::uint64_t>(getpid()) << 32 | static_cast<std::uint32_t>(socket); }

int OnSearch(const char* host, const char* service, const addrinfo* hints, addrinfo** found) {
    const Search search(host, static_cast<std::uint64_t>(getpid()) << 32 | pthread_mach_thread_np(pthread_self()));
    return realSearch(host, service, hints, found);
}

int OnConnect(int socket, const sockaddr* peer, socklen_t size) {
    const int error = errno;
    NoteConnects(socket, Connection(socket), peer);
    errno = error;
    return realConnect(socket, peer, size);
}

ssize_t OnSend(int socket, const void* data, std::size_t size, int flags) {
    const int error = errno;
    NoteSent(socket, Connection(socket), data, size);
    errno = error;
    return realSend(socket, data, size, flags);
}

ssize_t OnReceive(int socket, void* data, std::size_t size, int flags) {
    const auto received = realReceive(socket, data, size, flags);
    if (received > 0 && !(flags & MSG_PEEK)) Answered(*shared, Connection(socket));
    return received;
}

int OnClose(int file) {
    Closed(Connection(file));
    return realClose(file);
}

// Someone may play or look on while the window is in front and they are there.
bool IsFront() {
    static std::atomic<std::int64_t> looked{0};
    static std::atomic<bool> front{false};
    const auto now = Now();
    if (now - looked < second / 20) return front;
    looked = now;
    return front = ReniumStudioIsActive()
        && CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType) < kPresentSeconds;
}

tm* OnDate(const time_t* time, tm* date) {
    const std::int64_t asked = time ? *time : 0;
    return AnswersQuestion(date, &asked) ? date : realDate(time, date);
}

// Studio waits for the display in the middle of a frame. While waits are
// skipped or the parts of a frame are timed, pictures go to the window without that.
using NextDrawable = id (*)(id, SEL);
NextDrawable nextDrawable = nullptr;

id OnNextDrawable(id self, SEL name) {
    static const char hurries = 0;
    CAMetalLayer* layer = self;
    const bool hurrying = shared->skipping.load(std::memory_order_relaxed) || Now() < displayFreeUntil;
    if (hurrying && layer.displaySyncEnabled) {
        layer.displaySyncEnabled = NO;
        objc_setAssociatedObject(layer, &hurries, @YES, OBJC_ASSOCIATION_RETAIN);
    } else if (!hurrying && objc_getAssociatedObject(layer, &hurries)) {
        layer.displaySyncEnabled = YES;
        objc_setAssociatedObject(layer, &hurries, nil, OBJC_ASSOCIATION_RETAIN);
    }
    return nextDrawable(self, name);
}

void HurryPictures() {
    const auto method = class_getInstanceMethod(CAMetalLayer.class, @selector(nextDrawable));
    if (!method) return;
    nextDrawable = reinterpret_cast<NextDrawable>(method_getImplementation(method));
    method_setImplementation(method, reinterpret_cast<IMP>(OnNextDrawable));
}

// Each process of a test wakes its own waits.
void ListenToOthers() {
    std::thread([] {
        for (auto seen = shared->skips.load();;) {
            realAddressWait(kCompareShared | kNoErrno, &shared->skips, seen, 0);
            const auto now = shared->skips.load();
            if (now == seen) continue;
            seen = now;
            if (now != woken) Wake();
        }
    }).detach();
}

struct Hook {
    const char* name;
    void* replacement;
    void** original;
    bool needed;
};
template <typename Function, typename Original>
Hook Replaces(const char* name, Function* replacement, Original* original, bool needed = false) {
    return {name, reinterpret_cast<void*>(replacement), reinterpret_cast<void**>(original), needed};
}

std::vector<Hook> Hooks() {
    return {
        Replaces("_mach_absolute_time", &OnTicks, &realTicks, true),
        Replaces("__ZNSt3__16chrono12steady_clock3nowEv", &OnSteady, &realSteady, true),
        Replaces("_gmtime_r", &OnDate, &realDate, true),
        Replaces("___ulock_wait", &OnAddressWait, &realAddressWait),
        Replaces("_pthread_cond_timedwait", &OnConditionWait, &realConditionWait),
        Replaces("_pthread_cond_timedwait_relative_np", &OnRelativeWait, &realRelativeWait),
        Replaces("__ZNSt3__118condition_variable15__do_timed_waitERNS_11unique_lockINS_5mutexEEENS_6chrono10time_pointINS5_12system_clockENS5_8durationIxNS_5ratioILl1ELl1000000000EEEEEEE", &OnTimedWait, &realTimedWait),
        Replaces("__ZNSt3__111this_thread9sleep_forERKNS_6chrono8durationIxNS_5ratioILl1ELl1000000000EEEEE", &OnSleepFor, &realSleepFor),
        Replaces("_nanosleep", &OnSleep, &realSleep),
        Replaces("_clock_gettime", &OnClock, &realClock),
        Replaces("_clock_gettime_nsec_np", &OnClockNanos, &realClockNanos),
        Replaces("_clock_get_time", &OnHostClock, &realHostClock),
        Replaces("_CACurrentMediaTime", &OnMediaTime, &realMediaTime),
        Replaces("__ZNSt3__16chrono12system_clock3nowEv", &OnSystem, &realSystem),
        Replaces("_gettimeofday", &OnTimeOfDay, &realTimeOfDay),
        Replaces("_time", &OnTime, &realTime),
        Replaces("_getaddrinfo", &OnSearch, &realSearch),
        Replaces("_connect", &OnConnect, &realConnect),
        Replaces("_send", &OnSend, &realSend),
        Replaces("_recv", &OnReceive, &realReceive),
        Replaces("_close", &OnClose, &realClose),
    };
}

// Visits every slot of Studio's own image through which it calls another one.
template <typename Visit>
void EachImport(const mach_header_64* header, std::intptr_t slide, Visit visit) {
    std::uintptr_t linkedit = 0;
    const symtab_command* symbols = nullptr;
    const dysymtab_command* indirect = nullptr;
    std::vector<const section_64*> sections;
    const auto* command = reinterpret_cast<const load_command*>(header + 1);
    for (std::uint32_t at = 0; at < header->ncmds; ++at) {
        if (command->cmd == LC_SEGMENT_64) {
            const auto* segment = reinterpret_cast<const segment_command_64*>(command);
            if (!std::strcmp(segment->segname, SEG_LINKEDIT)) linkedit = segment->vmaddr + slide - segment->fileoff;
            const auto* section = reinterpret_cast<const section_64*>(segment + 1);
            for (std::uint32_t index = 0; index < segment->nsects; ++index) {
                const auto type = section[index].flags & SECTION_TYPE;
                if (type == S_LAZY_SYMBOL_POINTERS || type == S_NON_LAZY_SYMBOL_POINTERS) sections.push_back(section + index);
            }
        }
        else if (command->cmd == LC_SYMTAB) symbols = reinterpret_cast<const symtab_command*>(command);
        else if (command->cmd == LC_DYSYMTAB) indirect = reinterpret_cast<const dysymtab_command*>(command);
        command = reinterpret_cast<const load_command*>(reinterpret_cast<const char*>(command) + command->cmdsize);
    }
    if (!linkedit || !symbols || !indirect) return;
    const auto* names = reinterpret_cast<const char*>(linkedit + symbols->stroff);
    const auto* symbol = reinterpret_cast<const nlist_64*>(linkedit + symbols->symoff);
    const auto* table = reinterpret_cast<const std::uint32_t*>(linkedit + indirect->indirectsymoff);
    for (const auto* section : sections)
        for (std::size_t at = 0; at < section->size / sizeof(void*); ++at) {
            const auto index = table[section->reserved1 + at];
            if (index & (INDIRECT_SYMBOL_LOCAL | INDIRECT_SYMBOL_ABS)) continue;
            visit(reinterpret_cast<void**>(section->addr + slide) + at, names + symbol[index].n_un.n_strx);
        }
}

bool Swap(void** slot, void* value) {
    const auto page = reinterpret_cast<vm_address_t>(slot) & ~(vm_page_size - 1);
    if (vm_protect(mach_task_self(), page, vm_page_size, false, VM_PROT_READ | VM_PROT_WRITE | VM_PROT_COPY) != KERN_SUCCESS) return false;
    __atomic_store_n(slot, value, __ATOMIC_RELEASE);
    return true;
}

Shared* OpenShared(const std::string& test) {
    char folder[1024];
    if (!confstr(_CS_DARWIN_USER_TEMP_DIR, folder, sizeof(folder))) return nullptr;
    const int file = open((folder + test).c_str(), O_CREAT | O_RDWR, 0600);
    if (file < 0) return nullptr;
    void* memory = ftruncate(file, sizeof(Shared)) ? MAP_FAILED : mmap(nullptr, sizeof(Shared), PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    close(file);
    return memory == MAP_FAILED ? nullptr : static_cast<Shared*>(memory);
}

struct Import {
    void** slot;
    Hook hook;
};

// The slots of Studio through which it reads its clock and waits. Null: they are all there.
const char* FindImports(std::vector<Import>& found) {
    std::intptr_t slide = 0;
    for (std::uint32_t at = 0; at < _dyld_image_count(); ++at)
        if (const auto* image = _dyld_get_image_header(at); image && image->filetype == MH_EXECUTE) {
            studio = reinterpret_cast<const mach_header_64*>(image);
            slide = _dyld_get_image_vmaddr_slide(at);
            break;
        }
    if (!studio) return "Studio has no main image";
    const auto hooks = Hooks();
    EachImport(studio, slide, [&](void** slot, const char* name) {
        for (const auto& hook : hooks)
            if (!std::strcmp(name, hook.name)) found.push_back({slot, hook});
    });
    for (const auto& hook : hooks)
        if (hook.needed && std::ranges::none_of(found, [&](const Import& one) { return one.hook.original == hook.original; }))
            return "Studio reads its clock in another way";
    return nullptr;
}
}

const char* ReniumPaceProblem() {
    std::vector<Import> found;
    return FindImports(found);
}

// `test` is the name all processes of one test share. Answers why not, or null.
const char* ReniumPace(const std::string& test) {
    static std::mutex mutex;
    const std::lock_guard lock(mutex);
    static bool runs = false;
    if (runs) return nullptr;
    if (test.empty() || test.size() > 100 || test.find('/') != std::string::npos) return "invalid name of a test";
    std::vector<Import> found;
    if (const auto* problem = FindImports(found)) return problem;
    mach_timebase_info(&timebase);
    second = Ticks(kNanos);
    host_get_clock_service(mach_host_self(), SYSTEM_CLOCK, &uptimeClock);
    if (!shared && !(shared = OpenShared(test))) return "no memory to share with the other processes of the test";
    for (const auto& [slot, hook] : found) *hook.original = *slot;
    joined = shared->skipped;
    for (const auto& [slot, hook] : found)
        if (!Swap(slot, hook.replacement)) return "Studio's imports cannot be changed";
    HurryPictures();
    shared->processes.fetch_add(1);
    ListenToOthers();
    runs = true;
    return nullptr;
}
