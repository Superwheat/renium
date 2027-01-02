// This program plays Studio: it draws one color after the other into a window
// and reads what is shown then.
#include "../renium_film_windows.cpp"
#pragma comment(lib, "user32.lib")
#pragma comment(lib, "d3d11.lib")
#include <cstdlib>
#include <utility>

#define CHECK(holds) \
    do { \
        if (!(holds)) { \
            std::fprintf(stderr, "line %d: %s\n", __LINE__, #holds); \
            std::exit(1); \
        } \
    } while (0)

namespace {
constexpr unsigned WIDTH = 64, HEIGHT = 32;
constexpr std::uint32_t Color(unsigned red, unsigned green, unsigned blue) { return 0xFF000000u | red << 16 | green << 8 | blue; }

LRESULT CALLBACK Plain(HWND window, UINT message, WPARAM w, LPARAM l) { return DefWindowProcW(window, message, w, l); }

struct Studio {
    HWND window = nullptr;
    Com<IDXGISwapChain> chain;
    Com<ID3D11Device> device;
    Com<ID3D11DeviceContext> context;

    Studio() {
        WNDCLASSW kind{};
        kind.lpfnWndProc = Plain;
        kind.hInstance = GetModuleHandleW(nullptr);
        kind.lpszClassName = L"renium-film-test";
        RegisterClassW(&kind);
        window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, kind.lpszClassName, L"", WS_POPUP, 0, 0, WIDTH, HEIGHT, nullptr, nullptr, kind.hInstance, nullptr);
        DXGI_SWAP_CHAIN_DESC desc{};
        desc.BufferCount = 1;
        desc.BufferDesc.Width = WIDTH;
        desc.BufferDesc.Height = HEIGHT;
        desc.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        desc.OutputWindow = window;
        desc.SampleDesc.Count = 1;
        desc.Windowed = TRUE;
        HRESULT made = E_FAIL;
        for (const auto driver : {D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP})
            if (SUCCEEDED(made = D3D11CreateDeviceAndSwapChain(nullptr, driver, nullptr, 0, nullptr, 0, D3D11_SDK_VERSION, &desc, chain.Put(), device.Put(), nullptr, context.Put()))) break;
        if (FAILED(made) && GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "wine_get_version")) {
            std::printf("nothing tested: this Wine has no Direct3D 11\n");
            std::exit(0);
        }
        if (FAILED(made)) std::fprintf(stderr, "no graphics device (%08lX): only who is signed in on a desktop has one\n", made);
        CHECK(SUCCEEDED(made));
    }
    void Resize(unsigned width, unsigned height) {
        context->ClearState();
        CHECK(SUCCEEDED(chain->ResizeBuffers(1, width, height, DXGI_FORMAT_UNKNOWN, 0)));
    }
    // The picture of what goes to the window, by a hook of its own behind the one that is tested.
    std::uint32_t Draws(float red, float blue);
};

std::uint32_t g_shown = 0;
UINT g_interval = 0;
bool g_someone = false;
Studio* g_studio = nullptr;
PresentFn g_real = nullptr;
HRESULT STDMETHODCALLTYPE Shown(IDXGISwapChain* chain, UINT interval, UINT flags) {
    g_interval = interval;
    Com<ID3D11Texture2D> back, read;
    CHECK(SUCCEEDED(chain->GetBuffer(0, __uuidof(ID3D11Texture2D), reinterpret_cast<void**>(back.Put()))));
    D3D11_TEXTURE2D_DESC desc{};
    back->GetDesc(&desc);
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = desc.MiscFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    CHECK(SUCCEEDED(g_studio->device->CreateTexture2D(&desc, nullptr, read.Put())));
    g_studio->context->CopyResource(read.it, back.it);
    D3D11_MAPPED_SUBRESOURCE mapped{};
    CHECK(SUCCEEDED(g_studio->context->Map(read.it, 0, D3D11_MAP_READ, 0, &mapped)));
    g_shown = reinterpret_cast<const std::uint32_t*>(static_cast<const std::uint8_t*>(mapped.pData) + mapped.RowPitch * (HEIGHT / 2))[WIDTH / 2];
    g_studio->context->Unmap(read.it, 0);
    return g_real(chain, interval, flags);
}

std::uint32_t Studio::Draws(float red, float blue) {
    if (!g_studio) {
        g_studio = this;
        void** const slot = *reinterpret_cast<void***>(chain.it) + kPresentSlot;
        g_real = reinterpret_cast<PresentFn>(ExchangeSlot(slot, reinterpret_cast<void*>(&Shown)));
        CHECK(g_real);
    }
    Com<ID3D11Texture2D> back;
    Com<ID3D11RenderTargetView> target;
    CHECK(SUCCEEDED(chain->GetBuffer(0, __uuidof(ID3D11Texture2D), reinterpret_cast<void**>(back.Put()))));
    CHECK(SUCCEEDED(device->CreateRenderTargetView(back.it, nullptr, target.Put())));
    const float color[4]{red, 0, blue, 1};
    context->ClearRenderTargetView(target.it, color);
    renium_someone::there = g_someone;
    renium_someone::looked = GetTickCount64();
    CHECK(SUCCEEDED(chain->Present(1, 0)));
    return g_shown;
}

// The slot is found again without a graphics device, and only where it holds the
// function that was noted.
void RemembersTheSlot() {
    g_slot = nullptr;
    { Note none(true); }
    CHECK(!FromNote());
    FindPresent();
    void** const slot = std::exchange(g_slot, nullptr);
    CHECK(slot && FromNote() == slot);
    Known noted{};
    CHECK(Describe(slot, noted));
    noted.code[0] ^= 1;
    { Note note(true); DWORD written = 0; WriteFile(note.file, &noted, sizeof(noted), &written, nullptr); }
    CHECK(!FromNote());
}

// The memory that Renium shares with it.
struct Memory {
    FilmRequest request{};
    HANDLE mapping = nullptr;
    FilmHeader* header = nullptr;

    explicit Memory(Studio& studio) {
        static int made = 0;
        request.size = sizeof(request);
        request.version = kFilmVersion;
        request.host = GetCurrentProcessId();
        request.fps = 60;
        swprintf_s(request.name, L"Local\\renium-film-test-%lu-%d", GetCurrentProcessId(), made++);
        mapping = CreateFileMappingW(INVALID_HANDLE_VALUE, nullptr, PAGE_READWRITE, 0, static_cast<DWORD>(kFilmPictures + WIDTH * HEIGHT * 4), request.name);
        CHECK(mapping);
        header = static_cast<FilmHeader*>(MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, 0));
        CHECK(header);
        header->version = kFilmVersion;
        header->slots = 1;
        header->slot_bytes = WIDTH * HEIGHT * 4;
        header->window = reinterpret_cast<std::uintptr_t>(studio.window);
        header->active = 1;
    }
    ~Memory() {
        UnmapViewOfFile(header);
        CloseHandle(mapping);
    }
    FilmHeader* operator->() const { return header; }
    void Ask(std::uint32_t start, FilmKind kind) {
        request.start = start;
        request.kind = kind;
        request.done = 0;
        CHECK(ReniumFilm(&request) == 0);
        if (!request.done) std::fprintf(stderr, "%s\n", request.error);
        CHECK(request.done);
    }
    void Start(FilmKind kind) { Ask(1, kind); }
    void End() { Ask(0, kFilm); }
    // A thread of the helper copies it.
    std::uint32_t Taken() const {
        for (int i = 0; i < 2000; ++i, Sleep(1)) {
            const auto number = header->slot[0].number.load();
            if (number != 0 && number != kFilmAsked) return reinterpret_cast<const std::uint32_t*>(FilmPicture(header, 0))[WIDTH * HEIGHT / 2 + WIDTH / 2];
        }
        CHECK(!"no picture came");
        return 0;
    }
};
}

int main() {
    Studio studio;
    RemembersTheSlot();
    // Red is what its user looks at, blue what an agent does.
    CHECK(studio.Draws(1, 0) == Color(255, 0, 0));

    Memory window(studio), other(studio);
    window.Start(kStill);
    CHECK(studio.Draws(1, 0) == Color(255, 0, 0));
    CHECK(window->lost == 1 && window->slot[0].number == 0);
    CHECK(studio.Draws(0, 1) == Color(255, 0, 0));
    CHECK(window->slot[0].number == 0);
    for (int again = 0; again < 3; ++again) {
        window->slot[0].number = kFilmAsked;
        CHECK(studio.Draws(0, 1) == Color(255, 0, 0));
        CHECK(window.Taken() == Color(0, 0, 255));
        CHECK(studio.Draws(0, 1) == Color(255, 0, 0));
    }
    // One ends while the next one has begun, as between two pictures.
    other.Start(kStill);
    other->slot[0].number = kFilmAsked;
    CHECK(studio.Draws(0, 1) == Color(255, 0, 0));
    CHECK(other.Taken() == Color(0, 0, 255));
    window.End();
    CHECK(studio.Draws(0, 1) == Color(255, 0, 0));
    other.End();
    CHECK(studio.Draws(0, 1) == Color(0, 0, 255));

    Memory one(studio);
    one.Start(kWhole);
    CHECK(studio.Draws(1, 0) == Color(255, 0, 0));
    CHECK(one.Taken() == Color(255, 0, 0));
    one.End();

    // A window of another size shows what is drawn.
    Memory sized(studio);
    sized.Start(kStill);
    studio.Draws(1, 0);
    studio.Resize(WIDTH * 2, HEIGHT);
    CHECK(studio.Draws(0, 1) == Color(0, 0, 255));
    CHECK(sized->active == 0);
    sized.End();
    studio.Resize(WIDTH, HEIGHT);

    // A film sets Studio's own limit. Studio has it back once the film ends, or
    // with the next picture where Renium ended first.
    for (const bool ends : {true, false}) {
        std::int32_t limit = 0;
        Memory film(studio);
        film.request.limit = reinterpret_cast<std::uintptr_t>(&limit);
        film.Start(kFilm);
        for (int n = 0; n < 10; ++n) studio.Draws(1, 0);
        CHECK(limit >= 60 && limit % 60 == 0);
        // Someone who comes to that window has the game at its own rate.
        CHECK(g_interval == 0);
        g_someone = true;
        studio.Draws(1, 0);
        CHECK(limit == 0 && g_interval == 1);
        g_someone = false;
        for (int n = 0; n < 10; ++n) studio.Draws(1, 0);
        CHECK(limit >= 60 && limit % 60 == 0);
        if (ends) {
            film.End();
        } else {
            film->active = 0;
            studio.Draws(1, 0);
        }
        CHECK(limit == 0);
        film.End();
    }
    return 0;
}
