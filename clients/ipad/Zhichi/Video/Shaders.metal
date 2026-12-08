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
    uint colorSpace;    // 0 = BT.709, 1 = BT.601
    float sharpness;    // 0.0 = off .. 1.0 = max CAS
    float chromaShiftX; // 0.0 for 4:4:4; +0.5/width for 4:2:0 LEFT chroma siting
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

    float2 uvCoord = tc + float2(u.chromaShiftX, 0.0);
    float2 uv = (uvTex.sample(s, uvCoord).rg - float2(128.0 / 255.0, 128.0 / 255.0)) * u.uvScale;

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

fragment float4 zhichiFragmentBGRA(VertexOut in [[stage_in]],
                                   texture2d<float> bgraTex [[texture(0)]],
                                   constant FragmentUniforms &u [[buffer(0)]]) {
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float2 tc = in.texCoord;
    float3 c = bgraTex.sample(s, tc).rgb;

    if (u.sharpness > 0.001) {
        const float3 lumaW = float3(0.2126, 0.7152, 0.0722);
        float ye = dot(c, lumaW);
        float yb = dot(bgraTex.sample(s, tc + float2(0.0, -u.texelSize.y)).rgb, lumaW);
        float yd = dot(bgraTex.sample(s, tc + float2(-u.texelSize.x, 0.0)).rgb, lumaW);
        float yf = dot(bgraTex.sample(s, tc + float2( u.texelSize.x, 0.0)).rgb, lumaW);
        float yh = dot(bgraTex.sample(s, tc + float2(0.0,  u.texelSize.y)).rgb, lumaW);

        float mn = min(min(min(yb, yd), min(yf, yh)), ye);
        float mx = max(max(max(yb, yd), max(yf, yh)), ye);

        float amp = sqrt(clamp(min(mn, 1.0 - mx) / max(mx, 1e-4), 0.0, 1.0));
        float sharp = saturate(u.sharpness);
        float peak = -1.0 / mix(8.0, 5.0, sharp);
        float w = amp * peak * sharp;
        float ySharp = saturate((ye + (yb + yd + yf + yh) * w) / (1.0 + 4.0 * w));
        c = saturate(c + float3(ySharp - ye));
    }
    return float4(c, 1.0);
}
