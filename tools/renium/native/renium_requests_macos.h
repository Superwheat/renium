#pragma once
#include <cstring>
#include <dispatch/dispatch.h>
#include <exception>
#include <memory>
#include <string>
#include <string_view>
#include <typeinfo>
#include "renium_package_call.h"
#include "renium_studio_functions.h"

// Requests to Roblox under Studio's login. Studio and this helper share the
// system's C++ library, so texts and errors go over as they are; an answer
// comes on any thread.
namespace renium_functions {
// How DataModel.HttpPostAsync posts, which itself would compress the body: the
// functions of a request, what views a response, and where the error of a
// refused request keeps its response.
struct Post { std::uint64_t construct, send, destroy, view, response; };

// StudioPublishService.PublishAs takes a value it has no use for: an empty one
// of the type its descriptor gives by default.
struct Publish {
    std::int64_t universe, place, group;
    std::uint64_t none;
};

template<class Function>
Function* At(std::uint64_t address) { return reinterpret_cast<Function*>(address); }

inline void Send(const Post& post, const std::string& url, const std::string& type, const std::string& body,
    const std::shared_ptr<Completion>& result) {
    const renium_tagged::Callback<const void*, const std::exception*> answer{[=](const void* response, const std::exception* error) {
        const auto view = At<std::string_view(const void*)>(post.view);
        if (response) return result->Finish(std::string(view(response)), true);
        std::string text = error->what();
        if (typeid(*error).name() == std::string_view("N3RBX17http_status_errorE")) {
            const auto said = view(reinterpret_cast<const char*>(error) + post.response);
            if (!said.empty()) text.append(": ").append(said);
        }
        result->Finish(std::move(text), false);
    }};
    alignas(16) unsigned char request[4096]{};
    At<void(void*, const std::string&, int, int)>(post.construct)(request, url, 0, 0);
    const std::unique_ptr<void, void(*)(void*)> constructed(request, At<void(void*)>(post.destroy));
    At<void(void*, const std::string&, const std::string&, bool, const void*, bool, bool)>(post.send)(
        request, body, type, false, &answer, false, true);
}

inline void ActOnPackage(const Input& input, void* service, void* instance, void* owner,
    const std::shared_ptr<Completion>& result) {
    using Shared = std::shared_ptr<void>;
    const void* const words[]{instance, owner};
    alignas(Shared) unsigned char held[sizeof(Shared)];
    static_assert(sizeof(words) == sizeof(held));
    std::memcpy(held, words, sizeof(held));
    const Shared root = *reinterpret_cast<const Shared*>(held);
    renium_package::Act(input.function, service, root, input.mode == 14,
        [result](const std::string& text, bool done) { result->Finish(text, done); });
}

// The modes and values of played input are the ones Windows has.
inline void Play(const Input& input, void* manager, const std::string& position) {
    int a[3];
    float at[3]{};
    std::memcpy(a, input.enums, sizeof(a));
    if (position.size() != (input.mode == 9 ? sizeof(at) : 0)) throw std::runtime_error("Invalid function request");
    std::memcpy(at, position.data(), position.size());
    if (input.mode == 6 || input.mode == 7)
        At<void(void*, int)>(input.function)(manager, a[0]);
    else if (input.mode == 8)
        At<void(void*, int, int, int)>(input.function)(manager, a[0], a[1], a[2]);
    else if (input.mode == 9)
        At<void(void*, int, int, float, float, float)>(input.function)(manager, a[0], a[1], at[0], at[1], at[2]);
    else if (input.mode == 12)
        At<void(void*, bool, int, bool, std::shared_ptr<void>)>(input.function)(manager, a[0] != 0, a[1], false, nullptr);
    else
        At<void(void*, int, int, int, bool, std::shared_ptr<void>, int)>(input.function)(
            manager, a[0], a[1], a[2] >> 1, (a[2] & 1) != 0, nullptr, 0);
}

template<class Read>
std::shared_ptr<Completion> Request(void* service, const std::shared_ptr<void>& hold, std::string_view request,
    const std::string& body, Read read) {
    Input input{};
    const auto take = [&](void* to, std::size_t size) {
        if (request.size() < size) throw std::runtime_error("Truncated function request");
        std::memcpy(to, request.data(), size);
        request.remove_prefix(size);
    };
    take(&input, sizeof(input));
    std::string first(input.firstSize, 0), second(input.secondSize, 0);
    take(first.data(), first.size());
    take(second.data(), second.size());
    const auto result = std::make_shared<Completion>();
    if (input.mode == 10) {
        Post post{};
        take(&post, sizeof(post));
        Send(post, first, second, body, result);
        return result;
    }
    const bool package = input.mode >= 14;
    void* receiver = service;
    if (package) {
        if (first.size() != sizeof(receiver)) throw std::runtime_error("Invalid function request");
        std::memcpy(&receiver, first.data(), sizeof(receiver));
    }
    // A method is named by its place in the table of its receiver, and a 1.
    std::uint64_t table = 0, member[2]{}, methods = 0;
    if (!read(input.descriptor, &table, sizeof(table)) || table != input.table
        || !read(input.descriptor + input.field, member, sizeof(member)) || member[1] != package
        || (package && (!read(reinterpret_cast<std::uint64_t>(receiver), &methods, sizeof(methods))
            || !read(methods + member[0], &member[0], sizeof(member[0]))))
        || member[0] != input.function)
        throw std::runtime_error("Function binding was replaced before execution");
    if (package) {
        ActOnPackage(input, receiver, service, hold.get(), result);
        return result;
    }
    if ((input.mode >= 6 && input.mode <= 9) || input.mode == 12 || input.mode == 13) {
        Play(input, service, first);
        result->Finish("", true);
        return result;
    }
    // The last answer may come after the place was closed, on a thread where
    // Studio must not take a service apart.
    const std::shared_ptr<void> held(service, [hold](void*) mutable {
        dispatch_async_f(dispatch_get_main_queue(), new std::shared_ptr<void>(std::move(hold)),
            [](void* last) { delete static_cast<std::shared_ptr<void>*>(last); });
    });
    if (input.mode == 11) {
        Publish publish{};
        if (first.size() != sizeof(publish)) throw std::runtime_error("Invalid function request");
        std::memcpy(&publish, first.data(), sizeof(publish));
        const std::uint64_t none[10]{publish.none};
        const auto [publishes, retries, opens] = input.enums;
        At<void(void*, std::int64_t, std::int64_t, std::int64_t, bool, const void*, bool, bool)>(input.function)(
            service, publish.universe, publish.place, publish.group, publishes, none, retries, opens);
        result->Finish("", true);
        return result;
    }
    using Answer = renium_tagged::Callback<const std::string&>;
    const auto answer = [&](bool success) {
        return Answer{[held, result, success](const std::string& text) { result->Finish(text, success); }};
    };
    Answer success = answer(true), error = answer(false);
    const auto [a, b, c] = input.enums;
    if (input.mode == 1)
        At<void(void*, std::string, int, int, Answer*, Answer*)>(input.function)(service, first, a, b, &success, &error);
    else if (input.mode == 2)
        At<void(void*, std::string, std::string, int, int, int, Answer*, Answer*)>(input.function)(
            service, first, second, a, b, c, &success, &error);
    else throw std::runtime_error("Invalid function request");
    return result;
}
}
