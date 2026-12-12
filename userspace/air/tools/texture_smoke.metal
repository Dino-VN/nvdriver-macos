// SPDX-License-Identifier: MIT
#include <metal_stdlib>
using namespace metal;

kernel void texture_compute(texture2d<float, access::read> input [[texture(2)]],
                            texture2d<float> a [[texture(1)]],
                            texture2d<float> b [[texture(15)]],
                            texture2d<float, access::write> output [[texture(0)]],
                            sampler pixel [[sampler(15)]], sampler normalized [[sampler(3)]],
                            uint2 xy [[thread_position_in_grid]]) {
    uint2 size(input.get_width(), input.get_height());
    if (xy.x < size.x && xy.y < size.y) {
        float2 p = float2(xy) + 0.5f;
        output.write(input.read(xy) + a.sample(pixel, p) +
                     b.sample(normalized, p / float2(size), level(1.0f)), xy);
    }
}

fragment float4 texture_fragment(texture2d<float> a [[texture(7)]],
                                 texture2d<float> b [[texture(3)]],
                                 sampler s [[sampler(2)]], sampler t [[sampler(12)]],
                                 float4 pos [[position]]) {
    return a.sample(s, pos.xy) + b.sample(t, pos.xy / float2(b.get_width(), b.get_height()));
}
