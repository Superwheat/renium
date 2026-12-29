#pragma once
// The functions of other images that Studio calls, and how to take the place of
// one.
#include <cstdint>
#include <cstring>
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#include <mach-o/nlist.h>
#include <mach/mach.h>
#include <vector>

namespace renium_imports {
struct Image {
    const mach_header_64* header;
    std::intptr_t slide;
};
inline Image Studio() {
    for (std::uint32_t at = 0; at < _dyld_image_count(); ++at)
        if (const auto* image = _dyld_get_image_header(at); image && image->filetype == MH_EXECUTE)
            return {reinterpret_cast<const mach_header_64*>(image), _dyld_get_image_vmaddr_slide(at)};
    return {};
}

// Visits every slot of Studio's own image through which it calls another one.
template <typename Visit>
void Each(Visit visit) {
    const auto [header, slide] = Studio();
    if (!header) return;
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

inline bool Swap(void** slot, void* value) {
    const auto page = reinterpret_cast<vm_address_t>(slot) & ~(vm_page_size - 1);
    if (vm_protect(mach_task_self(), page, vm_page_size, false, VM_PROT_READ | VM_PROT_WRITE | VM_PROT_COPY) != KERN_SUCCESS) return false;
    __atomic_store_n(slot, value, __ATOMIC_RELEASE);
    return true;
}
}
