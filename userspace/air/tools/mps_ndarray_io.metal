// SPDX-License-Identifier: MIT
// Offline test fixture matching MPSNDArray's stitched prefix/postfix visible
// function ABI around MPSCore's read_f and write_f.

#include <metal_stdlib>
using namespace metal;

struct MPSNDArrayKernelParameters {
    uint dim[4];
    uint stride[4];
    uint pad[4];
    ulong longStride[4];
};

struct _MPSKernelInOut {
    device char* thread* buffers;
    ulong buffers_count;
    ulong tex2d_ptr;
    ulong tex2d_count;
    ulong tex2d_arr_ptr;
    ulong tex2d_arr_count;
    ulong tex_null;
};

struct ValueCoordSize {
    float val;
    uint4 coord;
    uint4 size;
};

extern "C" [[visible]] void mps_read_0(
    thread ValueCoordSize* out,
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint4 size);

extern "C" [[visible]] void mps_read_1(
    thread ValueCoordSize* out,
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint4 size);

extern "C" [[visible]] void mps_read_2(
    thread ValueCoordSize* out,
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint4 size);

extern "C" [[visible]] void mps_write_2(
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    thread const ValueCoordSize* vcs);

extern "C" [[visible]] float prefixPrimary_f(
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint refCount)
{
    (void)refCount;
    ValueCoordSize vcs;
    mps_read_0(&vcs, io, params, coord, uint4(0));
    return vcs.val;
}

extern "C" [[visible]] float prefixSecondary_f(
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint refCount)
{
    (void)refCount;
    ValueCoordSize vcs;
    mps_read_1(&vcs, io, params, coord, uint4(0));
    return vcs.val;
}

extern "C" [[visible]] float prefixTertiary_f(
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint refCount)
{
    (void)refCount;
    ValueCoordSize vcs;
    mps_read_2(&vcs, io, params, coord, uint4(0));
    return vcs.val;
}

extern "C" [[visible]] void postfixPrimary_f(
    thread const _MPSKernelInOut* io,
    constant MPSNDArrayKernelParameters* params,
    uint4 coord,
    uint refCount,
    float value)
{
    (void)refCount;
    ValueCoordSize vcs;
    vcs.val = value;
    vcs.coord = coord;
    vcs.size = uint4(0);
    mps_write_2(io, params, &vcs);
}
