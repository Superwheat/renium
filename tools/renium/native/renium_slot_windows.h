#pragma once
#include <windows.h>
#include <cwchar>

// Puts `value` into a slot of Studio, only where `expected` holds it if that is
// given, and returns what stood there; null where its page cannot be written.
// Several of Renium's libraries change slots, each on a thread of its own, and
// the slots of one page share its access. So one of them goes at a time.
inline void* ExchangeSlot(void** slot, void* value, void* expected = nullptr) {
    wchar_t name[40];
    swprintf_s(name, L"Local\\renium-slots-%lu", GetCurrentProcessId());
    const auto turn = CreateMutexW(nullptr, FALSE, name);
    WaitForSingleObject(turn, INFINITE);
    void* held = nullptr;
    DWORD access = 0;
    if (VirtualProtect(slot, sizeof(*slot), PAGE_READWRITE, &access)) {
        held = expected ? InterlockedCompareExchangePointer(slot, value, expected) : InterlockedExchangePointer(slot, value);
        VirtualProtect(slot, sizeof(*slot), access, &access);
    }
    ReleaseMutex(turn);
    CloseHandle(turn);
    return held;
}
