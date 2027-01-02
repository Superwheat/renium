// The weak line and processor of a player for Studio on a Mac. How they go
// stands in `renium_weak.h`.
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <netinet/in.h>
#include <pthread.h>
#include <sys/socket.h>
#include <unistd.h>
#include <string>
#include "renium_imports_macos.h"
#include "renium_weak.h"

namespace {
using namespace renium_weak;

decltype(&send) realSend = &send;
decltype(&sendto) realSendTo = &sendto;
decltype(&sendmsg) realSendMessage = &sendmsg;

ssize_t OnSendTo(int socket, const void* data, std::size_t size, int flags, const sockaddr* to, socklen_t length) {
    const int error = errno;
    if (lines.Takes(socket, to, length, [&](std::vector<char>& copy) {
            copy.assign(static_cast<const char*>(data), static_cast<const char*>(data) + size);
        }))
        return static_cast<ssize_t>(size);
    errno = error;
    return realSendTo(socket, data, size, flags, to, length);
}

ssize_t OnSend(int socket, const void* data, std::size_t size, int flags) {
    const int error = errno;
    if (lines.Takes(socket, nullptr, 0, [&](std::vector<char>& copy) {
            copy.assign(static_cast<const char*>(data), static_cast<const char*>(data) + size);
        }))
        return static_cast<ssize_t>(size);
    errno = error;
    return realSend(socket, data, size, flags);
}

ssize_t OnSendMessage(int socket, const msghdr* message, int flags) {
    const int error = errno;
    ssize_t size = 0;
    if (lines.Takes(socket, static_cast<const sockaddr*>(message->msg_name), message->msg_namelen, [&](std::vector<char>& copy) {
            for (int at = 0; at < message->msg_iovlen; ++at) {
                const auto& [data, length] = message->msg_iov[at];
                copy.insert(copy.end(), static_cast<const char*>(data), static_cast<const char*>(data) + length);
            }
            size = static_cast<ssize_t>(copy.size());
        }))
        return size;
    errno = error;
    return realSendMessage(socket, message, flags);
}

bool Install() {
    static const bool installed = [] {
        const std::pair<const char*, std::pair<void*, void**>> hooks[] = {
            {"_send", {reinterpret_cast<void*>(&OnSend), reinterpret_cast<void**>(&realSend)}},
            {"_sendto", {reinterpret_cast<void*>(&OnSendTo), reinterpret_cast<void**>(&realSendTo)}},
            {"_sendmsg", {reinterpret_cast<void*>(&OnSendMessage), reinterpret_cast<void**>(&realSendMessage)}},
        };
        std::vector<std::pair<void**, void*>> found;
        renium_imports::Each([&](void** slot, const char* name) {
            for (const auto& [wanted, hook] : hooks)
                if (!std::strcmp(name, wanted)) {
                    *hook.second = *slot;
                    found.emplace_back(slot, hook.first);
                }
        });
        return !found.empty() && std::ranges::all_of(found, [](const auto& one) { return renium_imports::Swap(one.first, one.second); });
    }();
    return installed;
}

thread_act_array_t threads = nullptr;
mach_msg_type_number_t threadCount = 0;
}

namespace renium_weak {
bool IsOwn(std::uint16_t) { return false; }

void Deliver(const Packet& packet) {
    if (packet.size) realSendTo(packet.socket, packet.data.data(), packet.data.size(), 0, reinterpret_cast<const sockaddr*>(&packet.to), packet.size);
    else realSend(packet.socket, packet.data.data(), packet.data.size(), 0);
}

void Others::Find() {
    if (!threads) pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    for (mach_msg_type_number_t at = 0; at < threadCount; ++at) mach_port_deallocate(mach_task_self(), threads[at]);
    if (threads) vm_deallocate(mach_task_self(), reinterpret_cast<vm_address_t>(threads), threadCount * sizeof(*threads));
    if (task_threads(mach_task_self(), &threads, &threadCount) != KERN_SUCCESS) threadCount = 0;
}

static void EachOther(std::size_t first, kern_return_t (*act)(thread_act_t)) {
    const auto own = pthread_mach_thread_np(pthread_self());
    for (std::size_t at = 0; at < threadCount; ++at)
        if (const auto thread = threads[(first + at) % threadCount]; thread != own) act(thread);
}
void Others::Stop(std::size_t turn) { EachOther(First(turn, threadCount), &thread_suspend); }
void Others::Go(std::size_t turn) { EachOther(First(turn, threadCount), &thread_resume); }

void Others::Sleep(double seconds) {
    static const double ticks = [] {
        mach_timebase_info_data_t base;
        mach_timebase_info(&base);
        return 1e9 * base.denom / base.numer;
    }();
    if (seconds > 0) mach_wait_until(mach_absolute_time() + static_cast<std::uint64_t>(seconds * ticks));
}
}

const char* ReniumWeak(unsigned ask, unsigned port, double value, std::uint64_t (&answer)[2]) {
    if (ask >= static_cast<unsigned>(Ask::Count) || port > 65535 || !(value >= 0)) return "invalid request for a weak player";
    if ((ask != static_cast<unsigned>(Ask::Slow) || port) && !Install()) return "Studio sends its packets in another way";
    Do(static_cast<Ask>(ask), static_cast<std::uint16_t>(port), value, answer);
    return nullptr;
}
