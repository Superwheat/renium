// A picture of the engine as NV12: BT.709 in its limited range, the color of
// two by two pixels as wide as decoders expect it, over the left one.
// renium_film_shader.h is this file, compiled by film_shader.py.
Texture2D<float4> picture : register(t0);
RWByteAddressBuffer planes : register(u0);
cbuffer Size : register(b0) { uint pitch; uint height; };

uint Luma(float3 color) {
    return (uint)(dot(color, float3(0.2126, 0.7152, 0.0722)) * 219.0 + 16.5);
}

float3 Wide(int2 at) {
    return picture.Load(int3(max(at.x - 1, 0), at.y, 0)).rgb + 2.0 * picture.Load(int3(at, 0)).rgb
        + picture.Load(int3(at.x + 1, at.y, 0)).rgb;
}

uint Chroma(int2 at) {
    const float3 color = (Wide(at) + Wide(at + int2(0, 1))) / 8.0;
    const float luma = dot(color, float3(0.2126, 0.7152, 0.0722));
    const float2 both = float2(color.b - luma, color.r - luma) / float2(1.8556, 1.5748) * 224.0 + 128.5;
    return (uint)both.x | (uint)both.y << 8;
}

[numthreads(8, 8, 1)]
void main(uint3 group : SV_DispatchThreadID) {
    const int2 at = int2(group.x * 4, group.y * 2);
    if ((uint)at.x >= pitch || (uint)at.y >= height) return;
    uint top = 0, bottom = 0;
    [unroll] for (int i = 0; i < 4; ++i) {
        top |= Luma(picture.Load(int3(at.x + i, at.y, 0)).rgb) << (8 * i);
        bottom |= Luma(picture.Load(int3(at.x + i, at.y + 1, 0)).rgb) << (8 * i);
    }
    planes.Store(at.y * pitch + at.x, top);
    planes.Store((at.y + 1) * pitch + at.x, bottom);
    planes.Store((height + group.y) * pitch + at.x, Chroma(at) | Chroma(at + int2(2, 0)) << 16);
}

// The same picture with all its colors, blue first.
[numthreads(8, 8, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    if (at.x * 4 >= pitch || at.y >= height) return;
    const uint3 color = (uint3)(saturate(picture.Load(int3(at.xy, 0)).bgr) * 255.0 + 0.5);
    planes.Store(at.y * pitch + at.x * 4, color.x | color.y << 8 | color.z << 16 | 0xff000000);
}
