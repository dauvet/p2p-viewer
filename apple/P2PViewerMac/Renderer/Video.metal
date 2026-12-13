#include <metal_stdlib>
using namespace metal;

struct Raster {
    float4 position [[position]];
    float2 uv;
};

vertex Raster screen(uint i [[vertex_id]]) {
    float2 uv = float2((i << 1) & 2, i & 2);
    return { float4(uv * float2(2, -2) + float2(-1, 1), 0, 1), uv };
}

fragment float4 videoRGB(Raster in [[stage_in]], texture2d<float> y [[texture(0)]],
                         texture2d<float> uv [[texture(1)]], constant uint &sd [[buffer(0)]],
                         constant int4 &pointer [[buffer(1)]],
                         texture2d<float, access::read> bitmap [[texture(2)]]) {
    constexpr sampler linearClamp(filter::linear, address::clamp_to_edge);
    float luma = (255 * y.sample(linearClamp, in.uv).r - 16) / 219;
    float2 cbcr = (255 * uv.sample(linearClamp, in.uv).rg - 128) / 224;
    float3 red = sd ? float3(1.402, -0.714136, 0) : float3(1.5748, -0.468124, 0);
    float3 blue = sd ? float3(0, -0.344136, 1.772) : float3(0, -0.187324, 1.8556);
    float3 rgb = saturate(luma + red * cbcr.y + blue * cbcr.x);
    if (pointer.z != 0) {
        float2 origin = float2(pointer.xy);
        float2 p = in.uv * float2(y.get_width(), y.get_height()) - origin;
        if (all(p >= 0.0f) && all(p < float2(bitmap.get_width(), bitmap.get_height()))) {
            float4 pixel = bitmap.read(uint2(p));
            if (pointer.z == 1) {
                rgb = mix(rgb, pixel.rgb, pixel.a);
            } else if (pixel.a > 0.5f) {
                uint3 screenBits = uint3(round(rgb * 255.0f));
                uint3 maskBits = uint3(round(pixel.rgb * 255.0f));
                rgb = float3(screenBits ^ maskBits) / 255.0f;
            } else {
                rgb = pixel.rgb;
            }
        }
    }
    return float4(rgb, 1);
}
