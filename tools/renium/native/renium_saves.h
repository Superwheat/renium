// Which of Studio's requests a test with its own saves leads to the copy, and
// what they become there.
#pragma once
#include <algorithm>
#include <charconv>
#include <cstdint>
#include <string>
#include <string_view>

namespace renium_saves {
struct Target {
    std::string token, local, marker, access;
    std::uint16_t port;
};

enum class Route { Direct, Save, Web };

constexpr int kHttpGet = 80, kHttpVersion = 84, kUrl = 10002, kCustomRequest = 10036, kNoProxy = 10177;
constexpr int kOutOfMemory = 27;

// `closed` is the experience it may not save to in a test, if any.
inline Target TargetOf(std::uint16_t port, const std::string& token, const std::string& closed) {
    return {token, "http://127.0.0.1:" + std::to_string(port) + "/" + token + "/", "reniumreal=" + token,
        closed.empty() ? "" : "/v1/universes/" + closed + "/configuration", port};
}

inline std::string PlainPath(std::string_view path) {
    std::string text;
    for (std::size_t i = 0; i < path.size(); ++i) {
        const auto code = path[i] == '%' ? path.substr(i + 1, 2) : std::string_view();
        unsigned char value = 0;
        if (code.size() == 2 && std::from_chars(code.data(), code.data() + 2, value, 16).ptr == code.data() + 2) {
            text += static_cast<char>(value);
            i += 2;
        } else {
            text += path[i];
        }
    }
    return text;
}

inline std::string Lower(std::string text) {
    for (auto& letter : text)
        if (letter >= 'A' && letter <= 'Z') letter += 32;
    return text;
}

inline std::string_view WithoutScheme(std::string_view url) {
    const auto scheme = url.find("://");
    return scheme == std::string_view::npos ? url : url.substr(scheme + 3);
}

inline Route RouteOf(std::string_view url) {
    const auto address = WithoutScheme(url.substr(0, url.find_first_of("?#")));
    const auto slash = std::min(address.find('/'), address.size());
    auto host = Lower(std::string(address.substr(0, slash)));
    host.erase(0, host.rfind('@') + 1);
    host.resize(host.starts_with('[') ? host.find(']') + 1 : std::min(host.find(':'), host.size()));
    if (host == "localhost" || host == "127.0.0.1" || host == "[::1]") return Route::Direct;
    const auto isPartOf = [&](std::string_view domain) {
        return host == domain || host.ends_with("." + std::string(domain));
    };
    constexpr std::string_view domains[] = {"roblox.com", "rbxcdn.com", "rbxinfra.com", "rbx.com", "robloxlabs.com",
        "roblox.cn", "robloxdev.cn", "roblox.qq.com"};
    if (std::none_of(std::begin(domains), std::end(domains), isPartOf)) return Route::Web;
    const auto text = host + Lower(PlainPath(address.substr(slash)));
    for (const char* part : {"persistence", "datastore", "data-store", "memorystore", "memory-store", "ums-service", "queue-api", "/award-badge"})
        if (text.find(part) != std::string::npos) return Route::Save;
    return Route::Direct;
}

inline bool HasNoRealAnswer(std::string_view url, std::string_view access) {
    const auto address = WithoutScheme(url);
    return !access.empty()
        && ((address.starts_with("develop.") && url.ends_with(access)) || address.starts_with("csm.roblox.com/v1/router"));
}

// Sets one option of a request with `set`, and its address to where it is to go.
template<typename Set>
int SetOption(const Target& target, int option, void* value, Set set) {
    if (option != kUrl || !value) return set(option, value);
    try {
        const std::string_view url(static_cast<const char*>(value));
        const auto text = [&](int name, const std::string& to) { return set(name, const_cast<char*>(to.c_str())); };
        if (url.ends_with(target.marker)) {
            if (const int failed = set(kHttpGet, reinterpret_cast<void*>(1))) return failed;
            if (const int failed = text(kCustomRequest, "GET")) return failed;
            return text(kUrl, std::string(url.substr(0, url.size() - target.marker.size() - 1)));
        }
        const auto route = HasNoRealAnswer(url, target.access) ? Route::Save : RouteOf(url);
        if (route == Route::Direct) return set(option, value);
        text(kNoProxy, "127.0.0.1");
        set(kHttpVersion, reinterpret_cast<void*>(2));
        return text(kUrl, target.local + (route == Route::Web ? "web/" + std::string(url) : std::string(WithoutScheme(url))));
    } catch (...) {
        return kOutOfMemory;
    }
}
}
