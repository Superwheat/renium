#pragma once
#include <cstdint>
#include <cstring>
#include <libkern/OSCacheControl.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <mutex>
#include <string>

namespace renium_code_patch
{
// Studio is re-signed with executable page protection disabled, so a private
// copy of the code page with the new instruction can run. Studio's own threads
// run code of that page all along: the copy takes its place in one step, and
// no moment is left in which the page cannot run.
inline bool Patch(std::uintptr_t address, const void* code, std::size_t length, std::string& error)
{
    static std::mutex mutex;
    std::lock_guard<std::mutex> lock(mutex);
    const auto self = mach_task_self();
    const mach_vm_size_t size = vm_page_size;
    const auto offset = address & (size - 1);
    mach_vm_address_t page = address - offset, copy = 0;
    auto result = mach_vm_allocate(self, &copy, size, VM_FLAGS_ANYWHERE);
    if (result != KERN_SUCCESS)
    {
        error = "could not copy Studio code: " + std::to_string(result);
        return false;
    }
    std::memcpy(reinterpret_cast<void*>(copy), reinterpret_cast<const void*>(page), size);
    std::memcpy(reinterpret_cast<void*>(copy + offset), code, length);
    result = mach_vm_protect(self, copy, size, FALSE, VM_PROT_READ | VM_PROT_EXECUTE);
    if (result == KERN_SUCCESS)
    {
        sys_icache_invalidate(reinterpret_cast<void*>(copy), size);
        vm_prot_t current = VM_PROT_NONE, most = VM_PROT_NONE;
        result = mach_vm_remap(
            self, &page, size, 0, VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE, self, copy, FALSE, &current, &most,
            VM_INHERIT_COPY);
    }
    mach_vm_deallocate(self, copy, size);
    if (result != KERN_SUCCESS)
    {
        error = "could not replace Studio code: " + std::to_string(result);
        return false;
    }
    sys_icache_invalidate(reinterpret_cast<void*>(address), length);
    if (std::memcmp(reinterpret_cast<const void*>(address), code, length))
    {
        error = "Studio code patch was not retained";
        return false;
    }
    return true;
}

inline bool PatchInstruction(std::uintptr_t address, std::uint32_t value, std::string& error)
{
    return Patch(address, &value, sizeof(value), error);
}
} // namespace renium_code_patch
