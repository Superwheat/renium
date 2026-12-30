#pragma once
#include "renium_slot_windows.h"

// Wine takes pages that a program decommits out of their memory area, and each
// piece of them that is committed again becomes an area of its own. Pages whose
// content is only reset stay where they are, and read as zero the next time.
static BOOL WINAPI resetPages(void* address, SIZE_T size, DWORD how)
{
    if (how != MEM_DECOMMIT || !size)
        return VirtualFree(address, size, how);
    return VirtualAlloc(address, size, MEM_RESET, PAGE_READWRITE) != nullptr;
}

// The import slots of VirtualFree, up to a null.
extern "C" __declspec(dllexport) DWORD WINAPI ReniumKeepPages(void*** slots)
{
    for (; *slots; ++slots)
        if (!ExchangeSlot(*slots, reinterpret_cast<void*>(resetPages)))
            return ERROR_NOACCESS;
    return ERROR_SUCCESS;
}
