#pragma once
#include <Windows.h>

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
    {
        DWORD access = 0;
        if (!VirtualProtect(*slots, sizeof(void*), PAGE_READWRITE, &access))
            return GetLastError();
        InterlockedExchangePointer(*slots, reinterpret_cast<void*>(resetPages));
        VirtualProtect(*slots, sizeof(void*), access, &access);
    }
    return ERROR_SUCCESS;
}
