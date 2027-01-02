#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <QuartzCore/CAMetalLayer.h>
#include <objc/runtime.h>
#include <fcntl.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cstdio>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>
#include "renium_film.h"
#include "renium_someone_macos.h"

// Hands the pictures of the 3D view to Renium: with the commands that draw one
// and give it to the window, the graphics card also writes it into the memory
// both share, as NV12 for a recording and with all its colors for one picture.
namespace {
// The same picture as renium_film_shader.hlsl makes.
constexpr char kTurn[] = R"metal(
#include <metal_stdlib>
using namespace metal;
struct Size { uint pitch; uint height; };
constant float3 kLuma(0.2126, 0.7152, 0.0722);
static uchar luma(float3 color) { return uchar(dot(saturate(color), kLuma) * 219.0 + 16.5); }
kernel void turn(texture2d<float, access::read> picture [[texture(0)]], device uchar* planes [[buffer(0)]],
                 constant Size& size [[buffer(1)]], uint2 pair [[thread_position_in_grid]]) {
    const uint2 at = pair * 2;
    float3 wide = 0;
    for (uint row = at.y; row < at.y + 2; ++row) {
        const float3 left = picture.read(uint2(at.x, row)).rgb;
        const float3 right = picture.read(uint2(at.x + 1, row)).rgb;
        planes[row * size.pitch + at.x] = luma(left);
        planes[row * size.pitch + at.x + 1] = luma(right);
        wide += picture.read(uint2(max(at.x, 1u) - 1, row)).rgb + 2.0 * left + right;
    }
    const float3 color = saturate(wide / 8.0);
    const float light = dot(color, kLuma);
    const float2 both = float2(color.b - light, color.r - light) / float2(1.8556, 1.5748) * 224.0 + 128.5;
    device uchar* place = planes + (size.height + pair.y) * size.pitch + at.x;
    place[0] = uchar(both.x);
    place[1] = uchar(both.y);
}
kernel void keep(texture2d<float, access::read> picture [[texture(0)]], device uchar4* pixels [[buffer(0)]],
                 constant Size& size [[buffer(1)]], uint2 at [[thread_position_in_grid]]) {
    pixels[at.y * size.pitch + at.x] = uchar4(saturate(picture.read(at).bgra) * 255.0 + 0.5);
}
)metal";

struct Film : std::enable_shared_from_this<Film> {
    std::string name;
    // Whether it takes all colors, and whether the window keeps its picture.
    bool whole = false, still = false;
    FilmHeader* header = nullptr;
    std::size_t bytes = 0;
    pid_t host = 0;
    FilmPace pace;
    std::uint64_t sent = 0;
    bool busy[kFilmSlots]{};
    CAMetalLayer* layer = nil;
    std::uint64_t window = 0;
    id<MTLDevice> device = nil;
    id<MTLComputePipelineState> turn = nil;
    id<MTLBuffer> memory = nil;
    // What Studio draws the view into and has not handed over yet.
    id<CAMetalDrawable> drawn = nil;
    // The picture that the window keeps, and until when.
    id<MTLTexture> kept = nil;
    std::int64_t until = 0;

    Film(double fps, volatile std::int32_t* limit)
        : pace(1e9, fps, limit) {}
    ~Film() {
        [drawn release];
        [kept release];
        [memory release];
        [turn release];
        [device release];
        if (header) munmap(header, bytes);
    }
    bool Running() const { return header->active.load(std::memory_order_acquire) != 0; }
    bool Shows(CAMetalLayer* other);
    void Use(id<MTLDevice> on);
    void Take(id<MTLCommandBuffer> commands, id<CAMetalDrawable> shown);
    void Stay(id<MTLCommandBuffer> commands, id<CAMetalDrawable> shown);
};

std::mutex filmMutex;
std::vector<std::shared_ptr<Film>> films;
// The layer whose pictures may be read because of these.
CAMetalLayer* opened = nil;

std::int64_t Now() { return static_cast<std::int64_t>(clock_gettime_nsec_np(CLOCK_UPTIME_RAW)); }

void Say(FilmHeader& header, const char* why) {
    std::snprintf(header.error, sizeof(header.error), "%s", why);
    header.active.store(0, std::memory_order_release);
}

void Film::Use(id<MTLDevice> on) {
    if (device == on) return;
    NSError* error = nil;
    id<MTLLibrary> library = [on newLibraryWithSource:@(kTurn) options:nil error:&error];
    id<MTLFunction> function = [library newFunctionWithName:whole ? @"keep" : @"turn"];
    id<MTLComputePipelineState> made = function ? [on newComputePipelineStateWithFunction:function error:&error] : nil;
    [function release];
    [library release];
    if (!made) throw std::runtime_error(error ? error.localizedDescription.UTF8String : "This graphics card turns no pictures");
    id<MTLBuffer> room = [on newBufferWithBytesNoCopy:header length:bytes options:MTLResourceStorageModeShared deallocator:nil];
    if (!room) {
        [made release];
        throw std::runtime_error("The graphics card cannot write to the memory shared with Renium");
    }
    [turn release];
    [memory release];
    [device release];
    turn = made;
    memory = room;
    device = [on retain];
}

bool Film::Shows(CAMetalLayer* other) {
    const auto view = header->window.load(std::memory_order_relaxed);
    if (other == layer && view == window) return true;
    // Compared as numbers: the view may be gone by now.
    if (reinterpret_cast<std::uintptr_t>(other.delegate) != view) return false;
    layer = other;
    window = view;
    return true;
}

void Film::Take(id<MTLCommandBuffer> commands, id<CAMetalDrawable> shown) {
    const auto now = Now();
    if (still ? busy[0] || header->slot[0].number.load(std::memory_order_acquire) != kFilmAsked
              : pace.Early(now)) return;
    id<MTLTexture> back = shown.texture;
    if (back.framebufferOnly) return;
    if (kill(host, 0) && errno == ESRCH) return Say(*header, "Renium has ended");
    MTLPixelFormat plain = back.pixelFormat;
    if (plain == MTLPixelFormatBGRA8Unorm_sRGB) plain = MTLPixelFormatBGRA8Unorm;
    if (plain == MTLPixelFormatRGBA8Unorm_sRGB) plain = MTLPixelFormatRGBA8Unorm;
    if (plain != MTLPixelFormatBGRA8Unorm && plain != MTLPixelFormatRGBA8Unorm && plain != MTLPixelFormatBGR10A2Unorm
        && plain != MTLPixelFormatRGB10A2Unorm)
        throw std::runtime_error("Studio draws in a pixel format that is not known: " + std::to_string(back.pixelFormat));
    Use(commands.device);
    pace.Taken(now);

    // NV12 has one color for each two by two pixels.
    const NSUInteger odd = whole ? 0 : 1;
    const auto width = static_cast<std::uint32_t>(back.width & ~odd), height = static_cast<std::uint32_t>(back.height & ~odd);
    const std::uint32_t pitch = whole ? width : (width + 3) & ~3u;
    const std::uint64_t wanted = whole ? std::uint64_t{width} * height * 4 : std::uint64_t{pitch} * height / 2 * 3;
    if (wanted > header->slot_bytes) return header->wanted.store(wanted, std::memory_order_release);
    std::uint32_t at = 0;
    while (!still && at < header->slots && (busy[at] || header->slot[at].number.load(std::memory_order_acquire))) ++at;
    if (at == header->slots) {
        header->lost.fetch_add(1, std::memory_order_relaxed);
        return;
    }
    id<MTLTexture> read = plain == back.pixelFormat ? [back retain] : [back newTextureViewWithPixelFormat:plain];
    id<MTLComputeCommandEncoder> encoder = [commands computeCommandEncoder];
    const std::uint32_t size[2]{pitch, height};
    [encoder setComputePipelineState:turn];
    [encoder setTexture:read atIndex:0];
    [encoder setBuffer:memory offset:kFilmPictures + at * header->slot_bytes atIndex:0];
    [encoder setBytes:size length:sizeof(size) atIndex:1];
    const NSUInteger across = turn.threadExecutionWidth;
    [encoder dispatchThreads:MTLSizeMake(width >> odd, height >> odd, 1)
        threadsPerThreadgroup:MTLSizeMake(across, turn.maxTotalThreadsPerThreadgroup / across, 1)];
    [encoder endEncoding];
    busy[at] = true;
    auto& slot = header->slot[at];
    slot.ticks = now;
    slot.width = width;
    slot.height = height;
    slot.pitch = pitch;
    const auto number = ++sent;
    // All of it stays until the graphics card is done with it: Studio's commands
    // keep nothing alive.
    const auto kept = shared_from_this();
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
        std::lock_guard lock(filmMutex);
        if (done.status == MTLCommandBufferStatusError) Say(*kept->header, "The graphics card failed in the middle of a picture");
        [read release];
        kept->busy[at] = false;
        kept->header->slot[at].number.store(number, std::memory_order_release);
    }];
}

// Puts the picture of the window over each later one, once that was taken.
void Film::Stay(id<MTLCommandBuffer> commands, id<CAMetalDrawable> shown) {
    const auto now = Now();
    id<MTLTexture> back = shown.texture;
    if (back.framebufferOnly) return;
    id<MTLTexture> from = back, to = kept;
    if (!kept) {
        MTLTextureDescriptor* like = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:back.pixelFormat
            width:back.width height:back.height mipmapped:NO];
        like.storageMode = MTLStorageModePrivate;
        to = kept = [commands.device newTextureWithDescriptor:like];
        if (!kept) throw std::runtime_error("No room for a picture");
        until = now + kStillSeconds * std::int64_t{1'000'000'000};
    } else if (now > until || kept.device != commands.device || kept.width != back.width || kept.height != back.height
        || kept.pixelFormat != back.pixelFormat) {
        throw std::runtime_error("The view changed or stood still for too long");
    } else {
        from = kept;
        to = back;
    }
    id<MTLBlitCommandEncoder> encoder = [commands blitCommandEncoder];
    [encoder copyFromTexture:from toTexture:to];
    [encoder endEncoding];
    header->lost.fetch_add(1, std::memory_order_release);
    // Studio's commands keep nothing alive.
    const auto alive = shared_from_this();
    [commands addCompletedHandler:^(id<MTLCommandBuffer>) { (void)alive; }];
}

std::atomic<bool> wanted{false};

// Before Studio gets the next room to draw in: while recorded it can be read.
void Open(CAMetalLayer* layer) {
    std::lock_guard lock(filmMutex);
    bool shown = false;
    for (const auto& film : films) shown |= film->Running() && film->Shows(layer);
    if (shown) {
        if (!layer.framebufferOnly) return;
        opened = layer;
        layer.framebufferOnly = NO;
    } else if (opened == layer) {
        opened = nil;
        layer.framebufferOnly = YES;
        wanted = !films.empty();
    }
}

void Keep(CAMetalLayer* layer, id<CAMetalDrawable> room) {
    std::lock_guard lock(filmMutex);
    for (const auto& film : films) {
        if (layer != film->layer) continue;
        [film->drawn release];
        film->drawn = [room retain];
    }
}

void WaitUntil(std::int64_t due) {
    // The system may wake it a little late.
    constexpr std::int64_t kEarly = 1'000'000;
    for (std::int64_t left; (left = due - Now()) > 0;) {
        const timespec sleep{0, static_cast<long>(left - kEarly)};
        if (left > kEarly) nanosleep(&sleep, nullptr);
    }
}

// The commands that draw the view and hand it over, before they start.
void See(id<MTLCommandBuffer> commands) {
    std::int64_t due = 0;
    {
        std::lock_guard lock(filmMutex);
        for (const auto& film : films) {
            if (!film->Running()) film->pace.End();
            else if (film->drawn && !film->whole) due = film->pace.Due(Now(), renium_someone::IsThere());
        }
    }
    WaitUntil(due);
    std::lock_guard lock(filmMutex);
    // All take their picture before a window gets its own back.
    for (const bool stays : {false, true}) for (const auto& film : films) {
        if (!film->drawn || (stays && !film->still) || !film->Running()) continue;
        try { stays ? film->Stay(commands, film->drawn) : film->Take(commands, film->drawn); }
        catch (const std::exception& error) { Say(*film->header, error.what()); }
    }
    for (const auto& film : films) [std::exchange(film->drawn, nil) release];
}

using NextDrawable = id (*)(id, SEL);
using WhenScheduled = void (*)(id, SEL, id);
using Present = void (*)(id, SEL, id);
using PresentAt = void (*)(id, SEL, id, CFTimeInterval);
NextDrawable nextDrawable = nullptr;
WhenScheduled whenScheduled = nullptr;
Present present = nullptr;
PresentAt presentAt = nullptr, presentAfter = nullptr;

id ReniumNextDrawable(id self, SEL name) {
    if (!wanted.load(std::memory_order_acquire)) return nextDrawable(self, name);
    Open(self);
    id room = nextDrawable(self, name);
    Keep(self, room);
    return room;
}
// Studio hands a picture over in one of these ways, by a switch of its own: it
// has the drawable present itself once the commands are scheduled, or asks them
// to present it.
void ReniumWhenScheduled(id self, SEL name, id handler) {
    if (wanted.load(std::memory_order_acquire)) See(self);
    whenScheduled(self, name, handler);
}
void ReniumPresent(id self, SEL name, id drawable) {
    if (wanted.load(std::memory_order_acquire)) See(self);
    present(self, name, drawable);
}
void ReniumPresentAt(id self, SEL name, id drawable, CFTimeInterval time) {
    if (wanted.load(std::memory_order_acquire)) See(self);
    presentAt(self, name, drawable, time);
}
void ReniumPresentAfter(id self, SEL name, id drawable, CFTimeInterval time) {
    if (wanted.load(std::memory_order_acquire)) See(self);
    presentAfter(self, name, drawable, time);
}

template <typename Fn>
void Replace(Class of, SEL name, Fn with, Fn& was) {
    const auto method = class_getInstanceMethod(of, name);
    if (!method) throw std::runtime_error("Metal hands over its pictures in another way");
    was = reinterpret_cast<Fn>(method_getImplementation(method));
    method_setImplementation(method, reinterpret_cast<IMP>(with));
}

void Hook(id<MTLDevice> device) {
    if (nextDrawable) return;
    id<MTLCommandQueue> queue = [device newCommandQueue];
    const auto of = object_getClass([queue commandBuffer]);
    [queue release];
    Replace(of, @selector(presentDrawable:atTime:), ReniumPresentAt, presentAt);
    Replace(of, @selector(presentDrawable:afterMinimumDuration:), ReniumPresentAfter, presentAfter);
    Replace(of, @selector(presentDrawable:), ReniumPresent, present);
    Replace(of, @selector(addScheduledHandler:), ReniumWhenScheduled, whenScheduled);
    Replace(CAMetalLayer.class, @selector(nextDrawable), ReniumNextDrawable, nextDrawable);
}

FilmHeader* Room(const std::string& name, std::size_t& bytes) {
    const int file = shm_open(name.c_str(), O_RDWR);
    if (file < 0) throw std::runtime_error("The memory for the pictures is not there");
    struct stat about{};
    void* start = MAP_FAILED;
    if (!fstat(file, &about) && about.st_size > static_cast<off_t>(kFilmPictures)) {
        bytes = static_cast<std::size_t>(about.st_size);
        start = mmap(nullptr, bytes, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    }
    close(file);
    if (start == MAP_FAILED) throw std::runtime_error("The memory for the pictures does not open");
    return static_cast<FilmHeader*>(start);
}
}

// Starts to hand pictures to the process `host` at most `fps` times a second, or
// what else `kind` asks for, or ends that without `fps`.
// `limit` is where Studio keeps its own, or nowhere.
void ReniumFilm(const std::string& name, double fps, int host, std::uint32_t kind, volatile std::int32_t* limit) {
    @autoreleasepool {
        if (!fps) {
            std::lock_guard lock(filmMutex);
            std::erase_if(films, [&](const auto& film) { return film->name == name; });
            wanted = opened != nil || !films.empty();
            return;
        }
        auto next = std::make_shared<Film>(fps, limit);
        next->name = name;
        next->whole = kind != kFilm;
        next->still = kind == kStill;
        next->header = Room(name, next->bytes);
        next->host = host;
        if (next->header->version != kFilmVersion || next->header->slots > kFilmSlots
            || kFilmPictures + next->header->slots * next->header->slot_bytes > next->bytes)
            throw std::runtime_error("This Studio still runs the recorder of another Renium: restart Studio");
        id<MTLDevice> device = [MTLCreateSystemDefaultDevice() autorelease];
        if (!device) throw std::runtime_error("Studio does not draw with Metal");
        next->Use(device);
        std::lock_guard lock(filmMutex);
        std::erase_if(films, [](const auto& film) { return !film->Running(); });
        if (kind == kFilm && std::ranges::any_of(films, [](const auto& film) { return !film->whole; }))
            throw std::runtime_error("This Studio is being recorded already");
        Hook(device);
        films.push_back(std::move(next));
        wanted = true;
    }
}
