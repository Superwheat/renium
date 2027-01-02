// Takes the pictures of a recording where the engine hands them to its window:
// at the size it draws them in, whatever the window shows of that. The graphics
// card turns each into NV12, or keeps all colors of a single picture, and a
// thread of its own copies it to Renium.
#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <d3d11.h>
#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <iterator>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>
#include "renium_film.h"
#include "renium_film_shader.h"
#include "renium_slot_windows.h"
#include "renium_someone_windows.h"

namespace {
using PresentFn = HRESULT(STDMETHODCALLTYPE*)(IDXGISwapChain*, UINT, UINT);
constexpr int kPresentSlot = 8;
constexpr int kPending = 8;

template<class T> struct Com {
    T* it = nullptr;
    Com() = default;
    Com(const Com&) = delete;
    Com& operator=(const Com&) = delete;
    ~Com() { Drop(); }
    void Drop() { if (it) it->Release(); it = nullptr; }
    T** Put() { Drop(); return &it; }
    T* operator->() const { return it; }
    explicit operator bool() const { return it != nullptr; }
};

void Check(HRESULT result, const char* what) {
    if (FAILED(result)) {
        char text[128];
        std::snprintf(text, sizeof(text), "%s (0x%08lX)", what, static_cast<unsigned long>(result));
        throw std::runtime_error(text);
    }
}

struct Shared {
    HANDLE mapping = nullptr;
    HANDLE host = nullptr;
    FilmHeader* header = nullptr;
    ~Shared() {
        if (header) UnmapViewOfFile(header);
        if (mapping) CloseHandle(mapping);
        if (host) CloseHandle(host);
    }
};

// A picture on its way from the graphics card. The thread that draws maps and
// unmaps it; in between it belongs to the thread that copies.
struct Pending {
    enum Stage { kFree, kDrawn, kMapped, kCopied };
    Com<ID3D11Buffer> buffer;
    std::atomic<int> stage{kFree};
    const std::uint8_t* bytes = nullptr;
    std::int64_t ticks = 0;
};

struct Film {
    Shared shared;
    std::wstring name;
    // Whether it takes all colors, and whether the window keeps its picture.
    bool whole = false, still = false;
    // The picture that the window keeps, for how long, and until when.
    Com<ID3D11Texture2D> kept;
    D3D11_TEXTURE2D_DESC like{};
    ID3D11Device* keeper = nullptr;
    std::int64_t stays = 0, until = 0;
    FilmPace pace;

    ID3D11Device* device = nullptr;
    D3D11_TEXTURE2D_DESC drawn{};
    std::uint32_t width = 0, height = 0, pitch = 0;
    Com<ID3D11ComputeShader> shader;
    Com<ID3D11Texture2D> picture;
    Com<ID3D11ShaderResourceView> seen;
    Com<ID3D11Buffer> size, planes;
    Com<ID3D11UnorderedAccessView> written;
    Pending pending[kPending];
    // Single pictures come one after the other.
    unsigned room = kPending, first = 0, count = 0;

    std::mutex mutex;
    std::condition_variable wake;
    bool ends = false;
    std::uint64_t sent = 0;
    std::thread copier;

    Film(double a_second, double fps, std::uint64_t limit)
        : pace(a_second, fps, reinterpret_cast<volatile std::int32_t*>(limit)) {}
    ~Film() {
        { std::lock_guard lock(mutex); ends = true; }
        wake.notify_one();
        if (copier.joinable()) copier.join();
    }
    std::uint32_t Bytes() const { return whole ? pitch * height : pitch * height / 2 * 3; }
    void Copy();
    void Fit(ID3D11Device* device, const D3D11_TEXTURE2D_DESC& back);
    void Collect(ID3D11DeviceContext* context, bool wait);
    void Draw(ID3D11DeviceContext* context, ID3D11Texture2D* back, std::int64_t now);
    bool Present(IDXGISwapChain* chain, bool someone);
    void Stay(IDXGISwapChain* chain);
    bool Running() const { return shared.header->active.load(std::memory_order_acquire) != 0; }
};

std::mutex g_mutex;
std::vector<std::unique_ptr<Film>> g_films;
void** g_slot = nullptr;
std::atomic<PresentFn> g_present{nullptr};

void Say(FilmHeader& header, const char* why) {
    std::snprintf(header.error, sizeof(header.error), "%s", why);
    header.active.store(0, std::memory_order_release);
}

FilmSlot* FreeSlot(FilmHeader& header, std::uint32_t bytes, std::uint64_t free) {
    if (bytes > header.slot_bytes) return nullptr;
    for (std::uint32_t i = 0; i < header.slots; ++i)
        if (header.slot[i].number.load(std::memory_order_acquire) == free) return &header.slot[i];
    return nullptr;
}

void Film::Copy() {
    auto& header = *shared.header;
    unsigned at = 0;
    for (;;) {
        std::unique_lock lock(mutex);
        wake.wait_for(lock, std::chrono::seconds(1), [&] {
            return ends || pending[at].stage.load(std::memory_order_acquire) == Pending::kMapped;
        });
        if (ends) return;
        if (WaitForSingleObject(shared.host, 0) != WAIT_TIMEOUT) Say(header, "Renium has ended");
        auto& next = pending[at];
        if (next.stage.load(std::memory_order_acquire) != Pending::kMapped) continue;
        lock.unlock();
        if (auto* slot = FreeSlot(header, Bytes(), still ? kFilmAsked : 0)) {
            const auto index = static_cast<std::size_t>(slot - header.slot);
            std::memcpy(FilmPicture(&header, index), next.bytes, Bytes());
            slot->ticks = next.ticks;
            slot->width = width;
            slot->height = height;
            slot->pitch = pitch;
            slot->number.store(++sent, std::memory_order_release);
        } else if (Bytes() > header.slot_bytes) {
            header.wanted.store(Bytes(), std::memory_order_release);
        } else {
            header.lost.fetch_add(1, std::memory_order_relaxed);
        }
        next.stage.store(Pending::kCopied, std::memory_order_release);
        at = (at + 1) % room;
    }
}

void Film::Fit(ID3D11Device* on, const D3D11_TEXTURE2D_DESC& back) {
    if (on == device && back.Width == drawn.Width && back.Height == drawn.Height && back.Format == drawn.Format) return;
    if (count) return;
    if (back.SampleDesc.Count != 1) throw std::runtime_error("Studio hands over pictures with several samples a pixel");
    device = nullptr;
    drawn = back;
    // NV12 has one color for each two by two pixels.
    const UINT odd = whole ? 0 : 1;
    width = back.Width & ~odd;
    height = back.Height & ~odd;
    pitch = whole ? width * 4 : (width + 3) & ~3u;

    D3D11_TEXTURE2D_DESC copy = back;
    copy.MipLevels = copy.ArraySize = 1;
    copy.Usage = D3D11_USAGE_DEFAULT;
    copy.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    copy.CPUAccessFlags = copy.MiscFlags = 0;
    Check(on->CreateTexture2D(&copy, nullptr, picture.Put()), "No room for a picture");
    Check(on->CreateShaderResourceView(picture.it, nullptr, seen.Put()), "Studio's pictures cannot be read");
    Check(whole ? on->CreateComputeShader(kWholeShader, sizeof(kWholeShader), nullptr, shader.Put())
                : on->CreateComputeShader(kFilmShader, sizeof(kFilmShader), nullptr, shader.Put()),
        "This graphics card runs no compute shader");

    const std::uint32_t constants[4]{pitch, height, 0, 0};
    const D3D11_SUBRESOURCE_DATA filled{constants, 0, 0};
    const D3D11_BUFFER_DESC sizes{sizeof(constants), D3D11_USAGE_IMMUTABLE, D3D11_BIND_CONSTANT_BUFFER, 0, 0, 0};
    Check(on->CreateBuffer(&sizes, &filled, size.Put()), "No room for the size of a picture");
    const D3D11_BUFFER_DESC raw{Bytes(), D3D11_USAGE_DEFAULT, D3D11_BIND_UNORDERED_ACCESS, 0, D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS, 0};
    Check(on->CreateBuffer(&raw, nullptr, planes.Put()), "No room for a turned picture");
    D3D11_UNORDERED_ACCESS_VIEW_DESC view{};
    view.Format = DXGI_FORMAT_R32_TYPELESS;
    view.ViewDimension = D3D11_UAV_DIMENSION_BUFFER;
    view.Buffer.NumElements = Bytes() / 4;
    view.Buffer.Flags = D3D11_BUFFER_UAV_FLAG_RAW;
    Check(on->CreateUnorderedAccessView(planes.it, &view, written.Put()), "The turned picture cannot be written");
    const D3D11_BUFFER_DESC read{Bytes(), D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ, 0, 0};
    for (unsigned i = 0; i < room; ++i) Check(on->CreateBuffer(&read, nullptr, pending[i].buffer.Put()), "No room for the way out");
    device = on;
}

void Film::Collect(ID3D11DeviceContext* context, bool wait) {
    for (unsigned i = 0; i < count; ++i) {
        auto& one = pending[(first + i) % room];
        if (one.stage.load(std::memory_order_acquire) != Pending::kDrawn) continue;
        D3D11_MAPPED_SUBRESOURCE mapped{};
        const HRESULT result = context->Map(one.buffer.it, 0, D3D11_MAP_READ, wait ? 0 : D3D11_MAP_FLAG_DO_NOT_WAIT, &mapped);
        if (result == DXGI_ERROR_WAS_STILL_DRAWING) break;
        Check(result, "A picture did not come back from the graphics card");
        one.bytes = static_cast<const std::uint8_t*>(mapped.pData);
        { std::lock_guard lock(mutex); one.stage.store(Pending::kMapped, std::memory_order_release); }
        wake.notify_one();
    }
    while (count && pending[first].stage.load(std::memory_order_acquire) == Pending::kCopied) {
        context->Unmap(pending[first].buffer.it, 0);
        pending[first].stage.store(Pending::kFree, std::memory_order_relaxed);
        first = (first + 1) % room;
        --count;
    }
}

void Film::Draw(ID3D11DeviceContext* context, ID3D11Texture2D* back, std::int64_t now) {
    context->CopySubresourceRegion(picture.it, 0, 0, 0, 0, back, 0, nullptr);
    Com<ID3D11ComputeShader> old_shader;
    Com<ID3D11ShaderResourceView> old_seen;
    Com<ID3D11UnorderedAccessView> old_written;
    Com<ID3D11Buffer> old_size;
    ID3D11ClassInstance* classes[D3D11_SHADER_MAX_INTERFACES]{};
    UINT class_count = D3D11_SHADER_MAX_INTERFACES;
    context->CSGetShader(old_shader.Put(), classes, &class_count);
    context->CSGetShaderResources(0, 1, old_seen.Put());
    context->CSGetUnorderedAccessViews(0, 1, old_written.Put());
    context->CSGetConstantBuffers(0, 1, old_size.Put());

    const UINT keep = ~0u;
    context->CSSetShader(shader.it, nullptr, 0);
    context->CSSetShaderResources(0, 1, &seen.it);
    context->CSSetUnorderedAccessViews(0, 1, &written.it, &keep);
    context->CSSetConstantBuffers(0, 1, &size.it);
    context->Dispatch((pitch / 4 + 7) / 8, ((whole ? height : height / 2) + 7) / 8, 1);

    context->CSSetShader(old_shader.it, classes, class_count);
    context->CSSetShaderResources(0, 1, &old_seen.it);
    context->CSSetUnorderedAccessViews(0, 1, &old_written.it, &keep);
    context->CSSetConstantBuffers(0, 1, &old_size.it);
    for (UINT i = 0; i < class_count; ++i) if (classes[i]) classes[i]->Release();

    auto& one = pending[(first + count++) % room];
    context->CopyResource(one.buffer.it, planes.it);
    one.ticks = now;
    one.stage.store(Pending::kDrawn, std::memory_order_release);
}

// Pictures that Windows mixes with what is under them, as those of Studio's own
// title bar, name no window.
bool IsOf(const DXGI_SWAP_CHAIN_DESC& drawn, HWND window, bool whole) {
    if (drawn.OutputWindow || !whole) return drawn.OutputWindow == window;
    RECT room{};
    return GetClientRect(window, &room) && room.right == static_cast<LONG>(drawn.BufferDesc.Width) &&
        room.bottom == static_cast<LONG>(drawn.BufferDesc.Height);
}

std::int64_t Now() {
    LARGE_INTEGER now;
    QueryPerformanceCounter(&now);
    return now.QuadPart;
}

void WaitUntil(std::int64_t due) {
    static const HANDLE timer = CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
    static const std::int64_t second = [] {
        LARGE_INTEGER frequency;
        QueryPerformanceFrequency(&frequency);
        return frequency.QuadPart;
    }();
    // The timer may come a little late.
    for (std::int64_t left; (left = due - Now()) > 0;) {
        LARGE_INTEGER early{};
        early.QuadPart = (second / 1000 - left) * 10'000'000 / second;
        if (timer && early.QuadPart < 0 && SetWaitableTimer(timer, &early, 0, nullptr, nullptr, FALSE))
            WaitForSingleObject(timer, INFINITE);
        else
            YieldProcessor();
    }
}

// Answers whether the picture is one of this view.
bool Film::Present(IDXGISwapChain* chain, bool someone) {
    DXGI_SWAP_CHAIN_DESC desc{};
    const HWND window = reinterpret_cast<HWND>(shared.header->window.load(std::memory_order_relaxed));
    if (FAILED(chain->GetDesc(&desc)) || !IsOf(desc, window, whole)) return false;
    Com<ID3D11Texture2D> back;
    Com<ID3D11Device> on;
    Com<ID3D11DeviceContext> context;
    Check(chain->GetBuffer(0, __uuidof(ID3D11Texture2D), reinterpret_cast<void**>(back.Put())), "Studio does not draw with Direct3D 11");
    back->GetDevice(on.Put());
    on->GetImmediateContext(context.Put());
    D3D11_TEXTURE2D_DESC size_of{};
    back->GetDesc(&size_of);
    if (device && on.it != device && count) throw std::runtime_error("Studio changed its graphics device");
    Collect(context.it, false);

    if (!whole) WaitUntil(pace.Due(Now(), someone));
    const auto now = Now();
    if (still ? count || shared.header->slot[0].number.load(std::memory_order_acquire) != kFilmAsked
              : pace.Early(now)) return true;
    Fit(on.it, size_of);
    if (size_of.Width != drawn.Width || size_of.Height != drawn.Height || size_of.Format != drawn.Format) return true;
    pace.Taken(now);
    if (count == room) shared.header->lost.fetch_add(1, std::memory_order_relaxed);
    else Draw(context.it, back.it, now);
    if (whole) Collect(context.it, true);
    return true;
}

// Puts the picture of the window over each later one, once that was taken.
void Film::Stay(IDXGISwapChain* chain) {
    DXGI_SWAP_CHAIN_DESC desc{};
    const HWND window = reinterpret_cast<HWND>(shared.header->window.load(std::memory_order_relaxed));
    if (FAILED(chain->GetDesc(&desc)) || !IsOf(desc, window, true)) return;
    Com<ID3D11Texture2D> back;
    Com<ID3D11Device> on;
    Com<ID3D11DeviceContext> context;
    Check(chain->GetBuffer(0, __uuidof(ID3D11Texture2D), reinterpret_cast<void**>(back.Put())), "Studio does not draw with Direct3D 11");
    back->GetDevice(on.Put());
    on->GetImmediateContext(context.Put());
    D3D11_TEXTURE2D_DESC now{};
    back->GetDesc(&now);
    const auto time = Now();
    if (!kept) {
        like = now;
        keeper = on.it;
        until = time + stays;
        now.Usage = D3D11_USAGE_DEFAULT;
        now.CPUAccessFlags = now.MiscFlags = 0;
        Check(on->CreateTexture2D(&now, nullptr, kept.Put()), "No room for a picture");
        context->CopyResource(kept.it, back.it);
    } else if (time > until || on.it != keeper || now.Width != like.Width || now.Height != like.Height || now.Format != like.Format) {
        throw std::runtime_error("The view changed or stood still for too long");
    } else {
        context->CopyResource(back.it, kept.it);
    }
    shared.header->lost.fetch_add(1, std::memory_order_release);
}

HRESULT STDMETHODCALLTYPE HookedPresent(IDXGISwapChain* chain, UINT interval, UINT flags) {
    if (!(flags & DXGI_PRESENT_TEST)) {
        std::unique_lock lock(g_mutex, std::try_to_lock);
        const bool someone = lock && !g_films.empty() && renium_someone::IsThere();
        // All take their picture before a window gets its own back.
        if (lock) for (const bool stays : {false, true}) for (const auto& film : g_films) {
            if (!film->Running()) film->pace.End();
            if ((stays && !film->still) || !film->Running()) continue;
            // The screen would add a beat of its own to that of the film.
            try {
                if (stays) film->Stay(chain);
                else if (film->Present(chain, someone) && !film->whole && !someone) interval = 0;
            }
            catch (const std::exception& error) { Say(*film->shared.header, error.what()); }
        }
    }
    return g_present.load(std::memory_order_acquire)(chain, interval, flags);
}

// Where a library of the system holds the function that shows a picture. The
// function's first bytes tell whether that is still so.
struct Known {
    wchar_t library[32];
    DWORD stamp, size, slot, function;
    std::uint8_t code[32];
};

// The library `at` lies in, with how large it is, or null.
const std::uint8_t* LibraryOf(const void* at, Known& known) {
    HMODULE library = nullptr;
    wchar_t path[MAX_PATH]{};
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, static_cast<LPCWSTR>(at), &library)
        || !GetModuleFileNameW(library, path, MAX_PATH - 1)) return nullptr;
    const auto base = reinterpret_cast<const std::uint8_t*>(library);
    const auto& image = *reinterpret_cast<const IMAGE_NT_HEADERS*>(base + reinterpret_cast<const IMAGE_DOS_HEADER*>(base)->e_lfanew);
    const wchar_t* name = std::wcsrchr(path, L'\\');
    name = name ? name + 1 : path;
    if (std::wcslen(name) >= std::size(known.library)) return nullptr;
    std::wcscpy(known.library, name);
    known.stamp = image.FileHeader.TimeDateStamp;
    known.size = image.OptionalHeader.SizeOfImage;
    return base;
}

// What is known of this slot, unless its function is another program's.
bool Describe(void** slot, Known& known) {
    const auto base = LibraryOf(slot, known);
    if (!base) return false;
    const auto code = static_cast<const std::uint8_t*>(*slot);
    if (code < base || code + sizeof(known.code) > base + known.size) return false;
    known.slot = static_cast<DWORD>(reinterpret_cast<const std::uint8_t*>(slot) - base);
    known.function = static_cast<DWORD>(code - base);
    std::memcpy(known.code, code, sizeof(known.code));
    return true;
}

// A file beside this library, for every Studio that opens later: making a
// graphics device to find the slot takes up to half a second.
struct Note {
    HANDLE file = INVALID_HANDLE_VALUE;
    explicit Note(bool writes) {
        HMODULE self = nullptr;
        wchar_t path[MAX_PATH]{};
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, reinterpret_cast<LPCWSTR>(&LibraryOf), &self);
        GetModuleFileNameW(self, path, MAX_PATH - 1);
        wchar_t* const name = std::wcsrchr(path, L'\\');
        if (!name || name + 20 > path + MAX_PATH) return;
        std::wcscpy(name + 1, L"renium-film.note");
        file = CreateFileW(path, writes ? GENERIC_WRITE : GENERIC_READ, writes ? 0 : FILE_SHARE_READ, nullptr, writes ? CREATE_ALWAYS : OPEN_EXISTING, 0, nullptr);
    }
    ~Note() { if (file != INVALID_HANDLE_VALUE) CloseHandle(file); }
};

void** FromNote() {
    Known noted{}, now{};
    DWORD read = 0;
    Note note(false);
    if (!ReadFile(note.file, &noted, sizeof(noted), &read, nullptr) || read != sizeof(noted)) return nullptr;
    noted.library[std::size(noted.library) - 1] = 0;
    const auto base = reinterpret_cast<std::uint8_t*>(GetModuleHandleW(noted.library));
    if (!base || !LibraryOf(base, now) || now.stamp != noted.stamp || now.size != noted.size || noted.slot % sizeof(void*)
        || noted.slot > now.size - sizeof(void*)) return nullptr;
    const auto slot = reinterpret_cast<void**>(base + noted.slot);
    return Describe(slot, now) && !std::memcmp(&now, &noted, sizeof(now)) ? slot : nullptr;
}

// Every swap chain of the process has the functions of this one.
void FindPresent() {
    if (g_slot || (g_slot = FromNote())) return;
    const auto library = GetModuleHandleW(L"d3d11.dll");
    const auto make = library ? reinterpret_cast<PFN_D3D11_CREATE_DEVICE_AND_SWAP_CHAIN>(
        GetProcAddress(library, "D3D11CreateDeviceAndSwapChain")) : nullptr;
    if (!make) throw std::runtime_error("Studio does not draw with Direct3D 11");
    struct Window {
        HWND it = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, L"STATIC", L"", WS_POPUP, 0, 0, 8, 8, nullptr, nullptr, nullptr, nullptr);
        ~Window() { DestroyWindow(it); }
    } window;
    DXGI_SWAP_CHAIN_DESC desc{};
    desc.BufferCount = 1;
    desc.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.OutputWindow = window.it;
    desc.SampleDesc.Count = 1;
    desc.Windowed = TRUE;
    Com<IDXGISwapChain> chain;
    Com<ID3D11Device> on;
    HRESULT result = E_FAIL;
    for (const auto driver : {D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP}) {
        result = make(nullptr, driver, nullptr, 0, nullptr, 0, D3D11_SDK_VERSION, &desc, chain.Put(), on.Put(), nullptr, nullptr);
        if (SUCCEEDED(result)) break;
    }
    Check(result, "Direct3D 11 made no swap chain");
    g_slot = *reinterpret_cast<void***>(chain.it) + kPresentSlot;
    if (Known known{}; Describe(g_slot, known)) {
        Note note(true);
        DWORD written = 0;
        WriteFile(note.file, &known, sizeof(known), &written, nullptr);
    }
}

void Hook() {
    void* const now = *g_slot;
    if (now == reinterpret_cast<void*>(&HookedPresent)) return;
    g_present.store(reinterpret_cast<PresentFn>(now), std::memory_order_release);
    if (ExchangeSlot(g_slot, reinterpret_cast<void*>(&HookedPresent), now) != now) throw std::runtime_error("The way to the window cannot be changed");
}

// Ends the film of this name and those that nobody takes pictures from.
void End(const wchar_t* name) {
    if (std::erase_if(g_films, [&](const auto& film) { return !film->Running() || film->name == name; }) && g_films.empty())
        ExchangeSlot(g_slot, reinterpret_cast<void*>(g_present.load(std::memory_order_acquire)), reinterpret_cast<void*>(&HookedPresent));
}

void Start(const FilmRequest& request) {
    HMODULE self = nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, reinterpret_cast<LPCWSTR>(&HookedPresent), &self);
    FindPresent();
    std::lock_guard lock(g_mutex);
    End(request.name);
    if (request.kind == kFilm && std::ranges::any_of(g_films, [](const auto& film) { return !film->whole; }))
        throw std::runtime_error("This Studio is being recorded already");
    LARGE_INTEGER frequency;
    QueryPerformanceFrequency(&frequency);
    auto film = std::make_unique<Film>(static_cast<double>(frequency.QuadPart), request.fps, request.limit);
    film->name = request.name;
    film->whole = request.kind != kFilm;
    film->still = request.kind == kStill;
    if (film->whole) film->room = 1;
    auto& shared = film->shared;
    shared.host = OpenProcess(SYNCHRONIZE, FALSE, request.host);
    shared.mapping = OpenFileMappingW(FILE_MAP_WRITE, FALSE, request.name);
    if (!shared.host || !shared.mapping) throw std::runtime_error("Renium's memory for the pictures cannot be opened");
    shared.header = static_cast<FilmHeader*>(MapViewOfFile(shared.mapping, FILE_MAP_WRITE, 0, 0, 0));
    if (!shared.header) throw std::runtime_error("Renium's memory for the pictures cannot be read");
    if (shared.header->version != kFilmVersion || shared.header->slots > kFilmSlots) throw std::runtime_error("Another version of Renium asked for pictures");
    if (film->still) film->stays = frequency.QuadPart * kStillSeconds;
    Hook();
    film->copier = std::thread(&Film::Copy, film.get());
    g_films.push_back(std::move(film));
}
}

extern "C" __declspec(dllexport) DWORD WINAPI ReniumFilm(void* input) {
    auto* request = static_cast<FilmRequest*>(input);
    if (!request || request->size != sizeof(FilmRequest) || request->version != kFilmVersion) return ERROR_INVALID_PARAMETER;
    try {
        if (request->start) Start(*request);
        else {
            std::lock_guard lock(g_mutex);
            End(request->name);
        }
        request->done = 1;
    } catch (const std::exception& error) {
        std::snprintf(request->error, sizeof(request->error), "%s", error.what());
    }
    return 0;
}

BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID) { return TRUE; }
