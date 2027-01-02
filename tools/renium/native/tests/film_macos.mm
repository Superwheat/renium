// This program plays Studio: it draws one color after the other into a layer
// and reads what each of them shows then.
#include "../renium_film_macos.mm"
#include <cstdlib>

extern "C" bool ReniumStudioIsActive() { return false; }

#define CHECK(holds) \
    do { \
        if (!(holds)) { \
            std::fprintf(stderr, "line %d: %s\n", __LINE__, #holds); \
            std::exit(1); \
        } \
    } while (0)

namespace {
constexpr unsigned WIDTH = 64, HEIGHT = 32;
bool g_someone = false;
constexpr std::uint32_t Color(unsigned red, unsigned green, unsigned blue) { return 0xFF000000u | red << 16 | green << 8 | blue; }

struct Studio {
    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    id<MTLCommandQueue> queue = [device newCommandQueue];
    CAMetalLayer* layer = [[CAMetalLayer alloc] init];
    NSObject* view = [[NSObject alloc] init];
    id<MTLBuffer> shown = [device newBufferWithLength:WIDTH * 2 * HEIGHT * 4 options:MTLResourceStorageModeShared];

    Studio() {
        layer.device = device;
        layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
        layer.framebufferOnly = NO;
        layer.delegate = static_cast<id<CALayerDelegate>>(view);
        Resize(WIDTH, HEIGHT);
    }
    void Resize(unsigned width, unsigned height) { layer.drawableSize = CGSizeMake(width, height); }
    id<CAMetalDrawable> Draw(double red, double blue) {
        const auto room = [layer nextDrawable];
        CHECK(room);
        MTLRenderPassDescriptor* pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = room.texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(red, 0, blue, 1);
        const auto commands = [queue commandBuffer];
        [[commands renderCommandEncoderWithDescriptor:pass] endEncoding];
        [commands presentDrawable:room];
        [commands commit];
        [commands waitUntilCompleted];
        return room;
    }
    std::uint32_t Draws(double red, double blue) {
        renium_someone::there = g_someone;
        renium_someone::looked = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        @autoreleasepool {
            const auto room = Draw(red, blue);
            const auto commands = [queue commandBuffer];
            const auto copy = [commands blitCommandEncoder];
            [copy copyFromTexture:room.texture sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
                       sourceSize:MTLSizeMake(WIDTH, HEIGHT, 1) toBuffer:shown destinationOffset:0
                destinationBytesPerRow:WIDTH * 4 destinationBytesPerImage:WIDTH * HEIGHT * 4];
            [copy endEncoding];
            [commands commit];
            [commands waitUntilCompleted];
            return static_cast<const std::uint32_t*>(shown.contents)[WIDTH * HEIGHT / 2];
        }
    }
};

// The memory that Renium shares with it.
struct Memory {
    std::string name;
    std::size_t bytes = kFilmPictures + 65536;
    FilmHeader* header = nullptr;

    explicit Memory(Studio& studio) {
        static int made = 0;
        name = "/renium-t" + std::to_string(getpid()) + "-" + std::to_string(made++);
        const int file = shm_open(name.c_str(), O_RDWR | O_CREAT | O_EXCL, 0600);
        CHECK(file >= 0 && !ftruncate(file, static_cast<off_t>(bytes)));
        void* const start = mmap(nullptr, bytes, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
        CHECK(start != MAP_FAILED);
        close(file);
        header = static_cast<FilmHeader*>(start);
        header->version = kFilmVersion;
        header->slots = 1;
        header->slot_bytes = WIDTH * HEIGHT * 4;
        header->window = reinterpret_cast<std::uintptr_t>(studio.view);
        header->active = 1;
    }
    ~Memory() {
        munmap(header, bytes);
        shm_unlink(name.c_str());
    }
    FilmHeader* operator->() const { return header; }
    void Start(FilmKind kind, std::int32_t* limit = nullptr) const { ReniumFilm(name, 60, getpid(), kind, limit); }
    void End() const { ReniumFilm(name, 0, 0, 0, nullptr); }
    std::uint32_t Taken() const {
        for (int i = 0; i < 2000; ++i, usleep(1000)) {
            const auto number = header->slot[0].number.load();
            if (number != 0 && number != kFilmAsked) return reinterpret_cast<const std::uint32_t*>(FilmPicture(header, 0))[WIDTH * HEIGHT / 2];
        }
        CHECK(!"no picture came");
        return 0;
    }
};
}

int main() {
    Studio studio;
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
        film.Start(kFilm, &limit);
        for (int n = 0; n < 10; ++n) studio.Draws(1, 0);
        CHECK(limit >= 60 && limit % 60 == 0);
        // Someone who comes to that window has the game at its own rate.
        g_someone = true;
        studio.Draws(1, 0);
        CHECK(limit == 0);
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
