#include <metal_stdlib>
using namespace metal;

struct VertexOut {
    float4 position [[position]];
    float2 texCoord;
};

struct RenderUniforms {
    float2 scale;
    float2 offset;
};

struct FragmentUniforms {
    float2 texelSize;
    float yOffset;
    float yScale;
    float uvScale;
    uint colorSpace; // 0 = BT.709, 1 = BT.601
    float sharpness; // 0.0 = off .. 1.0 = max CAS
    float _pad;
};

vertex VertexOut zhichiVertex(uint vertexID [[vertex_id]],
                              constant RenderUniforms &u [[buffer(0)]]) {
    const float2 pos[4] = {
        float2(-1.0, -1.0),
        float2( 1.0, -1.0),
        float2(-1.0,  1.0),
        float2( 1.0,  1.0),
    };
    const float2 uv[4] = {
        float2(0.0, 1.0),
        float2(1.0, 1.0),
        float2(0.0, 0.0),
        float2(1.0, 0.0),
    };
    VertexOut out;
    out.position = float4(pos[vertexID] * u.scale + u.offset, 0.0, 1.0);
    out.texCoord = uv[vertexID];
    return out;
}

fragment float4 zhichiFragmentNV12(VertexOut in [[stage_in]],
                                   texture2d<float> yTex [[texture(0)]],
                                   texture2d<float> uvTex [[texture(1)]],
                                   constant FragmentUniforms &u [[buffer(0)]]) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float2 tc = in.texCoord;
    float yRaw = yTex.sample(s, tc).r;
    float y = saturate((yRaw - u.yOffset) * u.yScale);

    // Luma-only 5-tap AMD FidelityFX CAS (Contrast Adaptive Sharpening):
    // restores crisp game detail softened by non-integer scaling & compression
    // without amplifying 4:2:0 chroma block artifacts or ringing edges.
    if (u.sharpness > 0.001) {
        float yb = saturate((yTex.sample(s, tc + float2(0.0, -u.texelSize.y)).r - u.yOffset) * u.yScale);
        float yd = saturate((yTex.sample(s, tc + float2(-u.texelSize.x, 0.0)).r - u.yOffset) * u.yScale);
        float yf = saturate((yTex.sample(s, tc + float2( u.texelSize.x, 0.0)).r - u.yOffset) * u.yScale);
        float yh = saturate((yTex.sample(s, tc + float2(0.0,  u.texelSize.y)).r - u.yOffset) * u.yScale);

        float mn = min(min(min(yb, yd), min(yf, yh)), y);
        float mx = max(max(max(yb, yd), max(yf, yh)), y);

        float amp = sqrt(clamp(min(mn, 1.0 - mx) / max(mx, 1e-4), 0.0, 1.0));
        float sharp = saturate(u.sharpness);
        float peak = -1.0 / mix(8.0, 5.0, sharp);
        float w = amp * peak * sharp;
        y = saturate((y + (yb + yd + yf + yh) * w) / (1.0 + 4.0 * w));
    }

    float2 uv = (uvTex.sample(s, tc).rg - float2(128.0 / 255.0)) * u.uvScale;

    float3 rgb;
    if (u.colorSpace == 1u) {
        // BT.601 YUV -> RGB
        rgb = float3(
            y + 1.402 * uv.y,
            y - 0.344136 * uv.x - 0.714136 * uv.y,
            y + 1.772 * uv.x
        );
    } else {
        // BT.709 YUV -> RGB
        rgb = float3(
            y + 1.5748 * uv.y,
            y - 0.187324 * uv.x - 0.468124 * uv.y,
            y + 1.8556 * uv.x
        );
    }
    return float4(saturate(rgb), 1.0);
}
