// SPDX-License-Identifier: MIT
#include <metal_stdlib>
using namespace metal;

struct VertexInput {
    float4 position [[attribute(3)]];
    half2 shift [[attribute(7)]];
};

vertex float4 vertex_fetch(VertexInput input [[stage_in]]) {
    return input.position + float4(float2(input.shift), 0, 0);
}
