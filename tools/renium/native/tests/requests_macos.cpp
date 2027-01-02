// This program plays Studio: its functions keep copies of the callbacks they
// get, as Studio does, and answer after they returned.
#include "../renium_requests_macos.h"

#include <CoreFoundation/CoreFoundation.h>
#include <cstdio>
#include <optional>
#include <stdexcept>
#include <thread>

using namespace renium_functions;

static int failures = 0;
static void check(bool holds, const char* what)
{
    if (!holds)
        std::printf("%s\n", what), ++failures;
}

struct Buffer
{
    explicit Buffer(std::string text) : text(std::move(text)) {}
    virtual ~Buffer() = default;
    std::string text;
};
using Response = std::shared_ptr<Buffer>;

namespace RBX {
struct http_status_error : std::runtime_error
{
    http_status_error(const char* status, Response response) : std::runtime_error(status), response(std::move(response)) {}
    Response response;
};
}

template<class... Arguments>
struct Kept
{
    struct Operations
    {
        void (*invoke)(void*, Arguments...);
        void (*copy)(void*, const void*);
        void (*move)(void*, void*);
        void (*destroy)(void*);
    };
    alignas(8) unsigned char bytes[24];
    const Operations* operations;
    explicit Kept(const void* callback)
    {
        std::uintptr_t tag;
        std::memcpy(&tag, static_cast<const unsigned char*>(callback) + 24, 8);
        check((tag & 7) == 6, "A callback is not kept inline");
        operations = reinterpret_cast<const Operations*>(tag & ~std::uintptr_t{7});
        operations->copy(bytes, callback);
    }
    Kept(const Kept&) = delete;
    ~Kept() { operations->destroy(bytes); }
    void answer(Arguments... arguments) { operations->invoke(bytes, arguments...); }
};

using Text = Kept<const std::string&>;
static std::optional<Text> success, error;
static std::optional<Kept<const void*, const std::exception*>> posted;
static std::string called;
static int requests = 0;

static void get(void* service, std::string url, int priority, int type, const void* onSuccess, const void* onError)
{
    called = std::to_string(*static_cast<int*>(service)) + " " + url + " " + std::to_string(priority) + " " + std::to_string(type);
    success.emplace(onSuccess), error.emplace(onError);
}

static void postText(void* service, std::string url, std::string body, int priority, int content, int type, const void* onSuccess, const void* onError)
{
    get(service, url + " " + body, priority, type, onSuccess, onError);
    called += " " + std::to_string(content);
}

static void publishAs(void* service, std::int64_t universe, std::int64_t place, std::int64_t group, bool publishes, const void* value, bool retries, bool opens)
{
    const auto words = static_cast<const std::uint64_t*>(value);
    called = std::to_string(*static_cast<int*>(service));
    for (const std::int64_t given : {universe, place, group, std::int64_t(publishes), std::int64_t(words[0]), std::int64_t(words[1]), std::int64_t(retries), std::int64_t(opens)})
        called += " " + std::to_string(given);
}

static void connect(void*, int device) { called = "connect " + std::to_string(device); }
static void button(void*, int device, int code, int state)
{
    called = "button " + std::to_string(device) + " " + std::to_string(code) + " " + std::to_string(state);
}
static void axis(void*, int device, int code, float x, float y, float z)
{
    button(nullptr, device, code, 0);
    called += " " + std::to_string(int(x * 8)) + " " + std::to_string(int(y * 8)) + " " + std::to_string(int(z * 8));
}
static void key(void*, bool down, int code, bool repeated, std::shared_ptr<int> window)
{
    called = "key " + std::to_string(down) + " " + std::to_string(code) + " " + std::to_string(repeated || window);
}
static void click(void*, int x, int y, int which, bool down, std::shared_ptr<int> window, int repeats)
{
    called = "click " + std::to_string(x) + " " + std::to_string(y) + " " + std::to_string(which) + " " + std::to_string(down) + " "
        + std::to_string(repeats != 0 || window);
}

struct Packages
{
    virtual ~Packages() = default;
    virtual void publish(std::shared_ptr<int> root, bool asks, const void* onSuccess, const void* onError)
    {
        keep("publish", std::move(root), asks, onError), done.emplace(onSuccess);
    }
    virtual void set(std::shared_ptr<int> root, std::int64_t version, const void* onSuccess, const void* onError)
    {
        keep("set", std::move(root), version, onError), replaced.emplace(onSuccess);
    }
    void keep(const char* what, std::shared_ptr<int> root, std::int64_t with, const void* onError)
    {
        called = std::string(what) + " " + std::to_string(*root) + " " + std::to_string(with);
        package = std::move(root), error.emplace(onError);
    }
    std::shared_ptr<int> package;
    std::optional<Kept<>> done;
    std::optional<Kept<const std::shared_ptr<int>&>> replaced;
};

struct Http
{
    std::string url;
};
static void construct(void* request, const std::string& url, int type, int policy)
{
    check(type == 0 && policy == 0, "A post names another request type");
    new (request) Http{url}, ++requests;
}
static void send(void* request, const std::string& body, const std::string& type, bool compress, const void* callback, bool external, bool cached)
{
    check(!compress && !external && cached, "A post is not sent as it is");
    called = static_cast<Http*>(request)->url + " " + type + " " + std::to_string(body.size());
    posted.emplace(callback);
}
static void destroy(void* request) { static_cast<Http*>(request)->~Http(), --requests; }
static std::string_view view(const void* response)
{
    const auto& buffer = *static_cast<const Response*>(response);
    return buffer ? std::string_view(buffer->text) : std::string_view();
}

template<class Function>
static std::uint64_t at(Function* function) { return reinterpret_cast<std::uint64_t>(function); }

static bool readMemory(std::uint64_t from, void* to, std::size_t size)
{
    std::memcpy(to, reinterpret_cast<const void*>(from), size);
    return true;
}

static std::shared_ptr<Completion> request(Input input, const std::string& first, const std::string& second, const std::string& body = {},
    const std::shared_ptr<void>& hold = {}, const Post* post = nullptr, int* target = nullptr)
{
    static int service = 7;
    input.firstSize = static_cast<std::uint32_t>(first.size()), input.secondSize = static_cast<std::uint32_t>(second.size());
    std::string bytes(reinterpret_cast<const char*>(&input), sizeof(input));
    bytes += first + second;
    if (post)
        bytes.append(reinterpret_cast<const char*>(post), sizeof(*post));
    return Request(target ? target : &service, hold, bytes, body, readMemory);
}

static std::string answer(const std::shared_ptr<Completion>& result)
{
    try
    {
        const auto text = result->Wait(std::chrono::milliseconds(0));
        return (result->httpError ? "error " : "") + text;
    }
    catch (const std::exception& refused) { return std::string("failed ") + refused.what(); }
}

int main()
{
    const std::string url(100, 'u'), body(300, 'b');
    for (const std::uint32_t mode : {1u, 2u})
        for (const bool succeeds : {true, false})
        {
            const auto function = mode == 1 ? at(get) : at(postText);
            std::uint64_t descriptor[] = {123, function, 0};
            Input input{at(descriptor), 123, 8, mode, function, {1, 2, 3}, 0, 0, 0};
            auto hold = std::make_shared<int>(1);
            const std::weak_ptr<int> service = hold;
            const auto result = request(input, url, mode == 1 ? "" : body, {}, hold);
            hold.reset();
            check(called == (mode == 1 ? "7 " + url + " 1 2" : "7 " + url + " " + body + " 1 3 2"), "Studio's function gets other values");
            check(answer(result).starts_with("failed Function response timed out"), "A request is answered before Studio answers");
            std::thread([&] { (succeeds ? success : error)->answer(body), success.reset(), error.reset(); }).join();
            check(answer(result) == (succeeds ? body : "error " + body), "An answer comes back changed");
            check(!service.expired(), "Another thread lets go of the service");
            for (int turn = 0; turn < 3 && !service.expired(); ++turn)
                CFRunLoopRunInMode(kCFRunLoopDefaultMode, 10, true);
            check(service.expired(), "The service is kept after its answer");
            descriptor[1] = 0;
            bool refused = false;
            try { request(input, url, ""); } catch (const std::exception&) { refused = true; }
            check(refused, "A function that was replaced is called");
        }

    const Publish publish{1ll << 40, 1ll << 41, 0, 456};
    std::uint64_t descriptor[] = {123, at(publishAs), 0};
    const auto published = request({at(descriptor), 123, 8, 11, descriptor[1], {1, 0, 0}, 0, 0, 0},
        std::string(reinterpret_cast<const char*>(&publish), sizeof(publish)), "");
    check(called == "7 1099511627776 2199023255552 0 1 456 0 0 0" && answer(published).empty(), "A place is published otherwise than asked");

    const float axes[]{0.5f, -1, 0.25f};
    const std::string at3(reinterpret_cast<const char*>(axes), sizeof(axes));
    const struct { std::uint32_t mode; std::uint64_t function; std::uint32_t values[3]; std::string more; const char* does; } inputs[] = {
        {6, at(connect), {12345, 0, 0}, "", "connect 12345"},
        {7, at(connect), {12345, 0, 0}, "", "connect 12345"},
        {8, at(button), {12345, 1002, 1}, "", "button 12345 1002 1"},
        {9, at(axis), {12345, 1010, 0}, at3, "button 12345 1010 0 4 -8 2"},
        {12, at(key), {1, 49, 0}, "", "key 1 49 0"},
        {13, at(click), {600, static_cast<std::uint32_t>(-4), 3}, "", "click 600 -4 1 1 0"},
    };
    for (const auto& played : inputs)
    {
        std::uint64_t member[] = {123, played.function, 0};
        const Input input{at(member), 123, 8, played.mode, played.function, {played.values[0], played.values[1], played.values[2]}, 0, 0, 0};
        check(answer(request(input, played.more, "")).empty() && called == played.does, "An input is played otherwise than asked");
        bool refused = false;
        try { request(input, played.more + "x", ""); } catch (const std::exception&) { refused = true; }
        check(refused, "An input of another size is played");
    }

    for (const std::uint32_t mode : {14u, 15u})
        for (const bool succeeds : {true, false})
        {
            Packages packages;
            auto root = std::make_shared<int>(5);
            std::uint64_t words[2], methods;
            std::memcpy(words, &root, sizeof(words)), std::memcpy(&methods, static_cast<void*>(&packages), 8);
            const std::uint64_t slot = mode == 14 ? 16 : 24;
            std::uint64_t function, method[] = {123, slot, 1};
            readMemory(methods + slot, &function, 8);
            const Input input{at(method), 123, 8, mode, function, {}, 0, 0, 0};
            const auto* const service = &packages;
            const std::string address(reinterpret_cast<const char*>(&service), sizeof(service));
            // The helper holds an instance by its owner alone.
            const std::shared_ptr<void> hold(reinterpret_cast<void*>(words[1]), [](void*) {});
            const auto result = request(input, address, "", {}, hold, nullptr, root.get());
            check(called == (mode == 14 ? "publish 5 0" : "set 5 0"), "A package is handled otherwise than asked");
            check(root.use_count() == 2 && packages.package == root, "Studio gets another reference to a package");
            if (!succeeds)
                error->answer("no");
            else if (mode == 14)
                packages.done->answer();
            else
                packages.replaced->answer(root);
            check(answer(result) == (succeeds ? "" : "error no"), "A package's answer comes back changed");
            method[2] = 0;
            bool refused = false;
            try { request(input, address, "", {}, hold, nullptr, root.get()); } catch (const std::exception&) { refused = true; }
            check(refused, "A method that was replaced is called");
            error.reset();
        }

    const Post post{at(construct), at(send), at(destroy), at(view), sizeof(std::runtime_error)};
    Input input{};
    input.mode = 10;
    const auto answered = [&](const void* response, const std::exception* refused) {
        const auto result = request(input, url, "image/png", body, {}, &post);
        check(called == url + " image/png 300" && requests == 0, "A post is sent otherwise than asked");
        posted->answer(response, refused), posted.reset();
        return answer(result);
    };
    const Response none, said = std::make_shared<Buffer>("said");
    check(answered(&said, nullptr) == "said", "A post's answer comes back changed");
    check(answered(&none, nullptr).empty(), "An empty answer is not empty");
    const RBX::http_status_error status("HTTP 400", said), silent("HTTP 500", none);
    check(answered(nullptr, &status) == "error HTTP 400: said", "A refusal does not say what Roblox answered");
    check(answered(nullptr, &silent) == "error HTTP 500", "A refusal without an answer says more");
    const std::runtime_error lost("Connection lost");
    check(answered(nullptr, &lost) == "error Connection lost", "An error comes back changed");
    return failures;
}
