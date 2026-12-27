#include <Windows.h>
#include <ehdata.h>

#include <algorithm>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <functional>
#include <memory>
#include <mutex>
#include <new>
#include <ostream>
#include <sstream>
#include <stdexcept>
#include <string>
#include <string_view>
#include <type_traits>
#include <typeinfo>
#include <utility>
#include <vector>
#include "renium_engine_allocator_windows.h"
#include "renium_studio_history.h"
#include "renium_studio_terrain.h"
#include "renium_memory_areas_windows.h"

#if defined(_M_IX86) || defined(_M_X64)
#include <immintrin.h>
#endif

#include "renium_capture_context.h"

extern "C" __declspec(dllexport) const std::uint32_t ReniumSerializerAbiVersion = ReniumSerializerVersion;

#include "renium_capture_roots.h"

// 32 bits tell an instance's row, and all of them set tell none.
static constexpr std::size_t CaptureMaxRows = UINT32_MAX - 1;

// MSVC release basic_string returned by the engine. Never destroy its heap
// storage using this /MT helper's allocator.
struct EngineString
{
    union { char inlineBytes[16]; char* heap; } storage;
    std::size_t size;
    std::size_t capacity;
};
static_assert(sizeof(EngineString) == 32);

using ContextBuilder = void*(__fastcall*)(void*, void*);
using ContextDestroy = void(__fastcall*)(void*);
using RootCollector = void(__fastcall*)(void*, void*);
using Deallocator = void(__fastcall*)(void*, std::size_t);
using Serializer = void*(__fastcall*)(
    std::ostream*,
    void*,
    void*,
    void*,
    int,
    void*,
    void*,
    void*,
    void*,
    void*,
    void*,
    void*);

struct RunState
{
    ReniumSerializerParams* params;
    ContextDestroy destroy;
    Deallocator deallocate;
    std::uint32_t ownerCount;
    void* owners[257];
    alignas(16) unsigned char context[0x100];
    alignas(16) unsigned char collectedRoots[0x40];
    std::ostringstream* stream;
    std::string* bytes;
    bool contextBuilt;
    bool rootsCollected;
    bool streamBuilt;
    bool bytesBuilt;
    bool fileCreated;
    HANDLE file;
    const std::atomic<bool>* cancelled;
    std::vector<void*>* pending;
    std::vector<CaptureIdentityRow>* identities;
    EngineString debugString;
    bool debugStringBuilt;
};

struct SharedVector
{
    SharedInstance* begin;
    SharedInstance* end;
    SharedInstance* capacity;
};

static void SetError(ReniumSerializerParams* params, const char* message)
{
    strncpy_s(params->error, message, _TRUNCATE);
}

static std::uint32_t GetMxcsr()
{
#if defined(_M_IX86) || defined(_M_X64)
    return _mm_getcsr();
#else
    return 0;
#endif
}

static void SetMxcsr(std::uint32_t value)
{
#if defined(_M_IX86) || defined(_M_X64)
    _mm_setcsr(value);
#else
    (void)value;
#endif
}

static bool AddOwnerReference(void* owner)
{
    if (!owner)
        return true;
    auto uses = reinterpret_cast<volatile long*>(
        reinterpret_cast<unsigned char*>(owner) + 8);
    auto current = *uses;
    while (current > 0)
    {
        const auto previous = InterlockedCompareExchange(uses, current + 1, current);
        if (previous == current)
            return true;
        current = previous;
    }
    return false;
}

static void ReleaseOwnerReference(void* owner)
{
    if (!owner)
        return;
    auto bytes = reinterpret_cast<unsigned char*>(owner);
    if (InterlockedDecrement(reinterpret_cast<volatile long*>(bytes + 8)) != 0)
        return;
    auto vtable = *reinterpret_cast<void***>(owner);
    reinterpret_cast<void(__fastcall*)(void*)>(vtable[0])(owner);
    if (InterlockedDecrement(reinterpret_cast<volatile long*>(bytes + 12)) == 0)
        reinterpret_cast<void(__fastcall*)(void*)>(vtable[1])(owner);
}

#include "renium_continuation_windows.h"

static std::uint64_t ElapsedMicros(
    const LARGE_INTEGER& start,
    const LARGE_INTEGER& finish,
    const LARGE_INTEGER& frequency)
{
    return static_cast<std::uint64_t>(
        (finish.QuadPart - start.QuadPart) * 1000000 / frequency.QuadPart);
}

static void CheckSerializerDeadline(const RunState* state)
{
    if (state->cancelled->load(std::memory_order_acquire) ||
        GetTickCount64() >= state->params->deadlineTick)
        throw std::runtime_error("Native snapshot cancelled or exceeded its deadline");
}

static void CheckCaptureWindow(const ReniumSerializerParams* params)
{
    DWORD pid = params->processId;
    // Headless Studio has no window.
    const auto window = reinterpret_cast<HWND>(params->window);
    // Title is checked from the host before and after capture. GetWindowTextW
    // inside the owning process can dispatch WM_GETTEXT; never do that while
    // holding the DataModel lock.
    if (params->processId != GetCurrentProcessId() ||
        (window && !GetWindowThreadProcessId(window, &pid)) || pid != params->processId)
        throw std::runtime_error("Studio process or window identity changed before capture");
}

static std::size_t CaptureChildCount(const SharedVector* children)
{
    if (!children) return 0;
    const auto begin = reinterpret_cast<std::uintptr_t>(children->begin);
    const auto end = reinterpret_cast<std::uintptr_t>(children->end);
    const auto capacity = reinterpret_cast<std::uintptr_t>(children->capacity);
    if ((!begin && (end || capacity)) || begin % alignof(SharedInstance) ||
        end < begin || capacity < end || (end - begin) % sizeof(SharedInstance) ||
        (capacity - begin) % sizeof(SharedInstance) ||
        (capacity - begin) / sizeof(SharedInstance) > CaptureMaxRows)
        throw std::runtime_error("Invalid native capture children vector");
    return (end - begin) / sizeof(SharedInstance);
}

static void DestroyDebugString(RunState* state)
{
    if (!state->debugStringBuilt) return;
    state->debugStringBuilt = false; // Never retry if the engine free itself faults.
    auto& text = state->debugString;
    if (text.capacity >= 16)
    {
        auto allocation = static_cast<void*>(text.storage.heap);
        auto size = text.capacity + 1;
        if (size >= 0x1000)
        {
            allocation = reinterpret_cast<void**>(allocation)[-1];
            size += 0x27;
        }
        state->deallocate(allocation, size);
    }
}

static void CaptureIdentity(RunState* state, void* instance, CaptureIdentityRow& row)
{
    const auto params = state->params;
    using IdentityGetter = void*(__fastcall*)(void*, void*, void*);
    const auto identity = reinterpret_cast<IdentityGetter>(params->identityGetter)(
        reinterpret_cast<void*>(params->identityBinding), row.id, instance);
    if (identity != row.id)
        throw std::runtime_error("Native UniqueId return-buffer ABI changed");
    using DebugIdGetter = void*(__fastcall*)(void*, void*, std::int32_t);
    const auto textResult = reinterpret_cast<DebugIdGetter>(params->debugIdGetter)(
        instance, &state->debugString, 32);
    state->debugStringBuilt = true;
    const auto& text = state->debugString;
    if (textResult != &text || !text.size || text.size >= sizeof(row.debugId) ||
        text.size > text.capacity)
        throw std::runtime_error("Native GetDebugId returned an invalid string");
    const auto data = text.capacity < 16 ? text.storage.inlineBytes : text.storage.heap;
    if (memchr(data, '\0', text.size) || data[text.size] != '\0')
        throw std::runtime_error("Native GetDebugId returned invalid text");
    memcpy(row.debugId, data, text.size);
    DestroyDebugString(state);
}

static void CaptureIdentities(RunState* state)
{
    const auto params = state->params;
    state->pending = new std::vector<void*>;
    state->identities = new std::vector<CaptureIdentityRow>;
    auto& pending = *state->pending;
    auto& rows = *state->identities;
    pending.reserve(params->count);
    rows.reserve(params->count);
    for (std::uint32_t index = 0; index < params->count; ++index)
    {
        auto root = params->roots[index].instance;
        const auto self = reinterpret_cast<const SharedInstance*>(
            static_cast<unsigned char*>(root) + params->selfOffset);
        if (self->instance != root || self->owner != params->roots[index].owner)
            throw std::runtime_error("Selected service self identity changed before capture");
        if (!params->selectedRoots && *reinterpret_cast<void**>(static_cast<unsigned char*>(root) + params->parentOffset) !=
            reinterpret_cast<void*>(params->dataModel + params->dataModelInstanceOffset))
            throw std::runtime_error("Selected service parent changed before capture");
        pending.push_back(root);
        rows.push_back({{}, {}, UINT32_MAX, 0});
    }
    for (std::size_t index = 0; index < pending.size(); ++index)
    {
        CheckSerializerDeadline(state);
        auto instance = static_cast<unsigned char*>(pending[index]);
        CaptureIdentity(state, instance, rows[index]);

        const auto children = *reinterpret_cast<const SharedVector* const*>(instance + params->childrenOffset);
        const auto count = CaptureChildCount(children);
        if (count > CaptureMaxRows - pending.size())
            throw std::runtime_error("Native capture exceeds its instance bound");
        for (std::size_t childIndex = 0; childIndex < count; ++childIndex)
        {
            const auto& child = children->begin[childIndex];
            if (!child.instance || !child.owner)
                throw std::runtime_error("Native capture child has no ownership");
            auto childBytes = static_cast<unsigned char*>(child.instance);
            const auto self = reinterpret_cast<const SharedInstance*>(childBytes + params->selfOffset);
            if (self->instance != child.instance || self->owner != child.owner ||
                *reinterpret_cast<void* const*>(childBytes + params->parentOffset) != instance)
                throw std::runtime_error("Native capture child identity or parent changed");
            pending.push_back(child.instance);
            rows.push_back({{}, {}, static_cast<std::uint32_t>(index), 0});
        }
    }
    params->identitySize = rows.size() * sizeof(CaptureIdentityRow);
}

static bool SelectedCapturePathPresent(const ReniumSerializerParams& p, const CaptureRootRequest& root)
{
    return CapturePathPresent(root, reinterpret_cast<void*>(p.dataModel + p.dataModelInstanceOffset),
            [&](void* object) {
                const auto list = *reinterpret_cast<const SharedVector* const*>(
                    static_cast<unsigned char*>(object) + p.childrenOffset);
                const auto count = CaptureChildCount(list);
                return std::make_pair(list ? list->begin : nullptr, count);
            }, [&](void* object) {
                return *reinterpret_cast<const SharedInstance*>(
                    static_cast<unsigned char*>(object) + p.selfOffset);
            }, [&](void* object) {
                return *reinterpret_cast<void**>(static_cast<unsigned char*>(object) + p.parentOffset);
            });
}

static void SelectCaptureInstances(RunState* state)
{
    auto& p = *state->params;
    auto& selected = *reinterpret_cast<CaptureRoots*>(p.selectedRoots);
    if (!selected.count || selected.count > 256 || selected.reserved)
        throw std::runtime_error("capture-root-path detector: invalid root count");
    p.count = 0;
    const auto model = reinterpret_cast<void*>(p.dataModel + p.dataModelInstanceOffset);
    for (std::uint32_t i = 0; i < selected.count; ++i) {
        CheckSerializerDeadline(state);
        auto& root = selected.roots[i];
        if (root.depth > 64 || root.reserved > 1)
            throw std::runtime_error("capture-root-path detector: invalid path depth or scope");
        root.receipt = {root.depth ? 2u : 1u, UINT32_MAX, 0, 1, {}};
        if (!SelectedCapturePathPresent(p, root)) continue;
        const auto& node = root.path[root.depth - 1];
        CaptureIdentityRow identity{};
        CaptureIdentity(state, node.object.instance, identity);
        if (!root.expectedDebugId[0] || root.expectedDebugId[47] ||
            std::memcmp(identity.debugId, root.expectedDebugId, 48)) continue;
        // Reject overlap instead of duplicating rows or silently dropping a root.
        for (std::uint32_t j = 0; j < i; ++j) {
            const auto& other = selected.roots[j];
            if (other.receipt.status) continue;
            const auto depth = (std::min)(root.depth, other.depth);
            if (root.path[depth - 1].object.instance == other.path[depth - 1].object.instance)
                throw std::runtime_error("capture-root-path detector: overlapping roots");
        }
        const auto parent = root.depth == 1 ? model : root.path[root.depth - 2].object.instance;
        CaptureIdentity(state, parent, root.receipt.parent);
        root.receipt.parent.parent = UINT32_MAX;
        root.receipt.status = 0;
        root.receipt.row = p.count;
        root.receipt.sibling = static_cast<std::uint32_t>(node.sibling);
        p.roots[p.count++] = node.object;
    }
}

static bool WriteSnapshotBytes(RunState* state, const void* bytes, std::size_t size)
{
    auto data = static_cast<const unsigned char*>(bytes);
    while (size)
    {
        CheckSerializerDeadline(state);
        const auto chunk = static_cast<DWORD>(size > 1024 * 1024 ? 1024 * 1024 : size);
        DWORD written = 0;
        if (!WriteFile(state->file, data, chunk, &written, nullptr) || written != chunk)
            return false;
        data += written;
        size -= written;
    }
    return true;
}

static DWORD RunCore(RunState* state)
{
    auto params = state->params;
    CheckSerializerDeadline(state);
    if (params->captureMode) CheckCaptureWindow(params);
    auto builder = reinterpret_cast<ContextBuilder>(
        params->moduleBase + params->contextBuilderRva);
    auto collectRoots = reinterpret_cast<RootCollector>(
        params->moduleBase + params->rootCollectorRva);
    auto serializer = reinterpret_cast<Serializer>(
        params->moduleBase + params->serializerRva);
    state->destroy = reinterpret_cast<ContextDestroy>(
        params->moduleBase + params->contextDestroyRva);
    state->deallocate = reinterpret_cast<Deallocator>(
        params->moduleBase + params->deallocatorRva);

    // Recheck captured roots under the DataModel lock before touching their
    // owners. A service may have been removed after the host's discovery.
    const auto model = params->dataModel + params->dataModelInstanceOffset;
    const auto identity = reinterpret_cast<const SharedInstance*>(model + params->selfOffset);
    if (identity->instance != reinterpret_cast<void*>(model) ||
        identity->owner != reinterpret_cast<void*>(params->dataModelOwner))
        throw std::runtime_error("DataModel identity changed before native snapshot");
    if (params->captureMode) CheckCaptureContext(*params, reinterpret_cast<const void*>(model));
    const auto children = *reinterpret_cast<const SharedVector* const*>(model + params->childrenOffset);
    if (!children || !children->begin || children->end < children->begin ||
        children->end - children->begin > 256)
        throw std::runtime_error("DataModel root layout changed before native snapshot");
    if (params->selectedRoots) SelectCaptureInstances(state);
    else for (std::uint32_t index = 0; index < params->count; ++index)
    {
        const auto& expected = params->roots[index];
        bool present = false;
        for (auto child = children->begin; child != children->end; ++child)
            if (child->instance == expected.instance && child->owner == expected.owner)
            {
                present = true;
                break;
            }
        if (!present) throw std::runtime_error("Service identity changed before native snapshot");
    }

    if (params->dataModelOwner)
    {
        auto owner = reinterpret_cast<void*>(params->dataModelOwner);
        if (!AddOwnerReference(owner))
        {
            params->status = 0xE006;
            SetError(params, "DataModel owner expired");
            return params->status;
        }
        state->owners[state->ownerCount++] = owner;
    }

    for (std::uint32_t index = 0; index < params->count; ++index)
    {
        auto owner = params->roots[index].owner;
        if (!AddOwnerReference(owner))
        {
            params->status = 0xE007;
            SetError(params, "root owner expired");
            return params->status;
        }
        if (owner)
            state->owners[state->ownerCount++] = owner;
    }

    if (params->requestedMxcsr)
        SetMxcsr(params->requestedMxcsr);

    LARGE_INTEGER frequency{};
    LARGE_INTEGER started{};
    LARGE_INTEGER finished{};
    QueryPerformanceFrequency(&frequency);

    SharedVector roots{
        params->roots,
        params->roots + params->count,
        params->roots + params->count,
    };
    if (!params->placeMode)
    {
        QueryPerformanceCounter(&started);
        builder(state->context, reinterpret_cast<void*>(params->dataModel));
        state->contextBuilt = true;
        QueryPerformanceCounter(&finished);
        params->contextMicros = ElapsedMicros(started, finished, frequency);

        QueryPerformanceCounter(&started);
        collectRoots(state->collectedRoots, &roots);
        state->rootsCollected = true;
        QueryPerformanceCounter(&finished);
        params->collectMicros = ElapsedMicros(started, finished, frequency);

        auto collected = reinterpret_cast<void**>(state->collectedRoots);
        params->collectedCount =
            (reinterpret_cast<std::uintptr_t>(collected[1]) -
             reinterpret_cast<std::uintptr_t>(collected[0])) /
            sizeof(void*);
        params->collectedCapacityBytes =
            reinterpret_cast<std::uintptr_t>(collected[2]) -
            reinterpret_cast<std::uintptr_t>(collected[0]);
    }

    params->status = 2;
    state->stream = new std::ostringstream(std::ios::binary | std::ios::out);
    state->streamBuilt = true;
    QueryPerformanceCounter(&started);
    params->timeline.ticks[3] = started.QuadPart;
    if (params->selectedRoots && !params->count) { /* All roots are stale; no engine call. */ }
    else if (params->placeMode)
    {
        // Rust already validated this build's layout and captured these roots.
        auto instance = reinterpret_cast<unsigned char*>(params->dataModel) +
            params->dataModelInstanceOffset;
        serializer(
            static_cast<std::ostream*>(state->stream),
            instance,
            &roots,
            nullptr,
            // 8 takes what is not Archivable too, which a saved place leaves out.
            params->captureMode ? 0x48 : 0x40,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr);
    }
    else
    {
        serializer(
            static_cast<std::ostream*>(state->stream),
            nullptr,
            &roots,
            state->context,
            0,
            state->collectedRoots,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr,
            nullptr);
    }
    QueryPerformanceCounter(&finished);
    params->serializeMicros = ElapsedMicros(started, finished, frequency);
    params->timeline.ticks[4] = finished.QuadPart;
    CheckSerializerDeadline(state);
    if (params->captureMode)
    {
        const auto size = state->stream->view().size();
        if (size < 32 && !(params->selectedRoots && !params->count && !size))
            throw std::runtime_error("Native capture is empty");
        QueryPerformanceCounter(&started);
        if (params->selectedRoots) {
            const auto& selected = *reinterpret_cast<const CaptureRoots*>(params->selectedRoots);
            for (std::uint32_t i = 0; i < selected.count; ++i)
                if (!selected.roots[i].receipt.status && !SelectedCapturePathPresent(*params, selected.roots[i]))
                    throw std::runtime_error("capture-root-path detector: ancestry changed during serialization");
        }
        CaptureIdentities(state);
        QueryPerformanceCounter(&finished);
        params->identityMicros = ElapsedMicros(started, finished, frequency);
        CheckCaptureWindow(params);
    }
    LARGE_INTEGER identityFinished{};
    QueryPerformanceCounter(&identityFinished);
    params->timeline.ticks[5] = identityFinished.QuadPart;
    params->status = 3;

    if (!params->captureMode)
    {
        state->bytes = new std::string(state->stream->str());
        state->bytesBuilt = true;
    }
    const auto payload = params->captureMode ? state->stream->view() : std::string_view(*state->bytes);
    params->outputSize = payload.size();
    CheckSerializerDeadline(state);
    state->file = CreateFileW(
        params->outputPath,
        GENERIC_WRITE,
        params->captureMode ? FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE : 0,
        nullptr,
        params->captureMode ? OPEN_EXISTING : CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL,
        nullptr);
    if (state->file == INVALID_HANDLE_VALUE)
    {
        state->file = nullptr;
        params->status = 0xE002;
        SetError(params, "CreateFileW failed");
        return params->status;
    }
    state->fileCreated = !params->captureMode;
    if (params->captureMode)
    {
        LARGE_INTEGER start{};
        start.QuadPart = sizeof(CaptureContextResponse);
        if (!SetFilePointerEx(state->file, start, nullptr, FILE_BEGIN))
            throw std::runtime_error("Cannot position native capture transport");
    }

    QueryPerformanceCounter(&started);
    params->timeline.ticks[6] = started.QuadPart;
    bool wrote = WriteSnapshotBytes(state, payload.data(), payload.size());
    if (wrote && params->captureMode)
        wrote = WriteSnapshotBytes(state, state->identities->data(), params->identitySize);
    if (wrote && params->selectedRoots) {
        const auto& selected = *reinterpret_cast<const CaptureRoots*>(params->selectedRoots);
        for (std::uint32_t i = 0; wrote && i < selected.count; ++i)
            wrote = WriteSnapshotBytes(state, &selected.roots[i].receipt, sizeof(CaptureRootReceipt));
    }
    if (wrote && !params->captureMode)
        wrote = FlushFileBuffers(state->file) != FALSE;
    CloseHandle(state->file);
    state->file = nullptr;
    QueryPerformanceCounter(&finished);
    params->writeMicros = ElapsedMicros(started, finished, frequency);
    params->timeline.ticks[7] = finished.QuadPart;
    if (!wrote)
    {
        if (state->fileCreated) DeleteFileW(params->outputPath);
        params->status = 0xE003;
        SetError(params, "WriteFile failed");
        return params->status;
    }

    CheckSerializerDeadline(state);
    params->status = 4;
    return 0;
}

static void DestroyDebugStringCaught(RunState* state);

static void CleanupCore(RunState* state)
{
    if (state->file) { CloseHandle(state->file); state->file = nullptr; }
    DestroyDebugStringCaught(state);
    delete state->identities;
    state->identities = nullptr;
    delete state->pending;
    state->pending = nullptr;
    if (state->bytesBuilt)
    {
        delete state->bytes;
        state->bytes = nullptr;
        state->bytesBuilt = false;
    }
    if (state->streamBuilt)
    {
        delete state->stream;
        state->stream = nullptr;
        state->streamBuilt = false;
    }
    if (state->rootsCollected)
    {
        auto collected = reinterpret_cast<void**>(state->collectedRoots);
        if (collected[0])
        {
            auto allocation = collected[0];
            auto allocationSize = static_cast<std::size_t>(
                state->params->collectedCapacityBytes);
            if (allocationSize >= 0x1000)
            {
                allocationSize += 0x27;
                allocation = reinterpret_cast<void**>(allocation)[-1];
            }
            state->deallocate(allocation, allocationSize);
        }
        state->rootsCollected = false;
    }
    if (state->contextBuilt)
    {
        state->destroy(state->context);
        state->contextBuilt = false;
    }
    while (state->ownerCount)
        ReleaseOwnerReference(state->owners[--state->ownerCount]);
}

static int RecordException(
    ReniumSerializerParams* params,
    EXCEPTION_POINTERS* exception)
{
    const auto code = exception->ExceptionRecord->ExceptionCode;
    if (code == 0xE06D7363)
        return EXCEPTION_CONTINUE_SEARCH;
    const auto address = exception->ExceptionRecord->ExceptionAddress;
    params->status = 0xE100 | (code & 0xFF);
    sprintf_s(
        params->error,
        "structured exception 0x%08X at %p",
        static_cast<unsigned>(code),
        address);
    return EXCEPTION_EXECUTE_HANDLER;
}

static void DestroyDebugStringCaught(RunState* state)
{
    __try { DestroyDebugString(state); }
    __except (RecordException(state->params, GetExceptionInformation()))
    {
        state->debugStringBuilt = false; // Do not retry a faulting engine free.
    }
}

static DWORD RunCaught(RunState* state)
{
    DWORD result = 0;
    __try
    {
        result = RunCore(state);
    }
    __except (RecordException(state->params, GetExceptionInformation()))
    {
        result = state->params->status;
    }
    return result;
}

static DWORD RunCppCaught(RunState* state)
{
    try
    {
        return RunCaught(state);
    }
    catch (const std::exception& exception)
    {
        state->params->status = 0xE004;
        SetError(state->params, exception.what());
        return state->params->status;
    }
    catch (...)
    {
        state->params->status = 0xE005;
        SetError(state->params, "unknown C++ exception");
        return state->params->status;
    }
}

static void CleanupCaught(RunState* state)
{
    __try
    {
        CleanupCore(state);
    }
    __except (RecordException(state->params, GetExceptionInformation()))
    {
    }
}

static DWORD RunSerializer(ReniumSerializerParams* params, const std::atomic<bool>* cancelled)
{
    if (!params)
        return 0xE000;
    params->status = 1;
    params->outputSize = 0;
    params->contextMicros = 0;
    params->collectMicros = 0;
    params->serializeMicros = 0;
    params->writeMicros = 0;
    params->collectedCount = 0;
    params->collectedCapacityBytes = 0;
    params->identitySize = 0;
    params->identityMicros = 0;
    params->initialMxcsr = GetMxcsr();
    params->error[0] = '\0';
    if (!params->moduleBase ||
        !params->serializerRva ||
        !params->contextBuilderRva ||
        !params->contextDestroyRva ||
        !params->rootCollectorRva ||
        !params->deallocatorRva ||
        !params->dataModel ||
        params->dataModelInstanceOffset > 0x800 ||
        params->dataModelInstanceOffset % 8 != 0 ||
        params->childrenOffset > 0x200 || params->childrenOffset % 8 != 0 ||
        params->selfOffset > 0x80 || params->selfOffset % 8 != 0 ||
        !params->count ||
        params->count > 256 ||
        !params->outputPath[0] || params->outputPath[519] || params->captureMode > 1 ||
        (params->captureMode && (!params->placeMode || !params->identityBinding ||
            !params->identityGetter || !params->debugIdGetter ||
            !params->processId || params->contextReserved ||
            params->parentOffset > 0x200 || params->parentOffset % 8)))
    {
        params->status = 0xE001;
        SetError(params, "invalid parameters");
        return params->status;
    }

    RunState state{};
    state.params = params;
    state.cancelled = cancelled;
    const auto result = RunCppCaught(&state);
    CleanupCaught(&state);
    LARGE_INTEGER cleaned{};
    QueryPerformanceCounter(&cleaned);
    params->timeline.ticks[8] = cleaned.QuadPart;
    SetMxcsr(params->initialMxcsr);
    if ((result || params->status != 4) && state.fileCreated) DeleteFileW(params->outputPath);
    return result ? result : (params->status == 4 ? 0 : params->status);
}

struct PackageActionParams
{
    std::uint64_t taskContext;
    std::uint64_t target;
    std::uint64_t owner;
    std::uint64_t window;
    std::uint64_t action;
    std::uint32_t timeoutMs;
    std::uint32_t status;
    std::uint32_t exceptionCode;
    std::uint32_t enabled;
    std::uint32_t uiThreadId;
    std::uint32_t found;
    char actionName[96];
    char error[256];
    std::uint64_t dataModel;
    std::uint64_t dataModelOwner;
    std::uint64_t moduleBase;
    std::uint64_t value;
    std::uint64_t operationRva;
    std::uint64_t submitTaskRva;
    std::uint64_t deadlineTick;
    std::uint64_t actionDeadlineTick;
    std::uint64_t reservedRva;
    std::uint32_t mode;
    std::uint32_t resultValid;
    unsigned char result[128];
    unsigned char reserved[64];
};

static_assert(sizeof(PackageActionParams) == 688);

using SubmitDataModelTask = renium_continuation::SubmitDataModelTask;
using SetPackageModifiedState = void(__fastcall*)(void*, std::uint32_t);
using PublishPackage = void(__fastcall*)(
    void*,
    const SharedInstance*,
    bool,
    const std::function<void()>*,
    const std::function<void(std::string)>*);
using SetPackageVersion = void(__fastcall*)(
    void*,
    const std::shared_ptr<void>*,
    std::int64_t,
    const std::function<void(std::shared_ptr<void>)>*,
    const std::function<void(std::string)>*);

static void SetPackageActionError(PackageActionParams* params, const char* message)
{
    strncpy_s(params->error, message, _TRUNCATE);
}

static DWORD RemainingMilliseconds(std::uint64_t deadline)
{
    const auto now = GetTickCount64();
    if (now >= deadline)
        return 0;
    const auto remaining = deadline - now;
    return remaining > MAXDWORD ? MAXDWORD : static_cast<DWORD>(remaining);
}

struct SerializerTask
{
    ReniumSerializerParams result{};
    std::unique_ptr<CaptureRoots> selected;
    HANDLE completed = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    bool delivered = false;
    std::atomic<bool> cancelled{false};
    ~SerializerTask()
    {
        if (!delivered && result.status == 4 && !result.captureMode) DeleteFileW(result.outputPath);
        if (completed) CloseHandle(completed);
    }
};

static DWORD QueueSerializer(ReniumSerializerParams* params)
{
    if (!params || !params->taskContext || !params->submitTask || !params->dataModelOwner ||
        !params->timeoutMs || params->timeoutMs > 15000)
        return 0xE008;
    ValidateSerializerProtocol(*params);
    LARGE_INTEGER entered{}, clockFrequency{};
    QueryPerformanceCounter(&entered);
    QueryPerformanceFrequency(&clockFrequency);
    params->timeline.frequency = clockFrequency.QuadPart;
    params->timeline.ticks[0] = entered.QuadPart;
    if (params->captureMode) ValidateCaptureContextBinding(*params);
    auto owner = reinterpret_cast<void*>(params->dataModelOwner);
    if (!AddOwnerReference(owner)) throw std::runtime_error("DataModel owner expired");
    // Hold through submission/wait, not in the DataModel's own queue.
    auto modelHold = std::shared_ptr<void>(owner, ReleaseOwnerReference);
    auto task = std::make_shared<SerializerTask>();
    task->result = *params;
    if (params->selectedRoots) {
        if (params->captureMode != 1) throw std::runtime_error("capture-root-path detector: invalid mode");
        const auto input = reinterpret_cast<const CaptureRoots*>(params->selectedRoots);
        if (!input->count || input->count > 256 || input->reserved)
            throw std::runtime_error("capture-root-path detector: invalid request header");
        task->selected = std::make_unique<CaptureRoots>();
        std::memcpy(task->selected.get(), input, 8 + input->count * sizeof(CaptureRootRequest));
        task->result.selectedRoots = reinterpret_cast<std::uint64_t>(task->selected.get());
    }
    task->result.status = 1;
    task->result.deadlineTick = GetTickCount64() + params->timeoutMs;
    if (!task->completed) throw std::runtime_error("Cannot create native snapshot completion event");
    LARGE_INTEGER queued{}, frequency{};
    QueryPerformanceCounter(&queued);
    QueryPerformanceFrequency(&frequency);
    task->result.timeline.ticks[1] = queued.QuadPart;
    std::function<void()> work{[task, queued, frequency]() {
        LARGE_INTEGER started{};
        QueryPerformanceCounter(&started);
        task->result.timeline.ticks[2] = started.QuadPart;
        task->result.queueMicros = ElapsedMicros(queued, started, frequency);
        if (!RemainingMilliseconds(task->result.deadlineTick))
        {
            task->result.status = 0xE009;
            SetError(&task->result, "Native snapshot expired before Studio could run it");
        }
        else RunSerializer(&task->result, &task->cancelled);
        SetEvent(task->completed);
    }};
    auto submit = SubmitDataModelTask(params->submitTask);
    if (!submit(reinterpret_cast<void*>(params->taskContext), &work, 1))
        throw std::runtime_error("Studio rejected the native snapshot task");
    const auto remaining = RemainingMilliseconds(task->result.deadlineTick);
    if (!remaining || WaitForSingleObject(task->completed, remaining) != WAIT_OBJECT_0)
    {
        task->cancelled.store(true, std::memory_order_release);
        throw std::runtime_error("Native snapshot exceeded its response deadline");
    }
    const auto selectedInput = params->selectedRoots;
    *params = task->result;
    params->selectedRoots = selectedInput;
    LARGE_INTEGER completed{};
    QueryPerformanceCounter(&completed);
    params->timeline.ticks[9] = completed.QuadPart;
    task->delivered = params->status == 4;
    return task->delivered ? 0 : params->status;
}

static DWORD SerializerBoundary(ReniumSerializerParams* params)
{
    try { return QueueSerializer(params); }
    catch (const std::exception& error)
    {
        params->status = 0xE00A;
        SetError(params, error.what());
        return params->status;
    }
    catch (...)
    {
        params->status = 0xE00B;
        SetError(params, "Unknown native snapshot queue failure");
        return params->status;
    }
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumRun(ReniumSerializerParams* params)
{
    if (!params) return 0xE000;
    __try { return SerializerBoundary(params); }
    __except (RecordException(params, GetExceptionInformation())) { return params->status; }
}

static DWORD PublishCaptureResponse(ReniumSerializerParams* params, DWORD result)
{
    const auto response = MakeCaptureResponse(*params, result);
    const auto responseSize = CaptureResponseSize(*params);
    // Also publish errors, but never recreate the host's cancelled transport.
    const auto file = CreateFileW(params->outputPath, GENERIC_WRITE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (file == INVALID_HANDLE_VALUE) return 0xE00C;
    DWORD written = 0;
    BOOL ok = FALSE;
    __try { ok = WriteFile(file, &response, responseSize, &written, nullptr); }
    __finally { CloseHandle(file); }
    return ok && written == responseSize ? result : 0xE00D;
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumCaptureRun(ReniumSerializerParams* params)
{
    if (!params) return 0xE000;
    DWORD result = 0xE001;
    __try
    {
        __try
        {
            // Read only the legacy prefix until the request version is known.
            if (params->protocolVersion != ReniumSerializerVersion)
            {
                params->status = 0xE00A;
                SetError(params, "Incompatible native serializer protocol; use the matching Renium helper");
                result = params->status;
            }
            else if (params->captureMode == 1)
                result = PublishCaptureResponse(params, ReniumRun(params));
        }
        __except (RecordException(params, GetExceptionInformation())) { result = params->status; }
    }
    __finally
    {
        // QueueSerializer copied the request before submitting; queued work
        // never borrows this input, even when its response deadline expires.
        VirtualFree(params, 0, MEM_RELEASE);
    }
    return result;
}

#include "renium_studio_observation.h"

struct PackageModifiedStateTask
{
    volatile LONG references;
    HANDLE completed;
    void* target;
    void* owner;
    SetPackageModifiedState setter;
    std::uint32_t value;
    std::uint64_t deadlineTick;
    std::uint32_t status;
    std::uint32_t exceptionCode;
    char error[256];
};

static void ReleasePackageModifiedStateTask(PackageModifiedStateTask* task)
{
    if (InterlockedDecrement(&task->references) == 0)
    {
        CloseHandle(task->completed);
        delete task;
    }
}

static int RecordPackageModifiedStateException(
    PackageModifiedStateTask* task,
    EXCEPTION_POINTERS* exception)
{
    task->exceptionCode = exception->ExceptionRecord->ExceptionCode;
    task->status = 0xE30B;
    sprintf_s(
        task->error,
        "PackageLink.ModifiedState raised exception 0x%08X at %p",
        static_cast<unsigned>(task->exceptionCode),
        exception->ExceptionRecord->ExceptionAddress);
    return EXCEPTION_EXECUTE_HANDLER;
}

static void SetPackageModifiedStateCaught(PackageModifiedStateTask* task)
{
    if (!RemainingMilliseconds(task->deadlineTick))
    {
        task->status = 0xE30F;
        strncpy_s(task->error, "package DataModel write task timed out", _TRUNCATE);
        return;
    }
    __try
    {
        task->setter(task->target, task->value);
        task->status = 4;
    }
    __except (RecordPackageModifiedStateException(task, GetExceptionInformation()))
    {
    }
}

static void RunPackageModifiedStateTask(PackageActionParams* params)
{
    if (!AddOwnerReference(reinterpret_cast<void*>(params->owner)))
    {
        params->status = 0xE30A;
        SetPackageActionError(params, "package root owner expired");
        return;
    }
    auto task = new (std::nothrow) PackageModifiedStateTask{};
    if (!task)
    {
        ReleaseOwnerReference(reinterpret_cast<void*>(params->owner));
        params->status = 0xE30C;
        SetPackageActionError(params, "could not allocate package write task");
        return;
    }
    task->references = 2;
    task->completed = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    task->target = reinterpret_cast<void*>(params->target);
    task->owner = reinterpret_cast<void*>(params->owner);
    task->setter = reinterpret_cast<SetPackageModifiedState>(
        params->moduleBase + params->operationRva);
    task->value = static_cast<std::uint32_t>(params->value);
    task->deadlineTick = params->deadlineTick;
    task->status = 2;
    if (!task->completed)
    {
        params->exceptionCode = GetLastError();
        params->status = 0xE30D;
        SetPackageActionError(params, "could not create package write completion event");
        ReleaseOwnerReference(task->owner);
        task->references = 1;
        ReleasePackageModifiedStateTask(task);
        return;
    }

    bool submitted = false;
    try {
        std::function<void()> writeTask{[task]() {
            SetPackageModifiedStateCaught(task);
            ReleaseOwnerReference(task->owner);
            SetEvent(task->completed);
            ReleasePackageModifiedStateTask(task);
        }};
        auto submit = SubmitDataModelTask(
            params->moduleBase + params->submitTaskRva);
        submitted = submit(reinterpret_cast<void*>(params->taskContext), &writeTask, 1);
    } catch (...) {
        ReleaseOwnerReference(task->owner);
        ReleasePackageModifiedStateTask(task);
        ReleasePackageModifiedStateTask(task);
        throw;
    }
    if (!submitted)
    {
        params->status = 0xE30E;
        SetPackageActionError(params, "Studio rejected the package DataModel write task");
        ReleaseOwnerReference(task->owner);
        ReleasePackageModifiedStateTask(task);
        ReleasePackageModifiedStateTask(task);
        return;
    }

    const auto remaining = RemainingMilliseconds(task->deadlineTick);
    const auto waited = remaining
        ? WaitForSingleObject(task->completed, remaining < 4000 ? remaining : 4000)
        : WAIT_TIMEOUT;
    if (waited == WAIT_OBJECT_0)
    {
        params->status = task->status;
        params->exceptionCode = task->exceptionCode;
        strncpy_s(params->error, task->error, _TRUNCATE);
        params->result[0] = task->status == 4 ? 1 : 0;
        params->resultValid = task->status == 4 ? 1 : 0;
    }
    else
    {
        params->status = 0xE30F;
        params->exceptionCode = waited;
        SetPackageActionError(params, "package DataModel write task timed out");
    }
    ReleasePackageModifiedStateTask(task);
}

struct PackageOperationCompletion
{
    HANDLE completed = nullptr;
    std::mutex mutex;
    bool succeeded = false;
    std::string error;

    ~PackageOperationCompletion()
    {
        if (completed)
            CloseHandle(completed);
    }
};

struct PackageOperationTask
{
    volatile LONG references = 2;
    HANDLE dispatched = nullptr;
    SharedInstance root{};
    void* service = nullptr;
    std::uintptr_t operation = 0;
    std::int64_t version = 0;
    std::uint32_t mode = 0;
    std::uint64_t deadlineTick = 0;
    std::uint32_t status = 2;
    std::uint32_t exceptionCode = 0;
    char error[256]{};
    std::shared_ptr<PackageOperationCompletion> completion;
};

static void ReleasePackageOperationTask(PackageOperationTask* task)
{
    if (InterlockedDecrement(&task->references) == 0)
    {
        if (task->dispatched)
            CloseHandle(task->dispatched);
        delete task;
    }
}

static void CallPackageOperation(PackageOperationTask* task)
{
    if (!RemainingMilliseconds(task->deadlineTick))
    {
        task->status = 0xE30F;
        strncpy_s(task->error, "package operation task timed out", _TRUNCATE);
        return;
    }
    const auto completion = task->completion;
    std::function<void(std::string)> failed{[completion](std::string message) {
        {
            std::lock_guard lock(completion->mutex);
            completion->error = std::move(message);
        }
        SetEvent(completion->completed);
    }};
    if (task->mode == 7)
    {
        std::function<void()> succeeded{[completion]() {
            {
                std::lock_guard lock(completion->mutex);
                completion->succeeded = true;
            }
            SetEvent(completion->completed);
        }};
        reinterpret_cast<PublishPackage>(task->operation)(
            task->service,
            &task->root,
            false,
            &succeeded,
            &failed);
    }
    else
    {
        std::function<void(std::shared_ptr<void>)> succeeded{
            [completion](std::shared_ptr<void>) {
                {
                    std::lock_guard lock(completion->mutex);
                    completion->succeeded = true;
                }
                SetEvent(completion->completed);
            }};
        reinterpret_cast<SetPackageVersion>(task->operation)(
            task->service,
            reinterpret_cast<const std::shared_ptr<void>*>(&task->root),
            task->version,
            &succeeded,
            &failed);
    }
    task->status = 4;
}

static void CallPackageOperationCppCaught(PackageOperationTask* task)
{
    try
    {
        CallPackageOperation(task);
    }
    catch (const std::exception& exception)
    {
        task->status = 0xE30B;
        strncpy_s(task->error, exception.what(), _TRUNCATE);
    }
    catch (...)
    {
        task->status = 0xE30B;
        strncpy_s(task->error, "Studio package operation raised an unknown exception", _TRUNCATE);
    }
}

static int RecordPackageOperationException(
    PackageOperationTask* task,
    EXCEPTION_POINTERS* exception)
{
    task->exceptionCode = exception->ExceptionRecord->ExceptionCode;
    task->status = 0xE30B;
    sprintf_s(
        task->error,
        "Studio package operation raised exception 0x%08X at %p",
        static_cast<unsigned>(task->exceptionCode),
        exception->ExceptionRecord->ExceptionAddress);
    return EXCEPTION_EXECUTE_HANDLER;
}

static void CallPackageOperationCaught(PackageOperationTask* task)
{
    __try
    {
        CallPackageOperationCppCaught(task);
    }
    __except (RecordPackageOperationException(task, GetExceptionInformation()))
    {
    }
}

static void RunPackageOperationTask(PackageActionParams* params)
{
    std::shared_ptr<PackageOperationCompletion> completion;
    try
    {
        completion = std::make_shared<PackageOperationCompletion>();
    }
    catch (...)
    {
        params->status = 0xE30C;
        SetPackageActionError(params, "could not allocate package operation completion");
        return;
    }
    completion->completed = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!completion->completed)
    {
        params->exceptionCode = GetLastError();
        params->status = 0xE30D;
        SetPackageActionError(params, "could not create package operation completion event");
        return;
    }
    if (!AddOwnerReference(reinterpret_cast<void*>(params->owner)))
    {
        params->status = 0xE30A;
        SetPackageActionError(params, "package root owner expired");
        return;
    }
    auto task = new (std::nothrow) PackageOperationTask{};
    if (!task)
    {
        ReleaseOwnerReference(reinterpret_cast<void*>(params->owner));
        params->status = 0xE30C;
        SetPackageActionError(params, "could not allocate package operation task");
        return;
    }
    task->dispatched = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    task->root = {
        reinterpret_cast<void*>(params->target),
        reinterpret_cast<void*>(params->owner)};
    task->service = reinterpret_cast<void*>(params->value);
    task->operation = params->moduleBase + params->operationRva;
    task->version = static_cast<std::int64_t>(params->reservedRva);
    task->mode = params->mode;
    task->deadlineTick = params->deadlineTick;
    task->completion = completion;
    if (!task->dispatched)
    {
        params->exceptionCode = GetLastError();
        params->status = 0xE30D;
        SetPackageActionError(params, "could not create package operation task event");
        ReleaseOwnerReference(task->root.owner);
        task->references = 1;
        ReleasePackageOperationTask(task);
        return;
    }

    bool submitted = false;
    try {
        std::function<void()> operationTask{[task]() {
            CallPackageOperationCaught(task);
            ReleaseOwnerReference(task->root.owner);
            SetEvent(task->dispatched);
            ReleasePackageOperationTask(task);
        }};
        auto submit = SubmitDataModelTask(
            params->moduleBase + params->submitTaskRva);
        submitted = submit(reinterpret_cast<void*>(params->taskContext), &operationTask, 1);
    } catch (...) {
        ReleaseOwnerReference(task->root.owner);
        ReleasePackageOperationTask(task);
        ReleasePackageOperationTask(task);
        throw;
    }
    if (!submitted)
    {
        params->status = 0xE30E;
        SetPackageActionError(params, "Studio rejected the package operation task");
        ReleaseOwnerReference(task->root.owner);
        ReleasePackageOperationTask(task);
        ReleasePackageOperationTask(task);
        return;
    }

    auto remaining = RemainingMilliseconds(task->deadlineTick);
    const auto dispatched = remaining
        ? WaitForSingleObject(task->dispatched, remaining)
        : WAIT_TIMEOUT;
    if (dispatched != WAIT_OBJECT_0)
    {
        params->status = 0xE30F;
        params->exceptionCode = dispatched;
        SetPackageActionError(params, "Studio package operation task timed out");
        ReleasePackageOperationTask(task);
        return;
    }
    params->status = task->status;
    params->exceptionCode = task->exceptionCode;
    strncpy_s(params->error, task->error, _TRUNCATE);
    ReleasePackageOperationTask(task);
    if (params->status != 4)
        return;

    remaining = RemainingMilliseconds(params->deadlineTick);
    const auto completed = remaining
        ? WaitForSingleObject(completion->completed, remaining)
        : WAIT_TIMEOUT;
    if (completed != WAIT_OBJECT_0)
    {
        params->status = 0xE30F;
        params->exceptionCode = completed;
        SetPackageActionError(params, "Package operation did not finish before the deadline");
        return;
    }
    std::lock_guard completionLock(completion->mutex);
    if (!completion->succeeded)
    {
        params->status = 0xE310;
        SetPackageActionError(
            params,
            completion->error.empty()
                ? "Studio rejected the package operation"
                : completion->error.c_str());
        return;
    }
    params->result[0] = 1;
    params->resultValid = 1;
}

static DWORD RunPackageAction(
    PackageActionParams* params)
{
    if (!params)
        return 0xE301;
    if ((params->mode != 6 && params->mode != 7 && params->mode != 8) ||
        !params->taskContext || !params->target || !params->owner ||
        !params->moduleBase || !params->timeoutMs || !params->operationRva ||
        !params->submitTaskRva ||
        ((params->mode == 7 || params->mode == 8) && !params->value) ||
        (params->mode == 8 && !params->reservedRva))
    {
        params->status = 0xE301;
        SetPackageActionError(params, "invalid package action parameters");
        return params->status;
    }
    params->status = 1;
    params->exceptionCode = 0;
    params->window = 0;
    params->action = 0;
    params->enabled = 0;
    params->uiThreadId = 0;
    params->found = 0;
    params->error[0] = '\0';
    params->resultValid = 0;
    params->deadlineTick = GetTickCount64() + params->timeoutMs;
    params->actionDeadlineTick = 0;
    if (params->mode == 6)
        RunPackageModifiedStateTask(params);
    else
        RunPackageOperationTask(params);
    return params->status == 4 ? 0 : params->status;
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumPackageAction(PackageActionParams* params)
{
    try { return RunPackageAction(params); }
    catch (const std::exception& error) {
        if (params) { params->status = 0xE311; SetPackageActionError(params, error.what()); }
        return 0xE311;
    }
    catch (...) {
        if (params) { params->status = 0xE312; SetPackageActionError(params, "Unknown native package submission failure"); }
        return 0xE312;
    }
}

// C++ ABI boundary only: the host resolves/validates reflection descriptors and
// owns authorization. The engine supplies the string conversion and runs it on
// the selected DataModel's queue, never on this remote entry thread.
struct PropertyReadParams
{
    std::uint64_t taskContext;
    std::uint64_t submitTask;
    std::uint64_t target;
    std::uint64_t owner;
    std::uint64_t dataModelOwner;
    std::uint64_t descriptor;
    std::uint64_t getter;
    std::uint64_t classDescriptor;
    std::uint64_t descriptorVtable;
    std::uint64_t classOffset;
    std::uint32_t timeoutMs;
    std::uint32_t status;
    std::uint32_t outputSize;
    std::uint32_t exceptionCode;
    char output[65536];
    char error[256];
    std::uint64_t identityBinding;
    std::uint64_t identityGetter;
    std::uint64_t setter;
    std::uint32_t operation; // 0 identity only, 1 read, 2 write/read-back
    std::uint32_t inputSize;
    unsigned char identity[16];
    unsigned char expectedIdentity[16];
    char input[65536];
    std::uint64_t parentOffset;
    std::uint32_t ancestorCount;
    std::uint32_t reserved;
    std::uint64_t ancestors[65]; // target first; selected DataModel last
    std::uint64_t selfOffset;
    std::uint64_t extraInput;
    std::uint64_t extraInputSize;
};
static_assert(sizeof(PropertyReadParams) == 132048);
static_assert(offsetof(PropertyReadParams, reserved) == 131500);

#include "renium_studio_functions.h"
#include "renium_main_thread_release.h"
#include "renium_property_many.h"

struct PropertyReadTask
{
    PropertyReadParams result{};
    std::string extraInput;
    std::string output;
    std::shared_ptr<renium_functions::Completion> function;
    std::unique_ptr<renium_functions::MainThreadRelease> retirement;
    std::atomic<unsigned> execution{0}; // queued, executing, cancelled before execution
    std::weak_ptr<void> modelPin; // No strong cycle through a pending DataModel task.
    const char* stage = "preflight";
    std::uintptr_t entry = 0;
    HANDLE completed = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    std::uint64_t deadline = 0;
    ~PropertyReadTask() { if (completed) CloseHandle(completed); }
};

// MSVC puts a member's hidden nontrivial return buffer after `this`.
// The descriptor constructs the returned std::string in that buffer.
static std::string PropertyText(std::uint64_t getter, std::uint64_t descriptor, std::uint64_t target)
{
    alignas(std::string) unsigned char storage[sizeof(std::string)];
    reinterpret_cast<void*(__fastcall*)(void*, void*, void*)>(getter)(
        reinterpret_cast<void*>(descriptor), storage, reinterpret_cast<void*>(target));
    const std::unique_ptr<std::string, void(*)(std::string*)> value(
        reinterpret_cast<std::string*>(storage), [](std::string* text) { text->~basic_string(); });
    return *value;
}

static bool SetPropertyText(std::uint64_t setter, std::uint64_t descriptor, std::uint64_t target, const std::string& text)
{
    return reinterpret_cast<bool(__fastcall*)(void*, void*, const std::string*)>(setter)(
        reinterpret_cast<void*>(descriptor), reinterpret_cast<void*>(target), &text);
}

struct PropertyManyEngine
{
    PropertyReadTask* task;
    std::uint64_t model, classOffset, selfOffset, parentOffset;
    std::chrono::steady_clock::time_point Now() const { return std::chrono::steady_clock::now(); }
    std::uint64_t Word(std::uint64_t address) const { return *reinterpret_cast<std::uint64_t*>(address); }
    renium_property_many::Object Read(std::uint64_t instance) const {
        return {Word(instance + classOffset), Word(instance + selfOffset), Word(instance + selfOffset + 8), Word(instance + parentOffset)};
    }
    void Check(const renium_property_many::Binding& binding) const {
        if (Word(binding.descriptor) != binding.table) throw std::runtime_error("property descriptor was replaced");
    }
    std::shared_ptr<void> Retain(std::uint64_t owner) const {
        const auto held = reinterpret_cast<void*>(owner);
        return AddOwnerReference(held) ? std::shared_ptr<void>(held, ReleaseOwnerReference) : nullptr;
    }
    std::string Get(const renium_property_many::Binding& binding, std::uint64_t target) const {
        task->stage = "getter"; task->entry = binding.getter;
        return PropertyText(binding.getter, binding.descriptor, target);
    }
    bool Set(const renium_property_many::Binding& binding, std::uint64_t target, const std::string& text) const {
        task->stage = "setter"; task->entry = binding.setter;
        return SetPropertyText(binding.setter, binding.descriptor, target, text);
    }
    std::shared_ptr<std::vector<renium_property_many::Held>> SetsBack(const std::string& recording) const {
        auto fields = std::make_shared<std::vector<renium_property_many::Held>>();
        renium_history::KeepUndo(model, recording, [fields] {
            renium_property_many::SetBack(*fields, PropertyText, SetPropertyText);
        });
        return fields;
    }
};

static void ReadPropertyCore(PropertyReadTask* task)
{
    auto& p = task->result;
    task->stage = "preflight";
    task->entry = 0;
    auto parentPin = task->modelPin.lock();
    if (task->retirement && !parentPin) {
        p.status = renium_functions::TimeoutCode;
        strncpy_s(p.error, "Function request retired before Studio could run it", _TRUNCATE);
        return;
    }
    if (!RemainingMilliseconds(task->deadline))
    {
        p.status = p.operation == 9 ? renium_functions::TimeoutCode : 0xE40F;
        strncpy_s(p.error, "property read expired before Studio could run it", _TRUNCATE);
        return;
    }
    if (*reinterpret_cast<std::uint64_t*>(p.target + p.classOffset) != p.classDescriptor ||
        *reinterpret_cast<std::uint64_t*>(p.descriptor) != p.descriptorVtable)
    {
        p.status = 0xE402;
        strncpy_s(p.error, "property identity changed before execution", _TRUNCATE);
        return;
    }
    try
    {
        for (std::uint32_t i = 0; i + 1 < p.ancestorCount; ++i)
            if (*reinterpret_cast<std::uint64_t*>(p.ancestors[i] + p.parentOffset) != p.ancestors[i + 1])
                throw std::runtime_error("property target hierarchy changed before execution");
        if (*reinterpret_cast<std::uint64_t*>(p.target + p.selfOffset) != p.target ||
            *reinterpret_cast<std::uint64_t*>(p.target + p.selfOffset + 8) != p.owner)
            throw std::runtime_error("property target ownership changed before execution");
        // Only pin the target after validating it under the DataModel lock.
        // The raw pointer from an earlier lookup may already have been deleted.
        auto owner = reinterpret_cast<void*>(p.owner);
        std::shared_ptr<void> targetHold;
        if (task->retirement) targetHold = task->retirement->Hold(owner, AddOwnerReference, ReleaseOwnerReference, parentPin);
        else if (AddOwnerReference(owner)) targetHold = std::shared_ptr<void>(owner, ReleaseOwnerReference);
        if (!targetHold) throw std::runtime_error("property target was destroyed before execution");
        using IdentityGetter = void*(__fastcall*)(void*, void*, void*);
        task->stage = "identity";
        task->entry = p.identityGetter;
        reinterpret_cast<IdentityGetter>(p.identityGetter)(
            reinterpret_cast<void*>(p.identityBinding), p.identity,
            reinterpret_cast<void*>(p.target));
        task->stage = "operation";
        task->entry = 0;
        if (!p.operation || p.operation == 10)
        {
            p.status = 4;
            return;
        }
        if (p.operation == 11) {
            PropertyManyEngine engine{task, p.ancestors[p.ancestorCount - 1], p.classOffset, p.selfOffset, p.parentOffset};
            renium_history::SuppressionGuard suppressHistory(renium_history::HistoryForModel(engine.model));
            task->output = renium_property_many::Run(engine, task->extraInput);
            p.status = 4;
            return;
        }
        // Operation 3 captures the first identity and read together. It cannot
        // write; subsequent ordinary reads/writes still require that identity.
        if (p.operation != 3 && memcmp(p.identity, p.expectedIdentity, sizeof(p.identity)))
            throw std::runtime_error("property target was replaced; request access again");
        if (p.operation == 9) {
            renium_functions::Input input{};
            if (p.inputSize >= sizeof(input)) std::memcpy(&input, p.input, sizeof(input));
            task->stage = "function-adapter";
            task->entry = input.function;
            task->function = renium_functions::Begin(reinterpret_cast<void*>(p.target), targetHold,
                p.input, p.inputSize, [](std::uintptr_t address, void* output, std::size_t size) {
                    SIZE_T copied = 0;
                    return ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<const void*>(address), output, size, &copied) && copied == size;
                }, std::move(task->extraInput));
            p.status = 4;
            return;
        }
        if (p.operation == 6)
        {
            renium_history::Binding binding{};
            if (p.inputSize) {
                if (p.inputSize <= sizeof(binding)) throw std::runtime_error("Missing history registration token");
                std::memcpy(&binding, p.input, sizeof(binding));
                renium_history::Register(binding, reinterpret_cast<void*>(p.target), p.ancestors[p.ancestorCount - 1],
                    reinterpret_cast<void*>(p.dataModelOwner),
                    std::string(p.input + sizeof(binding), p.inputSize - sizeof(binding)),
                    [](std::uintptr_t address, void* output, std::size_t size) {
                        SIZE_T copied = 0;
                        return ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<const void*>(address), output, size, &copied) && copied == size;
                    });
            }
            binding = renium_history::GetBinding();
            std::memcpy(p.output, &binding, sizeof(binding));
            p.outputSize = sizeof(binding);
            p.status = 4;
            return;
        }
        if (p.operation == 8)
        {
            if (p.inputSize) {
                if (p.inputSize != sizeof(renium_terrain_observation::Request)) throw std::runtime_error("Invalid Terrain notification request");
                renium_terrain_observation::Request request{};
                std::memcpy(&request, p.input, sizeof(request));
                renium_terrain_observation::Install(reinterpret_cast<void*>(p.target), reinterpret_cast<void*>(p.owner), request,
                    p.classOffset, p.selfOffset, p.parentOffset, p.ancestors[p.ancestorCount - 1],
                    [](std::uintptr_t address, void* output, std::size_t size) {
                        SIZE_T copied = 0;
                        return ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<const void*>(address), output, size, &copied) && copied == size;
                    }, AddOwnerReference, ReleaseOwnerReference);
            }
            const auto binding = renium_terrain_observation::GetBinding(reinterpret_cast<void*>(p.target));
            std::memcpy(p.output, &binding, sizeof(binding));
            p.outputSize = sizeof(binding);
            p.status = 4;
            return;
        }
        if (p.operation == 7)
        {
            const auto changed = renium_terrain::Apply(reinterpret_cast<void*>(p.target), targetHold,
                p.ancestors[p.ancestorCount - 1], task->extraInput,
                [](std::uintptr_t address, void* output, std::size_t size) {
                    SIZE_T copied = 0;
                    return ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<const void*>(address), output, size, &copied) && copied == size;
                });
            p.output[0] = changed.changed ? 1 : 0;
            std::memcpy(p.output + 1, changed.fingerprint.data(), changed.fingerprint.size());
            p.outputSize = 65; p.status = 4;
            return;
        }
        if (p.operation == 2)
        {
            task->stage = "setter";
            task->entry = p.setter;
            renium_history::SuppressionGuard suppressHistory(
                renium_history::HistoryForModel(p.ancestors[p.ancestorCount - 1]));
            if (!SetPropertyText(p.setter, p.descriptor, p.target, std::string(p.input, p.inputSize)))
                throw std::runtime_error("Studio rejected this property's text value");
        }
        task->stage = "getter";
        task->entry = p.getter;
        const auto value = PropertyText(p.getter, p.descriptor, p.target);
        if (value.size() > sizeof(p.output))
        {
            p.status = 0xE403;
            strncpy_s(p.error, "property value exceeds the 64 KiB response limit", _TRUNCATE);
        }
        else
        {
            p.outputSize = static_cast<std::uint32_t>(value.size());
            memcpy(p.output, value.data(), value.size());
            p.status = 4;
        }
    }
    catch (const renium_functions::Failure& error)
    {
        p.status = error.code;
        p.exceptionCode = error.sent;
        strncpy_s(p.error, error.what(), _TRUNCATE);
    }
    catch (const renium_functions::PackageFlagRefused& error)
    {
        p.status = 0xE411;
        strncpy_s(p.error, error.what(), _TRUNCATE);
    }
    catch (const renium_functions::StaleDataModel& error)
    {
        p.status = 0xE410;
        strncpy_s(p.error, error.what(), _TRUNCATE);
    }
    catch (const std::exception& error)
    {
        p.status = 0xE404;
        strncpy_s(p.error, error.what(), _TRUNCATE);
    }
}

// Only the MSVC/Windows ABI is inspected here, never a Studio exception class.
// Metadata must remain inside the throwing image; payloads may be on the heap.
static bool ExceptionRange(std::uintptr_t address, std::size_t size, std::uintptr_t image = 0)
{
    if (!address || size > UINTPTR_MAX - address) return false;
    const auto end = address + size;
    while (address < end) {
        MEMORY_BASIC_INFORMATION region{};
        if (!VirtualQuery(reinterpret_cast<const void*>(address), &region, sizeof(region)) ||
            region.State != MEM_COMMIT || (region.Protect & PAGE_GUARD) ||
            !(region.Protect & (PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY |
                PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)) ||
            (image && (region.Type != MEM_IMAGE || reinterpret_cast<std::uintptr_t>(region.AllocationBase) != image)))
            return false;
        const auto base = reinterpret_cast<std::uintptr_t>(region.BaseAddress);
        if (region.RegionSize > UINTPTR_MAX - base || base + region.RegionSize <= address) return false;
        address = (std::min)(end, base + region.RegionSize);
    }
    return true;
}

static bool ReadExceptionMemory(std::uintptr_t address, void* output, std::size_t size, std::uintptr_t image = 0)
{
    SIZE_T copied = 0;
    return ExceptionRange(address, size, image) &&
        ReadProcessMemory(GetCurrentProcess(), reinterpret_cast<const void*>(address), output, size, &copied) && copied == size;
}

template<class T>
static bool ReadExceptionRva(std::uintptr_t image, int rva, T& output)
{
    return rva > 0 && static_cast<unsigned>(rva) <= UINTPTR_MAX - image &&
        ReadExceptionMemory(image + rva, &output, sizeof(output), image);
}

static bool ReadExceptionText(std::uintptr_t address, char (&output)[256], std::uintptr_t image = 0)
{
    if (address > UINTPTR_MAX - sizeof(output)) return false;
    for (std::size_t i = 0; i < sizeof(output) - 1; ++i) {
        if (!ReadExceptionMemory(address + i, output + i, 1, image)) return false;
        if (!output[i]) return true;
    }
    output[sizeof(output) - 1] = 0;
    return !image; // Messages may truncate; a type name must match in full.
}

static bool ReadStringException(std::uintptr_t object, char (&output)[256])
{
    // A matching runtime type and size are required by the caller. Use the
    // toolchain's string accessors, not a copied private string layout. SEH also
    // covers a page becoming unreadable between validation and these accesses.
    __try {
        if (!ExceptionRange(object, sizeof(std::string))) return false;
        const auto value = reinterpret_cast<const std::string*>(object);
        if (value->size() > value->capacity()) return false;
        const auto size = (std::min)(value->size(), sizeof(output) - 1);
        if (!ReadExceptionMemory(reinterpret_cast<std::uintptr_t>(value->data()), output, size)) return false;
        output[size] = 0;
        return true;
    }
    __except (EXCEPTION_EXECUTE_HANDLER) { return false; }
}

static bool ReadCppException(const EXCEPTION_RECORD* record, char (&output)[256])
{
#if _EH_RELATIVE_TYPEINFO
    EHExceptionRecord exception{};
    if (!ReadExceptionMemory(reinterpret_cast<std::uintptr_t>(record), &exception, sizeof(exception)) ||
        !PER_IS_MSVC_EH(&exception)) return false;
    const auto image = reinterpret_cast<std::uintptr_t>(exception.params.pThrowImageBase);
    std::remove_const_t<ThrowInfo> info{};
    if (!image || !ReadExceptionMemory(reinterpret_cast<std::uintptr_t>(exception.params.pThrowInfo),
        &info, sizeof(info), image) || info.pForwardCompat) return false;
    std::remove_const_t<CatchableTypeArray> types;
    if (!ReadExceptionRva(image, info.pCatchableTypeArray, types) || types.nCatchableTypes <= 0) return false;
    // Only the first entry (the actual thrown type) is needed, not base casts.
    const auto array = image + info.pCatchableTypeArray;
    constexpr auto first = offsetof(CatchableTypeArray, arrayOfCatchableTypes);
    int typeRva = 0;
    if (array > UINTPTR_MAX - first || !ReadExceptionMemory(array + first, &typeRva, sizeof(typeRva), image)) return false;
    std::remove_const_t<CatchableType> type{};
    TypeDescriptor descriptor;
    if (!ReadExceptionRva(image, typeRva, type) || !ReadExceptionRva(image, type.pType, descriptor)) return false;
    const auto name = image + type.pType;
    constexpr auto nameOffset = offsetof(TypeDescriptor, name);
    char typeName[256]{};
    if (name > UINTPTR_MAX - nameOffset || !ReadExceptionText(name + nameOffset, typeName, image) || !typeName[0]) return false;
    const auto object = reinterpret_cast<std::uintptr_t>(exception.params.pExceptionObject);
    const bool direct = !type.thisDisplacement.mdisp && type.thisDisplacement.pdisp == -1 && !type.thisDisplacement.vdisp;
    if (!std::strcmp(typeName, typeid(const char*).raw_name()) || !std::strcmp(typeName, typeid(char*).raw_name())) {
        std::uintptr_t text = 0;
        return direct && type.sizeOrOffset == sizeof(char*) && ReadExceptionMemory(object, &text, sizeof(text)) &&
            ReadExceptionText(text, output);
    }
    if (!std::strcmp(typeName, typeid(std::string).raw_name()))
        return direct && type.sizeOrOffset == sizeof(std::string) && ReadStringException(object, output);
    _snprintf_s(output, _TRUNCATE, "C++ exception type %s", typeName);
    return true;
#else
    return false;
#endif
}

static void PropertyAddress(std::uintptr_t address, char (&text)[80])
{
    HMODULE module = nullptr;
    char path[MAX_PATH]{};
    if (address && GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<const char*>(address), &module) && GetModuleFileNameA(module, path, sizeof(path))) {
        path[sizeof(path) - 1] = 0;
        const auto name = std::strrchr(path, '\\');
        _snprintf_s(text, _TRUNCATE, "%.48s+0x%llX", name ? name + 1 : path,
            static_cast<unsigned long long>(address - reinterpret_cast<std::uintptr_t>(module)));
    } else _snprintf_s(text, _TRUNCATE, "unmapped@0x%llX", static_cast<unsigned long long>(address));
}

static int PropertyExceptionFilter(EXCEPTION_POINTERS* exception, PropertyReadParams* result,
    const char* stage = "preflight", std::uintptr_t entry = 0)
{
    result->status = 0xE405;
    result->exceptionCode = exception->ExceptionRecord->ExceptionCode;
    strncpy_s(result->error, "Studio raised an exception while reading the property", _TRUNCATE);
    char message[256]{};
    if (result->exceptionCode == EH_EXCEPTION_NUMBER && ReadCppException(exception->ExceptionRecord, message))
        strncpy_s(result->error, message, _TRUNCATE);
    else if (result->exceptionCode != EH_EXCEPTION_NUMBER) {
        char fault[80]{}, called[80]{};
        PropertyAddress(reinterpret_cast<std::uintptr_t>(exception->ExceptionRecord->ExceptionAddress), fault);
        PropertyAddress(entry, called);
        _snprintf_s(result->error, _TRUNCATE,
            "Studio raised an exception while reading the property; fault=%s; stage=%s; entry=%s", fault, stage, called);
    }
    return EXCEPTION_EXECUTE_HANDLER;
}

static void ReadPropertyCaught(PropertyReadTask* task)
{
    __try { ReadPropertyCore(task); }
    __except (PropertyExceptionFilter(GetExceptionInformation(), &task->result, task->stage, task->entry)) {}
}

static bool ValidPropertyRead(PropertyReadParams* params, bool& flag)
{
    if (!params) return false;
    constexpr auto limit = 30000u;
    if (!params->timeoutMs || params->timeoutMs > limit) {
        sprintf_s(params->error, "Operation %u timeout %u ms is outside 1..%u ms",
            params->operation, params->timeoutMs, limit);
        return false;
    }
    const auto reject = [params](const char* reason) {
        strncpy_s(params->error, reason, _TRUNCATE);
        return false;
    };
    renium_functions::Input function{};
    if (params->operation == 9 && params->inputSize >= sizeof(function))
        std::memcpy(&function, params->input, sizeof(function));
    flag = params->operation == 10 || (function.mode == 4
        && function.firstSize == sizeof("RemovePackageModificationPopupDialog") - 1
        && params->inputSize >= sizeof(function) + function.firstSize
        && !std::memcmp(params->input + sizeof(function), "RemovePackageModificationPopupDialog", function.firstSize));
    // A post is a call on the DataModel itself and carries its body beside it.
    const bool posts = function.mode == 5 || function.mode == 10;
    if (!params->taskContext || !params->submitTask)
        return reject("Missing Studio task queue binding");
    if (!params->target || !params->owner || !params->dataModelOwner)
        return reject("Missing property target or DataModel owner");
    if (!params->descriptor || !params->getter || !params->classDescriptor || !params->descriptorVtable ||
        (params->operation == 2 && !params->setter))
        return reject("Incomplete property descriptor binding");
    if (!params->identityBinding || !params->identityGetter)
        return reject("Missing property identity binding");
    if (params->operation > 3 && (params->operation < 6 || params->operation > 11))
        return reject("Unknown property operation");
    if (params->inputSize > sizeof(params->input) || params->extraInputSize > renium_terrain::MostInput ||
        (params->operation == 7 || params->operation == 11 || posts ? (!params->extraInput || !params->extraInputSize) : params->extraInputSize != 0))
        return reject("Invalid property input size or extra input");
    if (params->classOffset > 0x100 || params->parentOffset > 0x200 || params->selfOffset > 0x80)
        return reject("Property target layout offsets are out of range");
    if (params->ancestorCount < 1 || params->ancestorCount > 65 ||
        (params->ancestorCount == 1 && ((!flag && !posts) || params->owner != params->dataModelOwner))
        || (params->operation == 10 && params->ancestorCount != 1) ||
        params->ancestors[0] != params->target)
        return reject("Invalid property target ancestry");
    return true;
}

static bool SubmitRetirement(std::uintptr_t entry, void* context, std::function<void()>* work) {
    __try { return SubmitDataModelTask(entry)(context, work, 1); }
    __except (GetExceptionCode() == 0xE06D7363 ? EXCEPTION_CONTINUE_SEARCH : EXCEPTION_EXECUTE_HANDLER) { return false; }
}

static DWORD RunPropertyRead(PropertyReadParams* params)
{
    bool flag = false;
    if (!ValidPropertyRead(params, flag)) return 0xE401;
    if (params->operation == 9)
        renium_functions::ValidateCallContract(params->input, params->inputSize);
    auto task = std::make_shared<PropertyReadTask>();
    renium_functions::Input function{};
    if (params->operation == 9) std::memcpy(&function, params->input, sizeof(function));
    if (renium_functions::Yields(function.mode)) {
        const auto entry = params->submitTask, context = params->taskContext;
        task->retirement = std::make_unique<renium_functions::MainThreadRelease>([entry, context](std::function<void()>* work) {
            return SubmitRetirement(entry, reinterpret_cast<void*>(context), work);
        });
    }
    auto modelOwner = reinterpret_cast<void*>(params->dataModelOwner);
    std::shared_ptr<void> modelHold;
    if (task->retirement) modelHold = task->retirement->Hold(modelOwner, AddOwnerReference, ReleaseOwnerReference);
    else if (AddOwnerReference(modelOwner)) modelHold = std::shared_ptr<void>(modelOwner, ReleaseOwnerReference);
    if (!modelHold) { if (flag) params->status = 0xE410; return 0xE402; }
    if (task->retirement) task->modelPin = modelHold;
    task->result = *params;
    if (params->operation == 7 || params->operation == 11 || function.mode == 5 || function.mode == 10) task->extraInput.assign(reinterpret_cast<const char*>(params->extraInput), static_cast<std::size_t>(params->extraInputSize));
    task->deadline = GetTickCount64() + params->timeoutMs;
    if (!task->completed) return 0xE406;
    // Keep the DataModel alive through submission/wait, but do not put a strong
    // reference to it inside its own queue (which could form a shutdown cycle).
    LARGE_INTEGER queued{}, frequency{};
    QueryPerformanceFrequency(&frequency);
    QueryPerformanceCounter(&queued);
    std::function<void()> readTask{[task, queued, frequency]() {
        LARGE_INTEGER started{};
        QueryPerformanceCounter(&started);
        const auto queueMicros = static_cast<std::uint32_t>(std::min<std::uint64_t>(
            ElapsedMicros(queued, started, frequency), UINT32_MAX));
        // Every engine task releases the pins an earlier refused drain left.
        renium_functions::MainThreadRelease::TaskScope engineTask;
        task->result.reserved = queueMicros;
        if (task->retirement) {
            unsigned expectedQueued = 0;
            if (task->execution.compare_exchange_strong(expectedQueued, 1)) ReadPropertyCaught(task.get());
        } else ReadPropertyCaught(task.get());
        SetEvent(task->completed);
    }};
    auto submit = SubmitDataModelTask(params->submitTask);
    if (!submit(reinterpret_cast<void*>(params->taskContext), &readTask, 1)) return 0xE407;
    const auto remaining = RemainingMilliseconds(task->deadline);
    if (!remaining || WaitForSingleObject(task->completed, remaining) != WAIT_OBJECT_0) {
        if (task->retirement) {
            unsigned expectedQueued = 0;
            const bool cancelled = task->execution.compare_exchange_strong(expectedQueued, 2);
            throw renium_functions::Failure(renium_functions::TimeoutCode,
                cancelled ? "Function submission timed out; requestSent=false" : "Function submission timed out; requestSent=unknown; inspect before retrying", cancelled ? 0 : 2);
        }
        if (params->operation == 9)
            throw renium_functions::Failure(renium_functions::TimeoutCode, "Function submission timed out; execution unknown", 2);
        return 0xE40F;
    }
    if (task->result.status == 4 && params->operation == 9) {
        // Engine callback copies own RequestPins independently of this command.
        // Timeout or task disposal cannot release their receiver/model pins.
        const auto value = task->function->Wait(std::chrono::milliseconds(RemainingMilliseconds(task->deadline)));
        task->result.outputSize = static_cast<std::uint32_t>(value.size());
        // Success status + this discriminator carries the complete HTTP error.
        task->result.exceptionCode = task->function->httpError ? 1 : 0;
        std::memcpy(task->result.output, value.data(), value.size());
    }
    *params = task->result;
    if (params->status == 4 && params->operation == 11) {
        // The host reads this memory and releases it.
        const auto output = VirtualAlloc(nullptr, task->output.size(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        if (!output) return 0xE406;
        std::memcpy(output, task->output.data(), task->output.size());
        params->extraInput = reinterpret_cast<std::uintptr_t>(output);
        params->extraInputSize = task->output.size();
    }
    return params->status == 4 ? 0 : params->status;
}

static DWORD PropertyReadBoundary(PropertyReadParams* params)
{
    try { return RunPropertyRead(params); }
    catch (const renium_functions::Failure& error)
    {
        if (params) { params->status = error.code; params->exceptionCode = error.sent; strncpy_s(params->error, error.what(), _TRUNCATE); }
        return error.code;
    }
    catch (const std::exception& error)
    {
        if (params) strncpy_s(params->error, error.what(), _TRUNCATE);
        return 0xE408;
    }
    catch (...) { return 0xE409; }
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumReadProperty(PropertyReadParams* params)
{
    __try { return PropertyReadBoundary(params); }
    __except (EXCEPTION_EXECUTE_HANDLER)
    {
        params->exceptionCode = GetExceptionCode();
        strncpy_s(params->error, "Studio target expired before the property task was submitted", _TRUNCATE);
        return 0xE40A;
    }
}

#include "renium_studio_reader.h"
#include "renium_studio_plugins.h"

// Studio's menu and ribbon commands are QActions owned by the main window.
// Triggering one by object name runs the same code as the user's click, which
// is how a place publishes when AssetService:SavePlaceAsync is refused.
struct StudioActionParams
{
    std::uint32_t status;
    std::uint32_t exceptionCode;
    std::uint32_t uiThreadId;
    std::uint32_t found;
    std::uint32_t enabled;
    // Whether the name is that of a widget, whose window is told in `window`.
    std::uint32_t widget;
    std::uint64_t window;
    char actionName[96];
    char error[256];
};

static_assert(sizeof(StudioActionParams) == 384);

constexpr UINT StudioActionMessage = WM_APP + 0x371;
constexpr WPARAM StudioActionMarker = 0x5354554449414354;

using QtObjectChildren = const void*(__fastcall*)(const void*);
using QtObjectObjectName = void*(__fastcall*)(const void*, void*);
using QtObjectInherits = bool(__fastcall*)(const void*, const char*);
using QtStringDestructor = void(__fastcall*)(void*);
using QtWidgetFind = void*(__fastcall*)(std::uint64_t);
using QtWidgetWinId = std::uint64_t(__fastcall*)(const void*);
using QtActionIsEnabled = bool(__fastcall*)(void*);

struct QtObjectListData
{
    std::int32_t ref;
    std::int32_t alloc;
    std::int32_t begin;
    std::int32_t end;
    void* entries[1];
};

static bool QtObjectNameAscii(
    void* object,
    QtObjectObjectName objectName,
    QtStringDestructor destroyString,
    char* output,
    std::size_t capacity)
{
    void* stringData = nullptr;
    objectName(object, &stringData);
    if (!stringData)
        return false;
    auto bytes = reinterpret_cast<unsigned char*>(stringData);
    const auto length = *reinterpret_cast<std::int32_t*>(bytes + 4);
    const auto offset = *reinterpret_cast<std::intptr_t*>(bytes + 16);
    bool valid = length >= 0 && static_cast<std::size_t>(length) < capacity && offset >= 0;
    if (valid)
    {
        auto characters = reinterpret_cast<const wchar_t*>(bytes + offset);
        for (std::int32_t index = 0; index < length; ++index)
        {
            if (characters[index] > 0x7f)
            {
                valid = false;
                break;
            }
            output[index] = static_cast<char>(characters[index]);
        }
        if (valid)
            output[length] = '\0';
    }
    destroyString(&stringData);
    return valid;
}

// The objects of this name, except where the object around them has a name
// too: the 3D view has the same one as other engine widgets in named panels.
static std::vector<void*> FindQtByName(
    void* root,
    const char* expected,
    QtObjectChildren children,
    QtObjectObjectName objectName,
    QtStringDestructor destroyString,
    QtObjectInherits inherits,
    const char* kind,
    bool alone)
{
    std::vector<std::pair<void*, bool>> pending{{root, false}};
    std::vector<void*> found;
    std::size_t visited = 0;
    while (!pending.empty() && visited++ < 200000)
    {
        const auto [object, within] = pending.back();
        pending.pop_back();
        char name[128]{};
        const auto named = QtObjectNameAscii(object, objectName, destroyString, name, sizeof(name));
        if (named && strcmp(name, expected) == 0 && inherits(object, kind) && !(alone && within))
            found.push_back(object);
        auto list = reinterpret_cast<const QtObjectListData* const*>(children(object));
        if (!list || !*list)
            continue;
        auto data = *list;
        if (data->begin < 0 || data->end < data->begin ||
            data->end > data->alloc || data->end - data->begin > 200000)
            continue;
        for (auto index = data->begin; index < data->end; ++index)
            if (data->entries[index])
                pending.emplace_back(data->entries[index], !named || name[0]);
    }
    return found;
}

static void* EnabledStudioAction(StudioActionParams* params)
{
    auto qtCore = GetModuleHandleW(L"Qt5Core.dll");
    auto qtWidgets = GetModuleHandleW(L"Qt5Widgets.dll");
    auto findWidget = qtWidgets ? reinterpret_cast<QtWidgetFind>(
        GetProcAddress(qtWidgets, "?find@QWidget@@SAPEAV1@_K@Z")) : nullptr;
    auto children = qtCore ? reinterpret_cast<QtObjectChildren>(
        GetProcAddress(qtCore, "?children@QObject@@QEBAAEBV?$QList@PEAVQObject@@@@XZ")) : nullptr;
    auto objectName = qtCore ? reinterpret_cast<QtObjectObjectName>(
        GetProcAddress(qtCore, "?objectName@QObject@@QEBA?AVQString@@XZ")) : nullptr;
    auto destroyString = qtCore ? reinterpret_cast<QtStringDestructor>(
        GetProcAddress(qtCore, "??1QString@@QEAA@XZ")) : nullptr;
    auto inherits = qtCore ? reinterpret_cast<QtObjectInherits>(
        GetProcAddress(qtCore, "?inherits@QObject@@QEBA_NPEBD@Z")) : nullptr;
    auto isEnabled = qtWidgets ? reinterpret_cast<QtActionIsEnabled>(
        GetProcAddress(qtWidgets, "?isEnabled@QAction@@QEBA_NXZ")) : nullptr;
    if (!findWidget || !children || !objectName || !destroyString || !inherits || !isEnabled)
    {
        params->status = 0xE903;
        strcpy_s(params->error, "required Qt action path is unavailable");
        return nullptr;
    }
    auto root = findWidget(params->window);
    if (!root)
    {
        params->status = 0xE904;
        strcpy_s(params->error, "Studio root QWidget was not found");
        return nullptr;
    }
    const auto found = FindQtByName(root, params->actionName, children, objectName, destroyString,
        inherits, params->widget ? "QWidget" : "QAction", params->widget);
    if (params->widget)
    {
        auto winId = reinterpret_cast<QtWidgetWinId>(GetProcAddress(qtWidgets, "?winId@QWidget@@QEBA_KXZ"));
        params->status = winId ? 4 : 0xE903;
        params->window = 0;
        for (auto widget : found)
        {
            const auto window = winId ? winId(widget) : 0;
            if (!IsWindowVisible(reinterpret_cast<HWND>(window)))
                continue;
            params->window = window;
            ++params->found;
        }
        return nullptr;
    }
    params->found = static_cast<std::uint32_t>(found.size());
    auto action = found.empty() ? nullptr : found.front();
    if (!action)
    {
        params->status = 0xE905;
        sprintf_s(params->error, "Studio has no action named %s", params->actionName);
        return nullptr;
    }
    params->enabled = isEnabled(action) ? 1u : 0u;
    if (!params->enabled)
    {
        params->status = 0xE907;
        sprintf_s(params->error, "Studio action %s is disabled right now", params->actionName);
        return nullptr;
    }
    params->status = 4;
    return action;
}

// A call for the thread of Studio's windows, which answers its caller before
// that one goes on.
struct StudioUiCall
{
    void (*run)(void*);
    void* context;
    DWORD exceptionCode;
    // The hooks of two callers at once both see each call.
    bool begun;
};

static LRESULT CALLBACK RunOnStudioUiThread(int code, WPARAM hookParam, LPARAM messageParam)
{
    if (code >= 0)
    {
        auto message = reinterpret_cast<CWPSTRUCT*>(messageParam);
        if (message->message == StudioActionMessage && message->wParam == StudioActionMarker)
        {
            auto call = reinterpret_cast<StudioUiCall*>(message->lParam);
            __try
            {
                if (!std::exchange(call->begun, true))
                    call->run(call->context);
            }
            __except (EXCEPTION_EXECUTE_HANDLER)
            {
                call->exceptionCode = GetExceptionCode();
            }
        }
    }
    return CallNextHookEx(nullptr, code, hookParam, messageParam);
}

// `params` tells the window and takes the outcome.
template <typename Params>
static DWORD CallOnStudioUiThread(Params* params, void (*run)(void*))
{
    params->status = 1;
    params->exceptionCode = 0;
    params->error[0] = '\0';
    const auto window = reinterpret_cast<HWND>(params->window);
    DWORD processId = 0;
    const auto uiThreadId = GetWindowThreadProcessId(window, &processId);
    if (!uiThreadId || processId != GetCurrentProcessId())
    {
        params->status = 0xE901;
        strcpy_s(params->error, "Studio window does not belong to this process");
        return params->status;
    }
    StudioUiCall call{run, params, 0, false};
    auto hook = SetWindowsHookExW(WH_CALLWNDPROC, RunOnStudioUiThread, nullptr, uiThreadId);
    if (!hook)
    {
        params->status = 0xE902;
        params->exceptionCode = GetLastError();
        strcpy_s(params->error, "could not hook the Studio UI thread");
        return params->status;
    }
    DWORD_PTR ignored = 0;
    auto sent = SendMessageTimeoutW(
        window,
        StudioActionMessage,
        StudioActionMarker,
        reinterpret_cast<LPARAM>(&call),
        SMTO_ABORTIFHUNG | SMTO_BLOCK,
        15000,
        &ignored);
    const auto failure = GetLastError();
    UnhookWindowsHookEx(hook);
    if (call.exceptionCode)
    {
        params->status = 0xE908;
        params->exceptionCode = call.exceptionCode;
        strcpy_s(params->error, "Studio's window raised an exception");
    }
    else if (!sent && params->status == 1)
    {
        params->status = 0xE909;
        params->exceptionCode = failure;
        strcpy_s(params->error, "Studio UI thread did not process the request");
    }
    return params->status == 4 ? 0 : params->status;
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumTriggerStudioAction(StudioActionParams* params)
{
    if (!params || !params->window || !params->actionName[0])
        return ERROR_INVALID_PARAMETER;
    params->found = 0;
    params->enabled = 0;
    return CallOnStudioUiThread(params, [](void* context) {
        auto params = static_cast<StudioActionParams*>(context);
        try
        {
            if (auto action = EnabledStudioAction(params))
                renium_plugins::Later(action, "trigger");
        }
        catch (const std::exception& error)
        {
            params->status = 0xE903;
            strncpy_s(params->error, error.what(), _TRUNCATE);
        }
    });
}

struct StudioPluginsParams
{
    std::uint32_t status;
    std::uint32_t exceptionCode;
    std::uint64_t window;
    // Of the request and then of the answer.
    std::uint32_t length;
    std::uint32_t capacity;
    char error[232];
    char text[1];
};

static_assert(offsetof(StudioPluginsParams, text) == 256);

extern "C" __declspec(dllexport) DWORD WINAPI ReniumStudioPlugins(StudioPluginsParams* params)
{
    if (!params || !params->window || params->length > params->capacity)
        return ERROR_INVALID_PARAMETER;
    return CallOnStudioUiThread(params, [](void* context) {
        auto params = static_cast<StudioPluginsParams*>(context);
        try
        {
            const auto answer = renium_plugins::ReniumStudioPlugins(std::string(params->text, params->length));
            if (answer.size() > params->capacity)
                throw std::length_error("Studio's plugins have too many buttons to list");
            memcpy(params->text, answer.data(), answer.size());
            params->length = static_cast<std::uint32_t>(answer.size());
            params->status = 4;
        }
        catch (const std::exception& error)
        {
            params->status = 0xE90A;
            strncpy_s(params->error, error.what(), _TRUNCATE);
        }
    });
}
