#include <atomic>
#include <cassert>
#include <thread>
#include <vector>
#include "../renium_code_patch_macos.h"

// Threads run code of a page all along while another instruction of it changes.
int main()
{
#if defined(__aarch64__)
    mach_vm_address_t page = 0;
    assert(mach_vm_allocate(mach_task_self(), &page, vm_page_size, VM_FLAGS_ANYWHERE) == KERN_SUCCESS);
    auto* code = reinterpret_cast<std::uint32_t*>(page);
    code[0] = 0xd2800020; // mov x0, #1
    code[1] = 0xd65f03c0; // ret
    assert(mach_vm_protect(mach_task_self(), page, vm_page_size, FALSE, VM_PROT_READ | VM_PROT_EXECUTE) == KERN_SUCCESS);
    sys_icache_invalidate(code, vm_page_size);
    const auto run = reinterpret_cast<long (*)()>(code);
    std::atomic<bool> stop{false};
    std::vector<std::thread> threads;
    for (int thread = 0; thread < 4; ++thread)
        threads.emplace_back([&] {
            while (!stop)
                assert(run() == 1);
        });
    std::string error;
    for (std::uint32_t value = 1; value <= 2000; ++value)
        assert(renium_code_patch::PatchInstruction(page + 4000, value, error) && code[1000] == value);
    stop = true;
    for (auto& thread : threads)
        thread.join();
    assert(renium_code_patch::PatchInstruction(page, 0xd2800040, error) && run() == 2);
#endif
}
