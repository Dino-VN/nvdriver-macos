// SPDX-License-Identifier: MIT
#include <metal_stdlib>
using namespace metal;

fragment float4 builtin_fragment(float4 p [[position]]) {
    if (any(p < 0.0f) || all(p > 256.0f))
        discard_fragment();
    float4 t = smoothstep(0.0f, 1.0f, fract(p));
    return mix(saturate(p), clamp(p, 0.1f, 0.8f), t) +
           step(t, p) * (dfdx(p) + dfdy(p) + fwidth(p));
}

fragment float4 builtin_math(float4 p [[position]]) {
    float4 q = p.wxyz;
    float4 a = normalize(p) * length(q) + distance(p, q);
    float4 b = float4(cross(p.xyz, q.xyz), dot(p, q));
    float4 c = atan2(p, q) + tan(q) + sign(p) + powr(abs(p), q);
    float4 d = fma(sin(p), cos(q), rsqrt(abs(q))) + pow(p, q) + exp2(p) + log2(q);
    return select(a + b, c + d, isnan(p) | isinf(q) | isfinite(a) | isnormal(b));
}

fragment float4 builtin_pack(float4 p [[position]]) {
    uint u = pack_float_to_unorm4x8(p);
    uint s = pack_float_to_snorm4x8(p.yzwx);
    uint u2 = pack_float_to_unorm2x16(p.xy);
    uint s2 = pack_float_to_snorm2x16(p.zw);
    return unpack_unorm4x8_to_float(u) + unpack_snorm4x8_to_float(s) +
           float4(unpack_unorm2x16_to_float(u2), unpack_snorm2x16_to_float(s2)) +
           float4(half4(p));
}

fragment float4 builtin_half(float4 p [[position]]) {
    half4 x = half4(p);
    half4 y = unpack_unorm4x8_to_half(as_type<uint>(p.x));
    half3 w = half3(p.xyz > 0.0f);
    half peak = max3(x.x, x.y, x.z);
    return float4(half4(mix(x.xyz, y.xyz, w), bool(p.w) ? peak : y.w));
}

fragment float4 switch_fragment(float4 p [[position]], constant uchar &mode [[buffer(0)]]) {
    float4 v;
    switch (mode) {
        case 0: v = -p; break;
        case 2: case 7: v = p.wzyx; break;
        case 42: v = p + 2.0f; break;
        case 255: v = p * p; break;
        default: v = p - 1.0f; break;
    }
    return v * p;
}
