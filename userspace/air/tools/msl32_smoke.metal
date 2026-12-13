// SPDX-License-Identifier: MIT
// MSL 3.2 offline compiler regression suite: SIMD-group & quad ops,
// global/threadgroup atomics & fences, bfloat16/half/i64 & math,
// extended textures/read_write/bindless argument buffers, and mesh/object entries.
#include <metal_stdlib>
using namespace metal;

kernel void msl32_simd_quad(
    device float *out_f [[buffer(0)]],
    device uint *out_u [[buffer(1)]],
    uint tid [[thread_position_in_grid]],
    uint lane [[thread_index_in_simdgroup]],
    uint sg_id [[simdgroup_index_in_threadgroup]],
    uint num_sg [[simdgroups_per_threadgroup]],
    uint sg_size [[threads_per_simdgroup]],
    uint qlane [[thread_index_in_quadgroup]],
    uint qg_id [[quadgroup_index_in_threadgroup]],
    uint num_qg [[quadgroups_per_threadgroup]])
{
    float v = out_f[tid];
    float s1 = simd_shuffle(v, (lane + 1) & 31);
    float s2 = simd_shuffle_down(v, 1);
    float s3 = simd_shuffle_up(v, 1);
    float s4 = simd_shuffle_xor(v, 1);
    float s5 = simd_broadcast(v, 0);
    float s6 = simd_broadcast_first(v);
    float r1 = simd_sum(v);
    float r2 = simd_min(v);
    float r3 = simd_max(v);
    float r4 = simd_prefix_inclusive_sum(v);
    float r5 = simd_prefix_exclusive_sum(v);
    float q1 = quad_shuffle(v, (qlane + 1) & 3);
    float q2 = quad_shuffle_down(v, 1);
    float q3 = quad_shuffle_up(v, 1);
    float q4 = quad_shuffle_xor(v, 1);
    float q5 = quad_broadcast(v, 0);

    uint u = out_u[tid];
    uint ru = simd_and(u) + simd_or(u) + simd_xor(u) + simd_min(u) + simd_max(u)
        + simd_sum(u) + simd_prefix_exclusive_sum(u) + simd_prefix_inclusive_sum(u);
    simd_vote vvote = simd_ballot(v > 0.0f);
    bool b1 = simd_any(v > 0.0f);
    bool b2 = simd_all(v > 0.0f);
    bool b3 = simd_is_first();

    out_f[tid] = s1 + s2 + s3 + s4 + s5 + s6 + r1 + r2 + r3 + r4 + r5 + q1 + q2 + q3 + q4 + q5;
    out_u[tid] = uint(simd_vote::vote_t(vvote)) + ru + uint(b1) + uint(b2) + uint(b3)
        + sg_id + num_sg + sg_size + qg_id + num_qg;
}

kernel void msl32_atomics(
    device atomic_uint *au [[buffer(0)]],
    device atomic_int *ai [[buffer(1)]],
    device atomic_float *af [[buffer(2)]],
    device atomic_ulong *aul [[buffer(3)]],
    device uint *out [[buffer(4)]],
    uint tid [[thread_position_in_grid]])
{
    threadgroup atomic_uint tg_u;
    uint a0 = atomic_load_explicit(&au[0], memory_order_relaxed);
    atomic_store_explicit(&au[1], tid, memory_order_relaxed);
    uint a1 = atomic_exchange_explicit(&au[2], tid, memory_order_relaxed);
    uint exp_u = 0;
    bool ok = atomic_compare_exchange_weak_explicit(
        &au[3], &exp_u, tid, memory_order_relaxed, memory_order_relaxed);
    uint a2 = atomic_fetch_add_explicit(&au[4], 1u, memory_order_relaxed);
    uint a3 = atomic_fetch_sub_explicit(&au[5], 1u, memory_order_relaxed);
    uint a4 = atomic_fetch_min_explicit(&au[6], tid, memory_order_relaxed);
    uint a5 = atomic_fetch_max_explicit(&au[7], tid, memory_order_relaxed);
    uint a6 = atomic_fetch_and_explicit(&au[8], tid, memory_order_relaxed);
    uint a7 = atomic_fetch_or_explicit(&au[9], tid, memory_order_relaxed);
    uint a8 = atomic_fetch_xor_explicit(&au[10], tid, memory_order_relaxed);
    int si = atomic_fetch_min_explicit(&ai[0], int(tid), memory_order_relaxed);
    int si2 = atomic_fetch_max_explicit(&ai[1], int(tid), memory_order_relaxed);
    float f1 = atomic_fetch_add_explicit(&af[0], 1.0f, memory_order_relaxed);
    float f2 = atomic_fetch_sub_explicit(&af[1], 1.0f, memory_order_relaxed);
    atomic_min_explicit(&aul[0], ulong(tid), memory_order_relaxed);
    atomic_max_explicit(&aul[1], ulong(tid), memory_order_relaxed);
    atomic_thread_fence(mem_flags::mem_device, memory_order_seq_cst, thread_scope_device);
    uint t1 = atomic_fetch_add_explicit(&tg_u, 1u, memory_order_relaxed);
    threadgroup_barrier(mem_flags::mem_threadgroup);
    out[tid] = a0 + a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + uint(ok) + uint(si) + uint(si2)
        + uint(f1 + f2) + t1;
}

kernel void msl32_bf16_math(
    device bfloat *bf_in [[buffer(0)]],
    device bfloat *bf_out [[buffer(1)]],
    device float *f_io [[buffer(2)]],
    device uint *u_io [[buffer(3)]],
    device long *i64_io [[buffer(4)]],
    device half *h_io [[buffer(5)]],
    uint tid [[thread_position_in_grid]])
{
    bfloat a = bf_in[tid];
    bfloat b = bf_in[tid + 1];
    bfloat c = a * b + bfloat(1.5f);
    bf_out[tid] = c;

    float x = f_io[tid];
    float y = sinh(x) + cosh(x) + tanh(x) + asinh(x) + acosh(x + 2.0f) + atanh(x * 0.5f);
    y += fma(x, 2.0f, 1.0f) + precise::fma(x, 3.0f, 1.0f);
    f_io[tid] = y + float(c);

    uint u = u_io[tid];
    uint u2 = clz(u) + ctz(u) + popcount(u) + reverse_bits(u)
        + extract_bits(u, 4u, 8u) + insert_bits(u, 0xFFu, 4u, 8u)
        + mulhi(u, 12345u) + addsat(u, 100u) + subsat(u, 100u);
    int s = int(u);
    u2 += uint(mulhi(s, -12345) + addsat(s, 100) + subsat(s, 100) + extract_bits(s, 4u, 8u));
    u_io[tid] = u2;

    long l = i64_io[tid];
    i64_io[tid] = mulhi(l, 7l) + (l / 3l) + (l % 5l) + clz(l) + ctz(l) + popcount(l);

    half h = h_io[tid];
    h_io[tid] = sin(h) + cos(h) + exp2(h) + log2(h) + fma(h, half(2.0h), half(1.0h));
}

struct Msl32ArgBuf {
    texture2d<float, access::sample> tex;
    sampler smp;
    device float *buf;
};

kernel void msl32_textures_bindless(
    texture2d_array<float, access::sample> t2da [[texture(0)]],
    texture3d<float, access::sample> t3d [[texture(1)]],
    texturecube<float, access::sample> tcube [[texture(2)]],
    depth2d<float, access::sample> d2d [[texture(3)]],
    texture2d_ms<float, access::read> tms [[texture(4)]],
    texture2d<float, access::read_write> trw [[texture(5)]],
    sampler s [[sampler(0)]],
    const device Msl32ArgBuf &args [[buffer(0)]],
    device float4 *out [[buffer(1)]],
    uint tid [[thread_position_in_grid]])
{
    float2 uv = float2(0.5f, 0.5f);
    float4 c0 = t2da.sample(s, uv, 1, level(0.0f));
    float4 c1 = t3d.sample(s, float3(0.5f, 0.5f, 0.5f), level(0.0f));
    float4 c2 = tcube.sample(s, float3(1.0f, 0.0f, 0.0f), level(0.0f));
    float cmp = d2d.sample_compare(s, uv, 0.5f, level(0.0f));
    float4 g0 = t2da.gather(s, uv, 1);
    float4 ms = tms.read(uint2(tid, 0), 0);
    float4 rw = trw.read(uint2(tid, 0));
    trw.write(rw + c0, uint2(tid, 0));
    uint q = t2da.get_array_size() + t3d.get_depth()
        + t2da.get_num_mip_levels() + tms.get_num_samples();
    float4 bindless = args.tex.sample(args.smp, uv, level(0.0f));
    out[tid] = c0 + c1 + c2 + float4(cmp) + g0 + ms + rw + bindless
        + float4(float(q)) + args.buf[tid];
}

fragment float4 msl32_frag_lod(
    texture2d<float, access::sample> t2d [[texture(0)]],
    depth2d<float, access::sample> d2d [[texture(1)]],
    sampler s [[sampler(0)]],
    float4 pos [[position]])
{
    float2 uv = pos.xy * 0.01f;
    float lod_c = t2d.calculate_clamped_lod(s, uv);
    float lod_u = t2d.calculate_unclamped_lod(s, uv);
    float4 g = t2d.gather(s, uv, int2(0), component::y);
    float cmp = d2d.sample_compare(s, uv, 0.5f);
    return g + float4(lod_c, lod_u, cmp, 1.0f);
}

struct Msl32Payload {
    float4 offset;
    uint count;
};

struct Msl32VOut {
    float4 pos [[position]];
    float2 uv [[user(uv)]];
};

struct Msl32POut {
    float4 color [[user(color)]];
};

using Msl32Mesh = metal::mesh<Msl32VOut, Msl32POut, 3, 1, topology::triangle>;

[[object]]
void msl32_object(
    object_data Msl32Payload &payload [[payload]],
    mesh_grid_properties mgp,
    constant float4 *in_off [[buffer(0)]],
    uint tid [[thread_position_in_grid]])
{
    if (tid == 0) {
        payload.offset = in_off[0];
        payload.count = 1;
        mgp.set_threadgroups_per_grid(uint3(1, 1, 1));
    }
}

[[mesh]]
void msl32_mesh(
    Msl32Mesh out_mesh,
    const object_data Msl32Payload &payload [[payload]],
    uint lid [[thread_index_in_threadgroup]])
{
    if (lid < 3) {
        Msl32VOut v;
        v.pos = payload.offset + float4(float(lid), 0.0f, 0.0f, 1.0f);
        v.uv = float2(float(lid), 0.0f);
        out_mesh.set_vertex(lid, v);
    }
    if (lid == 0) {
        out_mesh.set_index(0, 0);
        out_mesh.set_index(1, 1);
        out_mesh.set_index(2, 2);
        Msl32POut p;
        p.color = float4(1.0f, 0.0f, 0.0f, 1.0f);
        out_mesh.set_primitive(0, p);
        out_mesh.set_primitive_count(payload.count);
    }
}
