#pragma once
#include "renium_tagged_callback.h"
#include <string>

// PackageUIService publishes the package `root` holds, or puts its latest
// version, which 0 stands for, in its place. Studio takes every argument by
// value: on Windows it also ends them, on a Mac the caller does.
namespace renium_package {
template<class Finish>
void Act(std::uintptr_t function, void* service, const std::shared_ptr<void>& root, bool publish, Finish finish) {
    using Shared = std::shared_ptr<void>;
    using Published = renium_tagged::Callback<>;
    using Updated = renium_tagged::Callback<const Shared&>;
    using Refused = renium_tagged::Callback<const std::string&>;
    const auto refused = [finish](const std::string& text) { finish(text, false); };
    if (publish)
        reinterpret_cast<void(*)(void*, Shared, bool, Published, Refused)>(function)(
            service, root, false, Published{[finish] { finish("", true); }}, Refused{refused});
    else
        reinterpret_cast<void(*)(void*, Shared, std::int64_t, Updated, Refused)>(function)(
            service, root, 0, Updated{[finish](const Shared&) { finish("", true); }}, Refused{refused});
}
}
