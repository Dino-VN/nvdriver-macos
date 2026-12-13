/* SPDX-License-Identifier: MIT
 *
 * Turing TU106 GPFIFO pushbuffer encoder & decoder.
 *
 * Directly includes Mesa 26.3.1 MIT Nouveau class headers (`clc46f.h`,
 * `clc56f.h`, `clc5c0.h`, `clc5b5.h`, `drf.h`) and verifies every method ID
 * and bitfield constant at compile time.
 */

#include "nvd_pushbuf.h"
#include "nvd_metal_backend.h"

#include <math.h>
#include <string.h>

#include "nouveau/headers/drf.h"
#include "nouveau/headers/nvidia/classes/cl9097tex.h"
#include "nouveau/headers/nvidia/classes/cla097tex.h"
#include "nouveau/headers/nvidia/classes/clb197tex.h"
#include "nouveau/headers/nvidia/classes/clc46f.h"
#include "nouveau/headers/nvidia/classes/clc56f.h"
#include "nouveau/headers/nvidia/classes/clc5b5.h"
#include "nouveau/headers/nvidia/classes/clc5c0.h"
#include "nouveau/headers/nvidia/classes/clc597.h"

/* Compile-time verification against Mesa Nouveau class headers. */
_Static_assert(NVD_CLASS_TURING_GPFIFO_A == TURING_CHANNEL_GPFIFO_A, "C46F class mismatch");
_Static_assert(NVD_CLASS_AMPERE_GPFIFO_A == AMPERE_CHANNEL_GPFIFO_A, "C56F class mismatch");
_Static_assert(NVD_CLASS_TURING_DMA_COPY_A == TURING_DMA_COPY_A, "C5B5 class mismatch");
_Static_assert(NVD_CLASS_TURING_COMPUTE_A == TURING_COMPUTE_A, "C5C0 class mismatch");
_Static_assert(NVD_CLASS_TURING_3D_A == TURING_A, "C597 class mismatch");

_Static_assert(NVD_PB_OP_INC == NVC56F_DMA_INCR_OPCODE_VALUE, "INC opcode mismatch");
_Static_assert(NVD_PB_OP_NON_INC == NVC56F_DMA_NONINCR_OPCODE_VALUE, "NON_INC opcode mismatch");
_Static_assert(NVD_PB_OP_IMMD == NVC56F_DMA_IMMD_OPCODE_VALUE, "IMMD opcode mismatch");
_Static_assert(NVD_PB_OP_ONE_INC == NVC56F_DMA_ONEINCR_OPCODE_VALUE, "ONE_INC opcode mismatch");

_Static_assert(NVD_MTHD_SET_OBJECT == NVC46F_SET_OBJECT &&
                   NVD_MTHD_SET_OBJECT == NVC56F_SET_OBJECT &&
                   NVD_MTHD_SET_OBJECT == NVC5C0_SET_OBJECT,
               "SET_OBJECT mismatch");
_Static_assert(NVD_MTHD_C56F_SEM_ADDR_LO == NVC46F_SEM_ADDR_LO &&
                   NVD_MTHD_C56F_SEM_ADDR_LO == NVC56F_SEM_ADDR_LO,
               "SEM_ADDR_LO mismatch");
_Static_assert(NVD_MTHD_C56F_SEM_ADDR_HI == NVC46F_SEM_ADDR_HI &&
                   NVD_MTHD_C56F_SEM_ADDR_HI == NVC56F_SEM_ADDR_HI,
               "SEM_ADDR_HI mismatch");
_Static_assert(NVD_MTHD_C56F_SEM_PAYLOAD_LO == NVC46F_SEM_PAYLOAD_LO &&
                   NVD_MTHD_C56F_SEM_PAYLOAD_LO == NVC56F_SEM_PAYLOAD_LO,
               "SEM_PAYLOAD_LO mismatch");
_Static_assert(NVD_MTHD_C56F_SEM_PAYLOAD_HI == NVC46F_SEM_PAYLOAD_HI &&
                   NVD_MTHD_C56F_SEM_PAYLOAD_HI == NVC56F_SEM_PAYLOAD_HI,
               "SEM_PAYLOAD_HI mismatch");
_Static_assert(NVD_MTHD_C56F_SEM_EXECUTE == NVC46F_SEM_EXECUTE &&
                   NVD_MTHD_C56F_SEM_EXECUTE == NVC56F_SEM_EXECUTE,
               "SEM_EXECUTE mismatch");
_Static_assert(NVD_MTHD_C56F_WFI == NVC46F_WFI && NVD_MTHD_C56F_WFI == NVC56F_WFI,
               "WFI mismatch");

_Static_assert(NVD_MTHD_C5C0_WAIT_FOR_IDLE == NVC5C0_WAIT_FOR_IDLE, "C5C0 WFI mismatch");
_Static_assert(NVD_MTHD_C5C0_INVALIDATE_SHADER_CACHES == NVC5C0_INVALIDATE_SHADER_CACHES,
               "C5C0 INVALIDATE_SHADER_CACHES mismatch");
_Static_assert(NVD_MTHD_C5C0_SET_SHADER_SHARED_MEM_WIN_A == NVC5C0_SET_SHADER_SHARED_MEMORY_WINDOW_A,
               "C5C0 SHARED_MEM_WIN_A mismatch");
_Static_assert(NVD_MTHD_C5C0_SET_SHADER_SHARED_MEM_WIN_B == NVC5C0_SET_SHADER_SHARED_MEMORY_WINDOW_B,
               "C5C0 SHARED_MEM_WIN_B mismatch");
_Static_assert(NVD_MTHD_C5C0_SEND_PCAS_A == NVC5C0_SEND_PCAS_A, "C5C0 SEND_PCAS_A mismatch");
_Static_assert(NVD_MTHD_C5C0_SEND_SIGNALING_PCAS_B == NVC5C0_SEND_SIGNALING_PCAS_B,
               "C5C0 SEND_SIGNALING_PCAS_B mismatch");
_Static_assert(NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_WIN_A == NVC5C0_SET_SHADER_LOCAL_MEMORY_WINDOW_A,
               "C5C0 LOCAL_MEM_WIN_A mismatch");
_Static_assert(NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_WIN_B == NVC5C0_SET_SHADER_LOCAL_MEMORY_WINDOW_B,
               "C5C0 LOCAL_MEM_WIN_B mismatch");

_Static_assert(NVD_MTHD_C5B5_LAUNCH_DMA == NVC5B5_LAUNCH_DMA, "C5B5 LAUNCH_DMA mismatch");
_Static_assert(NVD_MTHD_C5B5_OFFSET_IN_UPPER == NVC5B5_OFFSET_IN_UPPER, "C5B5 OFFSET_IN_UPPER mismatch");
_Static_assert(NVD_MTHD_C5B5_OFFSET_IN_LOWER == NVC5B5_OFFSET_IN_LOWER, "C5B5 OFFSET_IN_LOWER mismatch");
_Static_assert(NVD_MTHD_C5B5_OFFSET_OUT_UPPER == NVC5B5_OFFSET_OUT_UPPER, "C5B5 OFFSET_OUT_UPPER mismatch");
_Static_assert(NVD_MTHD_C5B5_OFFSET_OUT_LOWER == NVC5B5_OFFSET_OUT_LOWER, "C5B5 OFFSET_OUT_LOWER mismatch");
_Static_assert(NVD_MTHD_C5B5_PITCH_IN == NVC5B5_PITCH_IN, "C5B5 PITCH_IN mismatch");
_Static_assert(NVD_MTHD_C5B5_PITCH_OUT == NVC5B5_PITCH_OUT, "C5B5 PITCH_OUT mismatch");
_Static_assert(NVD_MTHD_C5B5_LINE_LENGTH_IN == NVC5B5_LINE_LENGTH_IN, "C5B5 LINE_LENGTH_IN mismatch");
_Static_assert(NVD_MTHD_C5B5_LINE_COUNT == NVC5B5_LINE_COUNT, "C5B5 LINE_COUNT mismatch");
_Static_assert(NVD_MTHD_C5B5_SET_REMAP_CONST_A == NVC5B5_SET_REMAP_CONST_A, "C5B5 REMAP_CONST_A mismatch");
_Static_assert(NVD_MTHD_C5B5_SET_REMAP_CONST_B == NVC5B5_SET_REMAP_CONST_B, "C5B5 REMAP_CONST_B mismatch");
_Static_assert(NVD_MTHD_C5B5_SET_REMAP_COMPONENTS == NVC5B5_SET_REMAP_COMPONENTS, "C5B5 REMAP_COMPONENTS mismatch");

/* Compile-time layout assertions for contiguous C597 incrementing packets. */
_Static_assert(NVC597_SET_ZT_B == NVC597_SET_ZT_A + 4 &&
                   NVC597_SET_ZT_FORMAT == NVC597_SET_ZT_A + 8 &&
                   NVC597_SET_ZT_BLOCK_SIZE == NVC597_SET_ZT_A + 12 &&
                   NVC597_SET_ZT_ARRAY_PITCH == NVC597_SET_ZT_A + 16,
               "C597 ZT contiguous block mismatch");
_Static_assert(NVC597_SET_ZT_SIZE_B == NVC597_SET_ZT_SIZE_A + 4 &&
                   NVC597_SET_ZT_SIZE_C == NVC597_SET_ZT_SIZE_A + 8,
               "C597 ZT_SIZE contiguous block mismatch");
_Static_assert(NVC597_SET_STENCIL_OP_ZFAIL == NVC597_SET_STENCIL_OP_FAIL + 4 &&
                   NVC597_SET_STENCIL_OP_ZPASS == NVC597_SET_STENCIL_OP_FAIL + 8 &&
                   NVC597_SET_STENCIL_FUNC == NVC597_SET_STENCIL_OP_FAIL + 12,
               "C597 front stencil contiguous block mismatch");
_Static_assert(NVC597_SET_BACK_STENCIL_OP_ZFAIL == NVC597_SET_BACK_STENCIL_OP_FAIL + 4 &&
                   NVC597_SET_BACK_STENCIL_OP_ZPASS == NVC597_SET_BACK_STENCIL_OP_FAIL + 8 &&
                   NVC597_SET_BACK_STENCIL_FUNC == NVC597_SET_BACK_STENCIL_OP_FAIL + 12,
               "C597 back stencil contiguous block mismatch");
_Static_assert(NVC597_SET_REPORT_SEMAPHORE_B == NVC597_SET_REPORT_SEMAPHORE_A + 4 &&
                   NVC597_SET_REPORT_SEMAPHORE_C == NVC597_SET_REPORT_SEMAPHORE_A + 8 &&
                   NVC597_SET_REPORT_SEMAPHORE_D == NVC597_SET_REPORT_SEMAPHORE_A + 12,
               "C597 REPORT_SEMAPHORE contiguous block mismatch");

/* Single-line copy chunk cap matching Mesa nvk_cmd_copy.c:392 (128 KiB). */
#define NVD_COPY_CHUNK_BYTES (1ULL << 17)

uint32_t
nvd_pb_hdr_inc(uint32_t subch, uint32_t method_bytes, uint16_t count)
{
    return (uint32_t)(NVDEF(NVC56F, DMA_INCR, OPCODE, VALUE) |
                      NVVAL(NVC56F, DMA_INCR, COUNT, count) |
                      NVVAL(NVC56F, DMA_INCR, SUBCHANNEL, subch) |
                      NVVAL(NVC56F, DMA_INCR, ADDRESS, method_bytes >> 2));
}

uint32_t
nvd_pb_hdr_non_inc(uint32_t subch, uint32_t method_bytes, uint16_t count)
{
    return (uint32_t)(NVDEF(NVC56F, DMA_NONINCR, OPCODE, VALUE) |
                      NVVAL(NVC56F, DMA_NONINCR, COUNT, count) |
                      NVVAL(NVC56F, DMA_NONINCR, SUBCHANNEL, subch) |
                      NVVAL(NVC56F, DMA_NONINCR, ADDRESS, method_bytes >> 2));
}

uint32_t
nvd_pb_hdr_immd(uint32_t subch, uint32_t method_bytes, uint16_t imm13)
{
    return (uint32_t)(NVDEF(NVC56F, DMA_IMMD, OPCODE, VALUE) |
                      NVVAL(NVC56F, DMA_IMMD, DATA, imm13) |
                      NVVAL(NVC56F, DMA_IMMD, SUBCHANNEL, subch) |
                      NVVAL(NVC56F, DMA_IMMD, ADDRESS, method_bytes >> 2));
}

uint32_t
nvd_pb_hdr_one_inc(uint32_t subch, uint32_t method_bytes, uint16_t count)
{
    return (uint32_t)(NVDEF(NVC56F, DMA_ONEINCR, OPCODE, VALUE) |
                      NVVAL(NVC56F, DMA_ONEINCR, COUNT, count) |
                      NVVAL(NVC56F, DMA_ONEINCR, SUBCHANNEL, subch) |
                      NVVAL(NVC56F, DMA_ONEINCR, ADDRESS, method_bytes >> 2));
}

nvd_pb_hdr_decoded_t
nvd_pb_hdr_decode(uint32_t hdr)
{
    nvd_pb_hdr_decoded_t d;
    d.op = (uint32_t)NVVAL_GET(hdr, NVC56F, DMA, SEC_OP);
    d.count_or_imm = (uint32_t)NVVAL_GET(hdr, NVC56F, DMA, METHOD_COUNT);
    d.subch = (uint32_t)NVVAL_GET(hdr, NVC56F, DMA, METHOD_SUBCHANNEL);
    d.method = (uint32_t)(NVVAL_GET(hdr, NVC56F, DMA, METHOD_ADDRESS) << 2);
    return d;
}

uint64_t
nvd_gpfifo_entry_encode(uint64_t pb_gpu_va, uint32_t num_dwords, bool sync_wait)
{
    uint32_t gp0 = (uint32_t)(NVDEF(NVC56F, GP_ENTRY0, FETCH, UNCONDITIONAL) |
                              NVVAL(NVC56F, GP_ENTRY0, GET, (pb_gpu_va & 0xFFFFFFFFULL) >> 2));
    uint32_t gp1 = (uint32_t)(NVVAL(NVC56F, GP_ENTRY1, GET_HI, (pb_gpu_va >> 32) & 0xFFULL) |
                              NVDEF(NVC56F, GP_ENTRY1, LEVEL, MAIN) |
                              NVVAL(NVC56F, GP_ENTRY1, LENGTH, num_dwords) |
                              (sync_wait ? NVDEF(NVC56F, GP_ENTRY1, SYNC, WAIT)
                                         : NVDEF(NVC56F, GP_ENTRY1, SYNC, PROCEED)));
    return (uint64_t)gp0 | ((uint64_t)gp1 << 32);
}

void
nvd_gpfifo_entry_decode(uint64_t entry,
                        uint64_t *out_pb_gpu_va,
                        uint32_t *out_num_dwords,
                        bool *out_sync_wait)
{
    uint32_t gp0 = (uint32_t)(entry & 0xFFFFFFFFULL);
    uint32_t gp1 = (uint32_t)(entry >> 32);
    uint64_t lo = (uint64_t)(NVVAL_GET(gp0, NVC56F, GP_ENTRY0, GET) << 2);
    uint64_t hi = (uint64_t)NVVAL_GET(gp1, NVC56F, GP_ENTRY1, GET_HI);
    if (out_pb_gpu_va)
        *out_pb_gpu_va = lo | (hi << 32);
    if (out_num_dwords)
        *out_num_dwords = (uint32_t)NVVAL_GET(gp1, NVC56F, GP_ENTRY1, LENGTH);
    if (out_sync_wait)
        *out_sync_wait = NVVAL_GET(gp1, NVC56F, GP_ENTRY1, SYNC) == NVC56F_GP_ENTRY1_SYNC_WAIT;
}

void
nvd_pushbuf_init(nvd_pushbuf_t *pb, uint32_t *words, size_t capacity_dwords)
{
    if (!pb)
        return;
    pb->words = words;
    pb->count = 0;
    pb->capacity = capacity_dwords;
    pb->overflowed = false;
}

static bool
emit_3d_target(nvd_pushbuf_t *pb, uint64_t va, uint32_t width,
                        uint32_t height, uint32_t pitch, uint32_t pixel_format,
                        const float color[4])
{
    /* Mesa nvk_cmd_draw.c: linear render targets require 128-byte-aligned
     * base and pitch. In PITCH layout WIDTH is row pitch in bytes. */
    uint32_t format = nvd_nil_color_target(pixel_format);
    if (!format || !pb || !va || va >= (1ULL << 40) || (va & 127) ||
        !width || !height || width > 16384 || height > 16384 ||
        pitch < width * nvd_linear_texel_bytes(pixel_format) || pitch >= (1U << 28) || (pitch & 127))
        return false;
    if (va + (uint64_t)pitch * height > (1ULL << 40))
        return false;
    const size_t needed = 2 + 2 + 3 + 8 * 12 + 4 + 2 + 3 + 5 + 2 + 2;
    if (!pb->words || pb->overflowed || pb->count > pb->capacity || needed > pb->capacity - pb->count)
        return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_OBJECT, TURING_A)) return false;
    // nvk_cmd_draw.c::nvk_push_draw_state_init / rendering state: a fresh GR
    // context must enable rendering and set the surface extent explicitly.
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_RENDER_ENABLE_C,
            NVDEF(NVC597, SET_RENDER_ENABLE_C, MODE, TRUE))) return false;
    uint32_t surface_clip[2] = {width << 16, height << 16};
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_SURFACE_CLIP_HORIZONTAL, surface_clip, 2)) return false;
    for (unsigned i = 0; i < 8; i++) {
        uint32_t rt[9] = {
            i ? 0 : va >> 32, i ? 0 : (uint32_t)va,
            i ? 64 : pitch, i ? 0 : height,
            i ? NVC597_SET_COLOR_TARGET_FORMAT_V_DISABLED : format,
            NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, LAYOUT, PITCH),
            1, 0, 0
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_COLOR_TARGET_A(i), rt, 9)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_COLOR_COMPRESSION(i),
                NVDEF(NVC597, SET_COLOR_COMPRESSION, ENABLE, FALSE))) return false;
    }
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_SINGLE_CT_WRITE_CONTROL, 1)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CT_WRITE(0), 0x1111)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CT_SELECT, 1)) return false;
    if (!color) return true;
    uint32_t rect[2] = {width << 16, height << 16};
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_CLEAR_RECT_HORIZONTAL, rect, 2)) return false;
    uint32_t rgba[4];
    memcpy(rgba, color, sizeof(rgba));
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_COLOR_CLEAR_VALUE(0), rgba, 4)) return false;
    /* nvk_cmd_clear.c: use the clear rectangle, independently of scissor and
     * viewport; unorm targets take float bit patterns, not packed RGBA bytes. */
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CLEAR_SURFACE_CONTROL,
                         NVDEF(NVC597, SET_CLEAR_SURFACE_CONTROL, USE_CLEAR_RECT, TRUE))) return false;
    return nvd_pushbuf_mthd1(pb, 0, NVC597_CLEAR_SURFACE,
        NVDEF(NVC597, CLEAR_SURFACE, R_ENABLE, TRUE) |
        NVDEF(NVC597, CLEAR_SURFACE, G_ENABLE, TRUE) |
        NVDEF(NVC597, CLEAR_SURFACE, B_ENABLE, TRUE) |
        NVDEF(NVC597, CLEAR_SURFACE, A_ENABLE, TRUE));
}

bool
nvd_pushbuf_emit_3d_clear(nvd_pushbuf_t *pb, uint64_t va, uint32_t width,
                        uint32_t height, uint32_t pitch, uint32_t pixel_format, const float color[4])
{
    return color && emit_3d_target(pb, va, width, height, pitch, pixel_format, color);
}

static uint32_t float_bits(float value) { uint32_t bits; memcpy(&bits, &value, 4); return bits; }

/* Fixed-point pack helpers matching Mesa nvk_sampler.c:30-50 (8 fractional bits). */
static uint32_t
pack_ufixed_4_8(float v)
{
    if (isnan(v) || v <= 0.0f) return 0;
    const float max_v = 4095.0f / 256.0f;
    if (v >= max_v) return 0xFFFU;
    return (uint32_t)lroundf(v * 256.0f) & 0xFFFU;
}

static uint32_t
pack_sfixed_5_8(float v)
{
    if (isnan(v)) return 0;
    const float min_v = -16.0f;
    const float max_v = 4095.0f / 256.0f;
    if (v <= min_v) return (uint32_t)(-4096) & 0x1FFFU;
    if (v >= max_v) return 0x0FFFU;
    return (uint32_t)((int32_t)lroundf(v * 256.0f)) & 0x1FFFU;
}

/* Complete Turing TSC sampler descriptor encoder (Mesa nvk_sampler.c:130-290,
 * cl9097tex.h, cla097tex.h, clb197tex.h). */
bool
nvd_encode_sampler_ex(const nvd_sampler_desc_ex_t *sampler, uint32_t words[8])
{
    if (!sampler || !words || !sampler->max_anisotropy || sampler->max_anisotropy > 16)
        return false;
    if (isnan(sampler->lod_min_clamp) || isnan(sampler->lod_max_clamp) || isnan(sampler->lod_bias) ||
        sampler->lod_min_clamp < 0.0f || sampler->lod_max_clamp < 0.0f)
        return false;

    static const uint32_t addr_modes[] = {
        [NVD_SAMPLER_EX_CLAMP_TO_EDGE]        = NV9097_TEXSAMP0_ADDRESS_U_CLAMP_TO_EDGE,
        [NVD_SAMPLER_EX_MIRROR_CLAMP_TO_EDGE] = NV9097_TEXSAMP0_ADDRESS_U_MIRROR_ONCE_CLAMP_TO_EDGE,
        [NVD_SAMPLER_EX_REPEAT]               = NV9097_TEXSAMP0_ADDRESS_U_WRAP,
        [NVD_SAMPLER_EX_MIRROR_REPEAT]        = NV9097_TEXSAMP0_ADDRESS_U_MIRROR,
        [NVD_SAMPLER_EX_CLAMP_TO_ZERO]        = NV9097_TEXSAMP0_ADDRESS_U_BORDER,
        [NVD_SAMPLER_EX_CLAMP_TO_BORDER]      = NV9097_TEXSAMP0_ADDRESS_U_BORDER,
    };
    bool any_clamp_zero = false, any_clamp_border = false;
    for (unsigned axis = 0; axis < 3; axis++) {
        if ((unsigned)sampler->address[axis] >= sizeof(addr_modes) / sizeof(addr_modes[0]))
            return false;
        if (sampler->address[axis] == NVD_SAMPLER_EX_CLAMP_TO_ZERO) any_clamp_zero = true;
        if (sampler->address[axis] == NVD_SAMPLER_EX_CLAMP_TO_BORDER) any_clamp_border = true;
    }

    static const uint32_t mip_modes[] = {
        [NVD_MIP_FILTER_NONE]    = NV9097_TEXSAMP1_MIP_FILTER_MIP_NONE,
        [NVD_MIP_FILTER_NEAREST] = NV9097_TEXSAMP1_MIP_FILTER_MIP_POINT,
        [NVD_MIP_FILTER_LINEAR]  = NV9097_TEXSAMP1_MIP_FILTER_MIP_LINEAR,
    };
    if ((unsigned)sampler->mip_filter >= sizeof(mip_modes) / sizeof(mip_modes[0]))
        return false;

    static const uint32_t cmp_ops[] = {
        [NVD_CMP_NEVER]         = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_NEVER,
        [NVD_CMP_LESS]          = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_LESS,
        [NVD_CMP_EQUAL]         = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_EQUAL,
        [NVD_CMP_LESS_EQUAL]    = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_LEQUAL,
        [NVD_CMP_GREATER]       = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_GREATER,
        [NVD_CMP_NOT_EQUAL]     = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_NOTEQUAL,
        [NVD_CMP_GREATER_EQUAL] = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_GEQUAL,
        [NVD_CMP_ALWAYS]        = NV9097_TEXSAMP0_DEPTH_COMPARE_FUNC_ZC_ALWAYS,
    };
    if (sampler->compare_enable && (unsigned)sampler->compare_func >= sizeof(cmp_ops) / sizeof(cmp_ops[0]))
        return false;

    static const uint32_t red_modes[] = {
        [NVD_REDUCTION_WEIGHTED_AVG] = NVB197_TEXSAMP1_REDUCTION_FILTER_RED_NONE,
        [NVD_REDUCTION_MINIMUM]      = NVB197_TEXSAMP1_REDUCTION_FILTER_RED_MINIMUM,
        [NVD_REDUCTION_MAXIMUM]      = NVB197_TEXSAMP1_REDUCTION_FILTER_RED_MAXIMUM,
    };
    if ((unsigned)sampler->reduction_mode >= sizeof(red_modes) / sizeof(red_modes[0]))
        return false;

    if ((unsigned)sampler->border_color > NVD_BORDER_OPAQUE_WHITE)
        return false;

    /* nvk_sampler.c::vk_to_9097_max_anisotropy and vk_to_9097_trilin_opt. */
    const uint32_t ratio = sampler->max_anisotropy;
    const uint32_t aniso = ratio == 16 ? NV9097_TEXSAMP0_MAX_ANISOTROPY_ANISO_16_TO_1 :
        ratio >= 12 ? NV9097_TEXSAMP0_MAX_ANISOTROPY_ANISO_12_TO_1 : ratio / 2;
    const uint32_t trilinear = ratio >= 12 ? 0 : ratio >= 4 ? 6 : ratio >= 2 ? 4 : 0;
    const uint32_t min_filter = !sampler->min_linear ? NV9097_TEXSAMP1_MIN_FILTER_MIN_POINT :
        ratio > 1 ? NV9097_TEXSAMP1_MIN_FILTER_MIN_ANISO : NV9097_TEXSAMP1_MIN_FILTER_MIN_LINEAR;

    memset(words, 0, 8 * sizeof(*words));
    words[0] = NVVAL(NV9097, TEXSAMP0, ADDRESS_U, addr_modes[sampler->address[0]]) |
        NVVAL(NV9097, TEXSAMP0, ADDRESS_V, addr_modes[sampler->address[1]]) |
        NVVAL(NV9097, TEXSAMP0, ADDRESS_P, addr_modes[sampler->address[2]]) |
        (sampler->compare_enable ? (NVVAL(NV9097, TEXSAMP0, DEPTH_COMPARE, 1) |
            NVVAL(NV9097, TEXSAMP0, DEPTH_COMPARE_FUNC, cmp_ops[sampler->compare_func])) : 0) |
        NVVAL(NV9097, TEXSAMP0, S_R_G_B_CONVERSION, 1) |
        NVDEF(NV9097, TEXSAMP0, FONT_FILTER_WIDTH, SIZE_2) |
        NVDEF(NV9097, TEXSAMP0, FONT_FILTER_HEIGHT, SIZE_2) |
        NVVAL(NV9097, TEXSAMP0, MAX_ANISOTROPY, aniso);

    words[1] = NVVAL(NV9097, TEXSAMP1, MIN_FILTER, min_filter) |
        NVVAL(NV9097, TEXSAMP1, MAG_FILTER, sampler->mag_linear ?
            NV9097_TEXSAMP1_MAG_FILTER_MAG_LINEAR : NV9097_TEXSAMP1_MAG_FILTER_MAG_POINT) |
        NVVAL(NV9097, TEXSAMP1, MIP_FILTER, mip_modes[sampler->mip_filter]) |
        NVDEF(NVA097, TEXSAMP1, CUBEMAP_INTERFACE_FILTERING, AUTO_SPAN_SEAM) |
        NVVAL(NVB197, TEXSAMP1, REDUCTION_FILTER, red_modes[sampler->reduction_mode]) |
        NVVAL(NV9097, TEXSAMP1, MIP_LOD_BIAS, pack_sfixed_5_8(sampler->lod_bias)) |
        (sampler->normalized_coordinates ?
            NVDEF(NVA097, TEXSAMP1, FLOAT_COORD_NORMALIZATION, USE_HEADER_SETTING) :
            NVDEF(NVA097, TEXSAMP1, FLOAT_COORD_NORMALIZATION, FORCE_UNNORMALIZED_COORDS)) |
        NVVAL(NV9097, TEXSAMP1, TRILIN_OPT, trilinear);

    /* Border color (Mesa nvk_sampler.c:250-290). ClampToZero forces {0,0,0,0}
     * unless ClampToBorderColor explicitly overrides with OpaqueBlack/White. */
    float bc[4] = {0.0f, 0.0f, 0.0f, 0.0f};
    uint8_t bc_srgb[3] = {0, 0, 0};
    nvd_sampler_border_color_t border = (any_clamp_zero && !any_clamp_border)
        ? NVD_BORDER_TRANSPARENT_BLACK : sampler->border_color;
    if (border == NVD_BORDER_OPAQUE_BLACK) {
        bc[3] = 1.0f;
    } else if (border == NVD_BORDER_OPAQUE_WHITE) {
        bc[0] = bc[1] = bc[2] = bc[3] = 1.0f;
        bc_srgb[0] = bc_srgb[1] = bc_srgb[2] = 0xFFU;
    }

    words[2] = NVVAL(NV9097, TEXSAMP2, MIN_LOD_CLAMP, pack_ufixed_4_8(sampler->lod_min_clamp)) |
        NVVAL(NV9097, TEXSAMP2, MAX_LOD_CLAMP, pack_ufixed_4_8(sampler->lod_max_clamp)) |
        NVVAL(NV9097, TEXSAMP2, S_R_G_B_BORDER_COLOR_R, bc_srgb[0]);
    words[3] = NVVAL(NV9097, TEXSAMP3, S_R_G_B_BORDER_COLOR_G, bc_srgb[1]) |
        NVVAL(NV9097, TEXSAMP3, S_R_G_B_BORDER_COLOR_B, bc_srgb[2]);
    words[4] = float_bits(bc[0]);
    words[5] = float_bits(bc[1]);
    words[6] = float_bits(bc[2]);
    words[7] = float_bits(bc[3]);
    return true;
}

bool
nvd_encode_sampler(const nvd_sampler_desc_t *sampler, uint32_t words[8])
{
    if (!sampler || !words) return false;
    static const nvd_sampler_address_ex_t map_addr[] = {
        [NVD_SAMPLER_CLAMP_TO_EDGE]        = NVD_SAMPLER_EX_CLAMP_TO_EDGE,
        [NVD_SAMPLER_REPEAT]               = NVD_SAMPLER_EX_REPEAT,
        [NVD_SAMPLER_MIRROR_REPEAT]        = NVD_SAMPLER_EX_MIRROR_REPEAT,
        [NVD_SAMPLER_MIRROR_CLAMP_TO_EDGE] = NVD_SAMPLER_EX_MIRROR_CLAMP_TO_EDGE,
    };
    nvd_sampler_desc_ex_t ex = {0};
    for (unsigned axis = 0; axis < 3; axis++) {
        if ((unsigned)sampler->address[axis] >= sizeof(map_addr) / sizeof(map_addr[0]))
            return false;
        ex.address[axis] = map_addr[sampler->address[axis]];
    }
    ex.min_linear = sampler->min_linear;
    ex.mag_linear = sampler->mag_linear;
    ex.mip_filter = NVD_MIP_FILTER_NONE;
    ex.normalized_coordinates = sampler->normalized_coordinates;
    ex.max_anisotropy = sampler->max_anisotropy;
    return nvd_encode_sampler_ex(&ex, words);
}

// Mesa nvk_cmd_buffer.c flush/invalidate paths. Conservatively synchronize
// all stages on the graphics subchannel, including render-to-texture reads.
bool
nvd_pushbuf_emit_3d_barrier(nvd_pushbuf_t *pb)
{
    return nvd_pushbuf_mthd1(pb, 0, NVC597_SET_OBJECT, TURING_A) &&
        nvd_pushbuf_mthd1(pb, 0, NVC597_WAIT_FOR_IDLE, 0) &&
        nvd_pushbuf_mthd1(pb, 0, NVC597_INVALIDATE_SHADER_CACHES,
            NVDEF(NVC597, INVALIDATE_SHADER_CACHES, DATA, TRUE) |
            NVDEF(NVC597, INVALIDATE_SHADER_CACHES, FLUSH_DATA, TRUE) |
            NVDEF(NVC597, INVALIDATE_SHADER_CACHES, CONSTANT, TRUE)) &&
        nvd_pushbuf_mthd1(pb, 0, NVC597_INVALIDATE_TEXTURE_DATA_CACHE,
            NVC597_INVALIDATE_TEXTURE_DATA_CACHE_LINES_ALL);
}

static bool
emit_viewport(nvd_pushbuf_t *pb, unsigned i, const nvd_viewport_t *vp)
{
    // Mesa src/nouveau/vulkan/nvk_cmd_draw.c:2588-2657, zero-to-one Z.
    // Metal maps NDC +Y to the top edge of the viewport.
    float half_w = vp->width * 0.5f, half_h = vp->height * 0.5f;
    uint32_t viewport[6] = {float_bits(half_w), float_bits(-half_h),
        float_bits(vp->zfar - vp->znear), float_bits(vp->x + half_w),
        float_bits(vp->y + half_h), float_bits(vp->znear)};
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_VIEWPORT_SCALE_X(i), viewport, 6)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VIEWPORT_COORDINATE_SWIZZLE(i),
        NVDEF(NVC597, SET_VIEWPORT_COORDINATE_SWIZZLE, X, POS_X) |
        NVDEF(NVC597, SET_VIEWPORT_COORDINATE_SWIZZLE, Y, POS_Y) |
        NVDEF(NVC597, SET_VIEWPORT_COORDINATE_SWIZZLE, Z, POS_Z) |
        NVDEF(NVC597, SET_VIEWPORT_COORDINATE_SWIZZLE, W, POS_W))) return false;
    float x0 = fminf(65535, fmaxf(0, vp->x));
    float y0 = fminf(65535, fmaxf(0, vp->y));
    float x1 = fminf(65535, fmaxf(0, vp->x + vp->width));
    float y1 = fminf(65535, fmaxf(0, vp->y + vp->height));
    uint32_t clip[4] = {
        NVVAL(NVC597, SET_VIEWPORT_CLIP_HORIZONTAL, X0, (uint32_t)x0) |
            NVVAL(NVC597, SET_VIEWPORT_CLIP_HORIZONTAL, WIDTH, (uint32_t)(x1 - x0)),
        NVVAL(NVC597, SET_VIEWPORT_CLIP_VERTICAL, Y0, (uint32_t)y0) |
            NVVAL(NVC597, SET_VIEWPORT_CLIP_VERTICAL, HEIGHT, (uint32_t)(y1 - y0)),
        float_bits(fminf(vp->znear, vp->zfar)), float_bits(fmaxf(vp->znear, vp->zfar))};
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_VIEWPORT_CLIP_HORIZONTAL(i), clip, 4)) return false;
    return true;
}

// Mesa nvk_cmd_draw.c::nvk_flush_vi_state and clc597.h. Use the same
// component order as Metal's MTLVertexDescriptor.h, including packed BGRA.
bool
nvd_vertex_attribute(nvd_vertex_layout_t *layout, unsigned index, unsigned stream,
    uint64_t offset, uint64_t stride, bool per_instance, uint32_t divisor, nvd_vertex_format_t f)
{
#define WIDTH(name) NVC597_SET_VERTEX_ATTRIBUTE_A_COMPONENT_BIT_WIDTHS_##name
    static const uint8_t widths[][4] = {
        {WIDTH(R8), WIDTH(R8_G8), WIDTH(R8_G8_B8), WIDTH(R8_G8_B8_A8)},
        {WIDTH(R16), WIDTH(R16_G16), WIDTH(R16_G16_B16), WIDTH(R16_G16_B16_A16)},
        {WIDTH(R32), WIDTH(R32_G32), WIDTH(R32_G32_B32), WIDTH(R32_G32_B32_A32)},
    };
    static const uint8_t types[] = {
        [NVD_VERTEX_FLOAT] = NVC597_SET_VERTEX_ATTRIBUTE_A_NUMERICAL_TYPE_NUM_FLOAT,
        [NVD_VERTEX_UINT] = NVC597_SET_VERTEX_ATTRIBUTE_A_NUMERICAL_TYPE_NUM_UINT,
        [NVD_VERTEX_SINT] = NVC597_SET_VERTEX_ATTRIBUTE_A_NUMERICAL_TYPE_NUM_SINT,
        [NVD_VERTEX_UNORM] = NVC597_SET_VERTEX_ATTRIBUTE_A_NUMERICAL_TYPE_NUM_UNORM,
        [NVD_VERTEX_SNORM] = NVC597_SET_VERTEX_ATTRIBUTE_A_NUMERICAL_TYPE_NUM_SNORM,
    };
    if (!layout || index >= NVD_MAX_BUFFER_BINDINGS || stream >= NVD_MAX_BUFFER_BINDINGS ||
        offset > DRF_MASK(NVC597_SET_VERTEX_ATTRIBUTE_A_OFFSET) ||
        stride > DRF_MASK(NVC597_SET_VERTEX_STREAM_A_FORMAT_STRIDE) || !divisor ||
        !f.lanes || f.lanes > 4 || (unsigned)f.type >= sizeof(types)) return false;
    unsigned width, size;
    if (f.bits == 10 && f.lanes == 4) {
        width = WIDTH(A2B10G10R10);
        size = 4;
    } else {
        if (f.bits != 8 && f.bits != 16 && f.bits != 32) return false;
        width = widths[f.bits == 8 ? 0 : f.bits == 16 ? 1 : 2][f.lanes - 1];
        size = f.bits / 8 * f.lanes;
    }
#undef WIDTH
    layout->attribute_mask |= 1u << index;
    layout->stream_mask |= 1u << stream;
    layout->attributes[index] = NVVAL(NVC597, SET_VERTEX_ATTRIBUTE_A, STREAM, stream) |
        NVDEF(NVC597, SET_VERTEX_ATTRIBUTE_A, SOURCE, ACTIVE) |
        NVVAL(NVC597, SET_VERTEX_ATTRIBUTE_A, OFFSET, offset) |
        NVVAL(NVC597, SET_VERTEX_ATTRIBUTE_A, COMPONENT_BIT_WIDTHS, width) |
        NVVAL(NVC597, SET_VERTEX_ATTRIBUTE_A, NUMERICAL_TYPE, types[f.type]) |
        NVVAL(NVC597, SET_VERTEX_ATTRIBUTE_A, SWAP_R_AND_B, f.swap_rb);
    nvd_vertex_stream_t *s = &layout->streams[stream];
    s->stride = (uint32_t)stride;
    s->per_instance = per_instance;
    s->divisor = divisor;
    if (s->extent < offset + size) s->extent = (uint32_t)offset + size;
    return true;
}

static bool
emit_address(nvd_pushbuf_t *pb, uint32_t method, uint64_t value)
{
    uint32_t words[] = {(uint32_t)(value >> 32), (uint32_t)value};
    return value < (1ULL << 40) && nvd_pushbuf_inc(pb, 0, method, words, 2);
}

static bool
emit_vertex_fetch(nvd_pushbuf_t *pb, const nvd_vertex_fetch_t *fetch, const nvd_draw_params_t *draw)
{
    const nvd_vertex_layout_t *layout = fetch->layout;
    // Mesa nvk_cmd_draw.c programs inactive attributes and a zero substitute
    // page for out-of-range fetches. Never inherit a previous draw's streams.
    if (layout->attribute_mask) {
        uint32_t attributes[32];
        for (unsigned i = 0; i < 32; i++)
            attributes[i] = i < NVD_MAX_BUFFER_BINDINGS && (layout->attribute_mask & (1u << i)) ?
                layout->attributes[i] :
                NVDEF(NVC597, SET_VERTEX_ATTRIBUTE_A, SOURCE, INACTIVE) |
                NVDEF(NVC597, SET_VERTEX_ATTRIBUTE_A, COMPONENT_BIT_WIDTHS, R32_G32_B32_A32) |
                NVDEF(NVC597, SET_VERTEX_ATTRIBUTE_A, NUMERICAL_TYPE, NUM_FLOAT);
        if (!fetch->zero_page || !emit_address(pb, NVC597_SET_VERTEX_STREAM_SUBSTITUTE_A, fetch->zero_page) ||
            !nvd_pushbuf_inc(pb, 0, NVC597_SET_VERTEX_ATTRIBUTE_A(0), attributes, 32)) return false;
    }
    for (unsigned i = 0; i < 32; i++) {
        if (i >= NVD_MAX_BUFFER_BINDINGS || !(layout->stream_mask & (1u << i))) {
            if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VERTEX_STREAM_A_FORMAT(i), 0)) return false;
            continue;
        }
        const nvd_vertex_stream_t *s = &layout->streams[i];
        const nvd_fetch_range_t *r = &fetch->streams[i];
        uint32_t format = NVDEF(NVC597, SET_VERTEX_STREAM_A_FORMAT, ENABLE, TRUE) |
                          NVVAL(NVC597, SET_VERTEX_STREAM_A_FORMAT, STRIDE, s->stride);
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VERTEX_STREAM_A_FORMAT(i), format) ||
            !nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VERTEX_STREAM_INSTANCE_A(i), s->per_instance) ||
            !nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VERTEX_STREAM_A_FREQUENCY(i), s->divisor) ||
            !emit_address(pb, NVC597_SET_VERTEX_STREAM_A_LOCATION_A(i), r->address) ||
            !emit_address(pb, NVC597_SET_VERTEX_STREAM_SIZE_A(i), r->size)) return false;
    }
    if (!draw->index_bytes) return true;
    // clc597.h, nvk_cmd_draw.c index buffer binding and nvmtl_hw_encoder.c
    // nvmtl_emit_draw_indexed. The bound address already includes the offset.
    uint32_t type = draw->index_bytes == 2 ? NVC597_SET_INDEX_BUFFER_E_INDEX_SIZE_TWO_BYTES :
                                            NVC597_SET_INDEX_BUFFER_E_INDEX_SIZE_FOUR_BYTES;
    return emit_address(pb, NVC597_SET_INDEX_BUFFER_A, fetch->indices.address) &&
           emit_address(pb, NVC597_SET_INDEX_BUFFER_SIZE_A, fetch->indices.size) &&
           nvd_pushbuf_mthd1(pb, 0, NVC597_SET_INDEX_BUFFER_E, type);
}

bool
nvd_pushbuf_emit_3d_draw(nvd_pushbuf_t *pb, uint64_t va, uint32_t width, uint32_t height,
    uint32_t pitch, uint32_t pixel_format, uint64_t vs, uint64_t fs, uint32_t vs_gprs, uint32_t fs_gprs,
    uint64_t vs_cb, uint64_t fs_cb, const nvd_draw_params_t *draw, const nvd_vertex_fetch_t *fetch,
    bool triangle_strip, bool premultiplied_alpha, uint64_t checkpoint_va,
    const nvd_sample_pools_t *pools,
    const nvd_render_state_t *state)
{
    if (!draw || !fetch || !fetch->layout || !draw->instances) return false;
    const uint32_t count = draw->count;
    if (!state || !state->viewport_count || state->viewport_count > NVD_MAX_VIEWPORTS ||
        state->scissor_count > NVD_MAX_VIEWPORTS)
        return false;
    for (unsigned i = 0; i < state->viewport_count; i++) {
        const nvd_viewport_t *vp = &state->viewports[i];
        if (!isfinite(vp->x) || !isfinite(vp->y) ||
            !isfinite(vp->x + vp->width) || !isfinite(vp->y + vp->height) ||
            vp->width <= 0 || vp->height <= 0 ||
            !(vp->znear >= 0 && vp->znear <= 1 && vp->zfar >= 0 && vp->zfar <= 1))
            return false;
    }
    if (!vs || !fs || (vs & 127) || (fs & 127) || vs >= (1ULL << 40) || fs >= (1ULL << 40) ||
        !vs_cb || !fs_cb || (vs_cb & 255) || (fs_cb & 255) || count < 3 || (!triangle_strip && count % 3) ||
        !vs_gprs || !fs_gprs || vs_gprs > 255 || fs_gprs > 255)
        return false;
    if (checkpoint_va && ((checkpoint_va & 7) || checkpoint_va >= (1ULL << 40))) return false;
    if (!pb || pb->count > pb->capacity || pb->capacity - pb->count < 430) return false;
    if (!emit_3d_target(pb, va, width, height, pitch, pixel_format, NULL)) return false;
    if (checkpoint_va && !nvd_pushbuf_emit_gpfifo_sem_release(pb, checkpoint_va, 10, true, true)) return false;
    /* Mesa nvk_cmd_draw.c initial/dynamic state and nvk_shader.c::stage bind.
     * Triangle list/strip per clc597.h, no depth/stencil or multisampling. */
#define M(method, value) do { if (!nvd_pushbuf_mthd1(pb, 0, (method), (value))) return false; } while (0)
    if (pools && pools->tic) {
        // Mesa nvk_queue.c binds both descriptor heaps and invalidates the caches.
        uint32_t tic[3] = {pools->tic >> 32, (uint32_t)pools->tic, pools->tic_max};
        uint32_t tsc[3] = {pools->tsc >> 32, (uint32_t)pools->tsc, pools->tsc_max};
        M(NVC597_WAIT_FOR_IDLE, 0);
        M(NVC597_SET_SAMPLER_BINDING, NVC597_SET_SAMPLER_BINDING_V_INDEPENDENTLY);
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_TEX_HEADER_POOL_A, tic, 3) ||
            !nvd_pushbuf_inc(pb, 0, NVC597_SET_TEX_SAMPLER_POOL_A, tsc, 3))
            return false;
        M(NVC597_INVALIDATE_TEXTURE_HEADER_CACHE, NVC597_INVALIDATE_TEXTURE_HEADER_CACHE_LINES_ALL);
        M(NVC597_INVALIDATE_SAMPLER_CACHE, NVC597_INVALIDATE_SAMPLER_CACHE_LINES_ALL);
        M(NVC597_INVALIDATE_TEXTURE_DATA_CACHE, NVC597_INVALIDATE_TEXTURE_DATA_CACHE_LINES_ALL);
    }
    /* nvk_cmd_draw.c::nvk_push_draw_state_init: do not rely on firmware's
     * golden-context defaults for shader versions or primitive assembly. */
    M(NVC597_SET_SHADER_CACHE_CONTROL, 0); /* Pre-Ada. */
    M(NVC597_CHECK_SPH_VERSION,
        NVVAL(NVC597, CHECK_SPH_VERSION, CURRENT, 3) |
        NVVAL(NVC597, CHECK_SPH_VERSION, OLDEST_SUPPORTED, 3));
    M(NVC597_CHECK_AAM_VERSION,
        NVVAL(NVC597, CHECK_AAM_VERSION, CURRENT, 2) |
        NVVAL(NVC597, CHECK_AAM_VERSION, OLDEST_SUPPORTED, 2));
    M(NVC597_SET_DA_OUTPUT, NVDEF(NVC597, SET_DA_OUTPUT, VERTEX_ID_USES_ARRAY_START, TRUE));
    M(NVC597_SET_RENDER_ENABLE_CONTROL,
        NVDEF(NVC597, SET_RENDER_ENABLE_CONTROL, CONDITIONAL_LOAD_CONSTANT_BUFFER, FALSE));
    M(NVC597_SET_PS_OUTPUT_SAMPLE_MASK_USAGE,
        NVDEF(NVC597, SET_PS_OUTPUT_SAMPLE_MASK_USAGE, ENABLE, TRUE) |
        NVDEF(NVC597, SET_PS_OUTPUT_SAMPLE_MASK_USAGE, QUALIFY_BY_ANTI_ALIAS_ENABLE, ENABLE));
    M(NVC597_SET_BLEND_STATE_PER_TARGET, NVDEF(NVC597, SET_BLEND_STATE_PER_TARGET, ENABLE, TRUE));
    M(NVC597_SET_ATTRIBUTE_DEFAULT,
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, COLOR_FRONT_DIFFUSE, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, COLOR_FRONT_SPECULAR, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, GENERIC_VECTOR, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, FIXED_FNC_TEXTURE, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, DX9_COLOR0, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, DX9_COLOR1_TO_COLOR15, VECTOR_0000));
    M(NVC597_SET_SHADER_LOCAL_MEMORY_WINDOW, 0xffu << 24);
    M(NVC597_SET_EDGE_FLAG, NVDEF(NVC597, SET_EDGE_FLAG, V, TRUE));
    M(NVC597_SET_DA_PRIMITIVE_RESTART, 0);
    M(NVC597_SET_DA_PRIMITIVE_RESTART_VERTEX_ARRAY, 0);
    M(NVC597_SET_PRIMITIVE_TOPOLOGY_CONTROL,
        NVDEF(NVC597, SET_PRIMITIVE_TOPOLOGY_CONTROL, OVERRIDE, USE_SEPARATE_TOPOLOGY_STATE));
    M(NVC597_SET_PRIMITIVE_TOPOLOGY, triangle_strip ?
        NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLESTRIP : NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLELIST);
    /* nvk_push_draw_state_init, using nouveau_device.c's SM75/chipset 0x166
     * values: max_warps_per_mp=32 and mp_per_tpc=2. */
    M(NVC597_SET_PS_WARP_WATERMARKS,
        NVVAL(NVC597, SET_PS_WARP_WATERMARKS, LOW, 8) |
        NVVAL(NVC597, SET_PS_WARP_WATERMARKS, HIGH, 32 * 2));
    M(NVC597_SET_PS_REGISTER_WATERMARKS,
        NVVAL(NVC597, SET_PS_REGISTER_WATERMARKS, LOW, 0x80) |
        NVVAL(NVC597, SET_PS_REGISTER_WATERMARKS, HIGH, 0x1000));
    M(NVC597_SET_RT_LAYER, NVDEF(NVC597, SET_RT_LAYER, CONTROL, V_SELECTS_LAYER));
    M(NVC597_SET_USER_CLIP_ENABLE, 0); M(NVC597_SET_USER_CLIP_OP, 0);
    if (!emit_vertex_fetch(pb, fetch, draw)) return false;
    M(NVC597_SET_RASTER_ENABLE, 1);
    M(NVC597_SET_MESH_CONTROL, 0);
    // Mesa nvk_cmd_draw.c dynamic rasterization, depth/stencil and blend
    // state. Emit the defaults too, since the channel survives encoder changes.
    M(NVC597_OGL_SET_FRONT_FACE, state->front_ccw ?
        NVC597_OGL_SET_FRONT_FACE_V_CCW : NVC597_OGL_SET_FRONT_FACE_V_CW);
    M(NVC597_OGL_SET_CULL, state->cull_front || state->cull_back);
    if (state->cull_front || state->cull_back)
        M(NVC597_OGL_SET_CULL_FACE, state->cull_front ?
            NVC597_OGL_SET_CULL_FACE_V_FRONT : NVC597_OGL_SET_CULL_FACE_V_BACK);
    M(NVC597_SET_FRONT_POLYGON_MODE, state->wireframe ?
        NVC597_SET_FRONT_POLYGON_MODE_V_LINE : NVC597_SET_FRONT_POLYGON_MODE_V_FILL);
    M(NVC597_SET_BACK_POLYGON_MODE, state->wireframe ?
        NVC597_SET_BACK_POLYGON_MODE_V_LINE : NVC597_SET_BACK_POLYGON_MODE_V_FILL);
    if (state->wireframe) {
        M(NVC597_SET_LINE_WIDTH_FLOAT, float_bits(1));
        M(NVC597_SET_ALIASED_LINE_WIDTH_FLOAT, float_bits(1));
    }
    const bool bias = state->depth_bias != 0 || state->slope_scale != 0;
    M(NVC597_SET_POLY_OFFSET_LINE, bias);
    M(NVC597_SET_POLY_OFFSET_FILL, bias);
    if (bias) {
        M(NVC597_SET_DEPTH_BIAS_CONTROL, NVDEF(NVC597, SET_DEPTH_BIAS_CONTROL, DEPTH_FORMAT_DEPENDENT, TRUE));
        M(NVC597_SET_DEPTH_BIAS, float_bits(state->depth_bias));
        M(NVC597_SET_SLOPE_SCALE_DEPTH_BIAS, float_bits(state->slope_scale));
        M(NVC597_SET_DEPTH_BIAS_CLAMP, float_bits(state->bias_clamp));
    }
    M(NVC597_SET_STENCIL_FUNC_REF, state->stencil_front);
    M(NVC597_SET_BACK_STENCIL_FUNC_REF, state->stencil_back);
    uint32_t blend_color[4];
    memcpy(blend_color, state->blend_color, sizeof(blend_color));
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_BLEND_CONST_RED, blend_color, 4)) return false;
    M(NVC597_SET_DEPTH_TEST, 0); M(NVC597_SET_DEPTH_WRITE, 0);
    M(NVC597_SET_STENCIL_TEST, 0); M(NVC597_SET_ALPHA_TEST, 0); M(NVC597_SET_ZT_SELECT, 0);
    M(NVC597_SET_LOGIC_OP, 0);
    M(NVC597_SET_BLEND(0), premultiplied_alpha);
    M(NVC597_SET_SINGLE_ROP_CONTROL, 0);
    if (premultiplied_alpha) {
        // Mesa nvk_cmd_draw.c color blend equations for attachment 0.
        const uint32_t blend[] = {
            NVC597_SET_BLEND_PER_TARGET_SEPARATE_FOR_ALPHA_ENABLE_TRUE,
            NVC597_SET_BLEND_PER_TARGET_COLOR_OP_V_OGL_FUNC_ADD,
            NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE,
            NVC597_SET_BLEND_PER_TARGET_COLOR_DEST_COEFF_V_OGL_ONE_MINUS_SRC_ALPHA,
            NVC597_SET_BLEND_PER_TARGET_ALPHA_OP_V_OGL_FUNC_ADD,
            NVC597_SET_BLEND_PER_TARGET_ALPHA_SOURCE_COEFF_V_OGL_ONE,
            NVC597_SET_BLEND_PER_TARGET_ALPHA_DEST_COEFF_V_OGL_ONE_MINUS_SRC_ALPHA,
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_BLEND_PER_TARGET_SEPARATE_FOR_ALPHA(0),
                blend, sizeof(blend) / sizeof(blend[0]))) return false;
    }
    M(NVC597_SET_COLOR_CLAMP, 1); M(NVC597_SET_CT_MRT_ENABLE, 1);
    /* nvk_cmd_draw.c::nvk_cmd_set_sample_layout uses SET_ANTI_ALIAS.
     * SET_ANTI_ALIAS_RASTER, although listed in clc597.h, stalls this
     * non-privileged TU106 channel (isolated with WFI checkpoints). */
    M(NVC597_SET_ANTI_ALIAS, 0);
    M(NVC597_SET_ANTI_ALIAS_ENABLE, 1);
    M(NVC597_SET_ANTI_ALIAS_ALPHA_CONTROL, 0);
    /* nvk_mme_set_anti_alias: one sample and no sample shading => one
     * rasterization pass, centroid per fragment. A zero pass count is invalid. */
    M(NVC597_SET_HYBRID_ANTI_ALIAS_CONTROL,
        NVVAL(NVC597, SET_HYBRID_ANTI_ALIAS_CONTROL, PASSES, 1) |
        NVDEF(NVC597, SET_HYBRID_ANTI_ALIAS_CONTROL, CENTROID, PER_FRAGMENT));
    M(NVC597_SET_POST_PS_INITIAL_COVERAGE, 1);
    for (unsigned i = 0; i < 16; i++) M(NVC597_SET_VARIABLE_PIXEL_RATE_SHADING_CONTROL(i), 0);
    const uint32_t sample_masks[4] = {0xffff, 0xffff, 0xffff, 0xffff};
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_SAMPLE_MASK_X0_Y0, sample_masks, 4)) return false;
    M(NVC597_SET_WINDOW_ORIGIN, 0);
    M(NVC597_SET_WINDOW_OFFSET_X, 0); M(NVC597_SET_WINDOW_OFFSET_Y, 0);
    M(NVC597_SET_WINDOW_CLIP_ENABLE, 0);
    M(NVC597_SET_CLIP_ID_TEST, 0);
    M(NVC597_SET_VIEWPORT_PIXEL, 0); M(NVC597_SET_VIEWPORT_SCALE_OFFSET, 1);
    // nvk_cmd_draw.c: clip geometry before bias, or clamp to the viewport Z range.
    M(NVC597_SET_VIEWPORT_Z_CLIP, NVC597_SET_VIEWPORT_Z_CLIP_RANGE_ZERO_TO_POSITIVE_W);
    uint32_t clip_mode = state->depth_clamp ?
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, Z_CLIP_RANGE, MIN_Z_MAX_Z) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_CLIP, FRUSTUM_XY_CLIP) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_GUARDBAND_Z, SCALE_256) :
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, MIN_Z_ZERO_MAX_Z_ONE, TRUE) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_CLIP, FRUSTUM_XYZ_CLIP) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_GUARDBAND_Z, SCALE_1);
    M(NVC597_SET_VIEWPORT_CLIP_CONTROL, clip_mode |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, PIXEL_MIN_Z, CLAMP) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, PIXEL_MAX_Z, CLAMP));
    for (unsigned i = 0; i < state->viewport_count; i++)
        if (!emit_viewport(pb, i, &state->viewports[i])) return false;
    for (unsigned i = 0; i < NVD_MAX_VIEWPORTS; i++) {
        const nvd_scissor_rect_t *scissor = &state->scissors[i];
        M(NVC597_SET_SCISSOR_ENABLE(i), i < state->scissor_count);
        if (i >= state->scissor_count) continue;
        // Mesa nvk_cmd_draw.c dynamic scissor state and clc597.h bounds fields.
        uint32_t bounds[2] = {
            NVVAL(NVC597, SET_SCISSOR_HORIZONTAL, XMIN, scissor->x) |
                NVVAL(NVC597, SET_SCISSOR_HORIZONTAL, XMAX, scissor->x + scissor->width),
            NVVAL(NVC597, SET_SCISSOR_VERTICAL, YMIN, scissor->y) |
                NVVAL(NVC597, SET_SCISSOR_VERTICAL, YMAX, scissor->y + scissor->height),
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_SCISSOR_HORIZONTAL(i), bounds, 2))
            return false;
    }
    for (unsigned stage = 0; stage < 6; stage++) {
        if (stage == 1 || stage == 5) continue;
        M(NVC597_SET_PIPELINE_SHADER(stage), stage << 4);
    }
    for (unsigned i = 0; i < 2; i++) {
        unsigned stage = i ? 5 : 1, group = i ? 4 : 0;
        uint64_t address = i ? fs : vs, cb = i ? fs_cb : vs_cb;
        M(NVC597_SET_PIPELINE_SHADER(stage), 1 | (stage << 4));
        uint32_t program[2] = {address >> 32, (uint32_t)address};
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_PIPELINE_PROGRAM_ADDRESS_A(stage), program, 2)) return false;
        M(NVC597_SET_PIPELINE_REGISTER_COUNT(stage), i ? fs_gprs : vs_gprs);
        M(NVC597_SET_PIPELINE_BINDING(stage), group);
        uint32_t select[3] = {256, cb >> 32, (uint32_t)cb};
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_CONSTANT_BUFFER_SELECTOR_A, select, 3)) return false;
        M(NVC597_BIND_GROUP_CONSTANT_BUFFER(group), 1);
    }
    M(NVC597_SET_SUBTILING_PERF_KNOB_A, 0x20164010);
    M(NVC597_SET_SUBTILING_PERF_KNOB_B, 0x20);
    M(NVC597_SET_API_MANDATED_EARLY_Z, 0); M(NVC597_SET_POST_Z_PS_IMASK, 0);
    M(NVC597_SET_ZCULL_BOUNDS, 0);
    // Mesa nvk_cmd_draw.c::nvk_mme_build_set_draw_params.
    M(NVC597_SET_GLOBAL_BASE_VERTEX_INDEX, (uint32_t)draw->base_vertex);
    M(NVC597_SET_VERTEX_ID_BASE, (uint32_t)draw->base_vertex);
    M(NVC597_SET_GLOBAL_BASE_INSTANCE_INDEX, draw->base_instance);
    M(NVC597_INVALIDATE_SHADER_CACHES,
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, INSTRUCTION, TRUE) |
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, DATA, TRUE) |
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, CONSTANT, TRUE) |
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, FLUSH_DATA, TRUE));
    /* Use the same public host semaphore mechanism as the submission fence
     * to distinguish state/clear failures from a draw that never completes. */
    if (checkpoint_va && !nvd_pushbuf_emit_gpfifo_sem_release(pb, checkpoint_va, 50, true, true)) return false;
    M(NVC597_SET_DRAW_CONTROL_A,
        NVDEF(NVC597, SET_DRAW_CONTROL_A, PRIMITIVE_ID, FIRST) |
        NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ID, FIRST) |
        NVDEF(NVC597, SET_DRAW_CONTROL_A, SPLIT_MODE, NORMAL_BEGIN_NORMAL_END) |
        NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ITERATE_ENABLE, TRUE));
    M(NVC597_SET_DRAW_CONTROL_B, draw->instances);
    if (draw->index_bytes) {
        M(NVC597_DRAW_INDEX_BUFFER_BEGIN_END_A, 0);
        M(NVC597_DRAW_INDEX_BUFFER_BEGIN_END_B, count);
    } else {
        M(NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_A, draw->first);
        M(NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B, count);
    }
    if (checkpoint_va && !nvd_pushbuf_emit_gpfifo_sem_release(pb, checkpoint_va, 60, true, true)) return false;
#undef M
    return true;
}

/* --------------------------------------------------------------------------
 * Metal 3 direct graphics Turing C597 emitters:
 * MRT (0..8 targets), ZT depth/stencil targets & two-sided state, full
 * per-target blend/write masks, 5 primitive topologies, visibility queries,
 * and indirect draws.
 *
 * Citations (Mesa 26.3.1 MIT):
 *   - src/nouveau/headers/nvidia/classes/clc597.h
 *   - src/nouveau/vulkan/nvk_cmd_draw.c (MRT/ZT/DS/CB/IA/indirect)
 *   - src/nouveau/vulkan/nvk_cmd_clear.c (CLEAR_SURFACE color/Z/S)
 *   - src/nouveau/vulkan/nvk_query_pool.c (ZPASS_PIXEL_CNT64 visibility)
 * -------------------------------------------------------------------------- */

static bool
to_c597_primitive_topology(nvd_primitive_type_t prim, uint32_t *out)
{
    /* Mesa nvk_cmd_draw.c:2497-2528, clc597.h:3765-3769. */
    switch (prim) {
    case NVD_PRIM_POINT:          *out = NVC597_SET_PRIMITIVE_TOPOLOGY_V_POINTLIST; return true;
    case NVD_PRIM_LINE:           *out = NVC597_SET_PRIMITIVE_TOPOLOGY_V_LINELIST; return true;
    case NVD_PRIM_LINE_STRIP:     *out = NVC597_SET_PRIMITIVE_TOPOLOGY_V_LINESTRIP; return true;
    case NVD_PRIM_TRIANGLE:       *out = NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLELIST; return true;
    case NVD_PRIM_TRIANGLE_STRIP: *out = NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLESTRIP; return true;
    default: return false;
    }
}

static uint32_t
min_vertices_for_topology(nvd_primitive_type_t prim)
{
    switch (prim) {
    case NVD_PRIM_POINT:          return 1;
    case NVD_PRIM_LINE:
    case NVD_PRIM_LINE_STRIP:     return 2;
    case NVD_PRIM_TRIANGLE:
    case NVD_PRIM_TRIANGLE_STRIP: return 3;
    default:                      return UINT32_MAX;
    }
}

static bool
to_c597_compare_op(nvd_compare_func_t fn, uint32_t *out)
{
    /* Mesa nvk_cmd_draw.c:3805-3822, clc597.h:2472-2479. */
    static const uint32_t table[] = {
        [NVD_CMP_NEVER]         = NVC597_SET_DEPTH_FUNC_V_OGL_NEVER,
        [NVD_CMP_LESS]          = NVC597_SET_DEPTH_FUNC_V_OGL_LESS,
        [NVD_CMP_EQUAL]         = NVC597_SET_DEPTH_FUNC_V_OGL_EQUAL,
        [NVD_CMP_LESS_EQUAL]    = NVC597_SET_DEPTH_FUNC_V_OGL_LEQUAL,
        [NVD_CMP_GREATER]       = NVC597_SET_DEPTH_FUNC_V_OGL_GREATER,
        [NVD_CMP_NOT_EQUAL]     = NVC597_SET_DEPTH_FUNC_V_OGL_NOTEQUAL,
        [NVD_CMP_GREATER_EQUAL] = NVC597_SET_DEPTH_FUNC_V_OGL_GEQUAL,
        [NVD_CMP_ALWAYS]        = NVC597_SET_DEPTH_FUNC_V_OGL_ALWAYS,
    };
    if ((unsigned)fn >= sizeof(table) / sizeof(table[0])) return false;
    *out = table[fn];
    return true;
}

static bool
to_c597_stencil_op(nvd_stencil_op_t op, uint32_t *out)
{
    /* Mesa nvk_cmd_draw.c:3824-3842, clc597.h:2765-2772 (D3D encoding). */
    static const uint32_t table[] = {
        [NVD_STENCIL_KEEP]            = NVC597_SET_STENCIL_OP_FAIL_V_D3D_KEEP,
        [NVD_STENCIL_ZERO]            = NVC597_SET_STENCIL_OP_FAIL_V_D3D_ZERO,
        [NVD_STENCIL_REPLACE]         = NVC597_SET_STENCIL_OP_FAIL_V_D3D_REPLACE,
        [NVD_STENCIL_INCREMENT_CLAMP] = NVC597_SET_STENCIL_OP_FAIL_V_D3D_INCRSAT,
        [NVD_STENCIL_DECREMENT_CLAMP] = NVC597_SET_STENCIL_OP_FAIL_V_D3D_DECRSAT,
        [NVD_STENCIL_INVERT]          = NVC597_SET_STENCIL_OP_FAIL_V_D3D_INVERT,
        [NVD_STENCIL_INCREMENT_WRAP]  = NVC597_SET_STENCIL_OP_FAIL_V_D3D_INCR,
        [NVD_STENCIL_DECREMENT_WRAP]  = NVC597_SET_STENCIL_OP_FAIL_V_D3D_DECR,
    };
    if ((unsigned)op >= sizeof(table) / sizeof(table[0])) return false;
    *out = table[op];
    return true;
}

static bool
to_c597_blend_op(nvd_blend_op_t op, uint32_t *out)
{
    /* Mesa nvk_cmd_draw.c:3955-3968, clc597.h:4038-4042. */
    static const uint32_t table[] = {
        [NVD_BLEND_OP_ADD]              = NVC597_SET_BLEND_PER_TARGET_COLOR_OP_V_OGL_FUNC_ADD,
        [NVD_BLEND_OP_SUBTRACT]         = NVC597_SET_BLEND_PER_TARGET_COLOR_OP_V_OGL_FUNC_SUBTRACT,
        [NVD_BLEND_OP_REVERSE_SUBTRACT] = NVC597_SET_BLEND_PER_TARGET_COLOR_OP_V_OGL_FUNC_REVERSE_SUBTRACT,
        [NVD_BLEND_OP_MIN]              = NVC597_SET_BLEND_PER_TARGET_COLOR_OP_V_OGL_MIN,
        [NVD_BLEND_OP_MAX]              = NVC597_SET_BLEND_PER_TARGET_COLOR_OP_V_OGL_MAX,
    };
    if ((unsigned)op >= sizeof(table) / sizeof(table[0])) return false;
    *out = table[op];
    return true;
}

static bool
to_c597_blend_factor(nvd_blend_factor_t f, uint32_t *out)
{
    /* Mesa nvk_cmd_draw.c:3970-3999, clc597.h:4051-4069. */
    static const uint32_t table[] = {
        [NVD_BLEND_FACTOR_ZERO]                  = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ZERO,
        [NVD_BLEND_FACTOR_ONE]                   = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE,
        [NVD_BLEND_FACTOR_SRC_COLOR]             = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_SRC_COLOR,
        [NVD_BLEND_FACTOR_ONE_MINUS_SRC_COLOR]   = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE_MINUS_SRC_COLOR,
        [NVD_BLEND_FACTOR_SRC_ALPHA]             = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_SRC_ALPHA,
        [NVD_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA]   = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE_MINUS_SRC_ALPHA,
        [NVD_BLEND_FACTOR_DST_COLOR]             = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_DST_COLOR,
        [NVD_BLEND_FACTOR_ONE_MINUS_DST_COLOR]   = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE_MINUS_DST_COLOR,
        [NVD_BLEND_FACTOR_DST_ALPHA]             = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_DST_ALPHA,
        [NVD_BLEND_FACTOR_ONE_MINUS_DST_ALPHA]   = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE_MINUS_DST_ALPHA,
        [NVD_BLEND_FACTOR_SRC_ALPHA_SATURATED]   = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_SRC_ALPHA_SATURATE,
        [NVD_BLEND_FACTOR_BLEND_COLOR]           = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_CONSTANT_COLOR,
        [NVD_BLEND_FACTOR_ONE_MINUS_BLEND_COLOR] = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE_MINUS_CONSTANT_COLOR,
        [NVD_BLEND_FACTOR_BLEND_ALPHA]           = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_CONSTANT_ALPHA,
        [NVD_BLEND_FACTOR_ONE_MINUS_BLEND_ALPHA] = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_ONE_MINUS_CONSTANT_ALPHA,
        [NVD_BLEND_FACTOR_SRC1_COLOR]            = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_SRC1COLOR,
        [NVD_BLEND_FACTOR_ONE_MINUS_SRC1_COLOR]  = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_INVSRC1COLOR,
        [NVD_BLEND_FACTOR_SRC1_ALPHA]            = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_SRC1ALPHA,
        [NVD_BLEND_FACTOR_ONE_MINUS_SRC1_ALPHA]  = NVC597_SET_BLEND_PER_TARGET_COLOR_SOURCE_COEFF_V_OGL_INVSRC1ALPHA,
    };
    if ((unsigned)f >= sizeof(table) / sizeof(table[0])) return false;
    *out = table[f];
    return true;
}

static uint32_t
encode_ct_write_mask(uint8_t mask)
{
    /* clc597.h:3874-3886 (R=bit0, G=bit4, B=bit8, A=bit12). */
    return ((mask & NVD_COLOR_WRITE_R) ? NVDEF(NVC597, SET_CT_WRITE, R_ENABLE, TRUE) : 0) |
           ((mask & NVD_COLOR_WRITE_G) ? NVDEF(NVC597, SET_CT_WRITE, G_ENABLE, TRUE) : 0) |
           ((mask & NVD_COLOR_WRITE_B) ? NVDEF(NVC597, SET_CT_WRITE, B_ENABLE, TRUE) : 0) |
           ((mask & NVD_COLOR_WRITE_A) ? NVDEF(NVC597, SET_CT_WRITE, A_ENABLE, TRUE) : 0);
}

static uint32_t
encode_ct_select(uint32_t count)
{
    /* Mesa nvk_cmd_draw.c:4144-4154, clc597.h:2240-2249. */
    if (count == 0)
        return 0;
    if (count > NVD_MAX_COLOR_TARGETS)
        count = NVD_MAX_COLOR_TARGETS;
    return NVVAL(NVC597, SET_CT_SELECT, TARGET_COUNT, count) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET0, 0) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET1, 1) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET2, 2) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET3, 3) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET4, 4) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET5, 5) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET6, 6) |
           NVVAL(NVC597, SET_CT_SELECT, TARGET7, 7);
}

static bool
emit_3d_mrt_and_zt_bindings(nvd_pushbuf_t *pb,
                            const nvd_color_target_desc_t *color_targets,
                            uint32_t color_target_count,
                            const nvd_zt_target_desc_t *zt,
                            uint32_t surface_width,
                            uint32_t surface_height)
{
    if (!pb || color_target_count > NVD_MAX_COLOR_TARGETS ||
        !surface_width || !surface_height || surface_width > 16384 || surface_height > 16384)
        return false;
    if (color_target_count > 0 && !color_targets)
        return false;

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_OBJECT, TURING_A)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_RENDER_ENABLE_C,
            NVDEF(NVC597, SET_RENDER_ENABLE_C, MODE, TRUE))) return false;
    uint32_t surface_clip[2] = { surface_width << 16, surface_height << 16 };
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_SURFACE_CLIP_HORIZONTAL, surface_clip, 2))
        return false;

    /* Always program all 8 color target slots so no stale VA survives across passes
     * (Mesa nvk_cmd_draw.c:1245-1360). */
    uint32_t highest_active = 0;
    for (unsigned i = 0; i < NVD_MAX_COLOR_TARGETS; i++) {
        const nvd_color_target_desc_t *ct = (i < color_target_count) ? &color_targets[i] : NULL;
        if (ct && ct->enabled) {
            uint32_t hw_fmt = nvd_nil_color_target_any(ct->pixel_format);
            uint32_t bpp = nvd_color_texel_bytes(ct->pixel_format);
            if (!hw_fmt || !bpp || !ct->gpu_va || ct->gpu_va >= (1ULL << 40) ||
                !ct->width || !ct->height || ct->width > 16384 || ct->height > 16384)
                return false;
            uint32_t layers = ct->layer_count ? ct->layer_count : 1U;
            uint32_t mem_word, width_word, array_pitch_word;
            if (ct->is_block_linear) {
                if ((ct->gpu_va & 255) || ct->tile_y_log2 > 5 || ct->tile_z_log2 > 5)
                    return false;
                width_word = ct->pitch ? ct->pitch : ct->width;
                mem_word = NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, BLOCK_WIDTH, ONE_GOB) |
                    NVVAL(NVC597, SET_COLOR_TARGET_MEMORY, BLOCK_HEIGHT, ct->tile_y_log2) |
                    NVVAL(NVC597, SET_COLOR_TARGET_MEMORY, BLOCK_DEPTH, ct->tile_z_log2) |
                    NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, LAYOUT, BLOCKLINEAR) |
                    (ct->is_3d ?
                        NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, THIRD_DIMENSION_CONTROL,
                              THIRD_DIMENSION_DEFINES_DEPTH_SIZE) :
                        NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, THIRD_DIMENSION_CONTROL,
                              THIRD_DIMENSION_DEFINES_ARRAY_SIZE));
                array_pitch_word = (uint32_t)(ct->array_stride_B >> 2);
            } else {
                if ((ct->gpu_va & 127) || (ct->pitch & 127) ||
                    ct->pitch < ct->width * bpp || ct->pitch >= (1U << 28) ||
                    ct->gpu_va + (uint64_t)ct->pitch * ct->height > (1ULL << 40))
                    return false;
                width_word = ct->pitch;
                mem_word = NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, LAYOUT, PITCH);
                array_pitch_word = 0;
            }
            uint32_t rt[9] = {
                (uint32_t)(ct->gpu_va >> 32), (uint32_t)ct->gpu_va,
                width_word, ct->height, hw_fmt, mem_word,
                layers, array_pitch_word, ct->base_layer
            };
            if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_COLOR_TARGET_A(i), rt, 9)) return false;
            highest_active = i + 1;
        } else {
            uint32_t rt[9] = {
                0, 0, 64, 0,
                NVC597_SET_COLOR_TARGET_FORMAT_V_DISABLED,
                NVDEF(NVC597, SET_COLOR_TARGET_MEMORY, LAYOUT, PITCH),
                1, 0, 0
            };
            if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_COLOR_TARGET_A(i), rt, 9)) return false;
        }
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_COLOR_COMPRESSION(i),
                NVDEF(NVC597, SET_COLOR_COMPRESSION, ENABLE, FALSE))) return false;
    }

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CT_SELECT, encode_ct_select(highest_active)))
        return false;

    /* Hardware depth/stencil attachment (Mesa nvk_cmd_draw.c:1405-1495). */
    if (zt && zt->enabled) {
        uint32_t zt_fmt = nvd_nil_zt_format(zt->pixel_format);
        if (!zt_fmt || !zt->gpu_va || (zt->gpu_va & 255) || zt->gpu_va >= (1ULL << 40) ||
            !zt->width || !zt->height || zt->width > 16384 || zt->height > 16384 ||
            zt->tile_y_log2 > 5)
            return false;
        uint32_t zt_block =
            NVDEF(NVC597, SET_ZT_BLOCK_SIZE, WIDTH, ONE_GOB) |
            NVVAL(NVC597, SET_ZT_BLOCK_SIZE, HEIGHT, zt->tile_y_log2) |
            NVDEF(NVC597, SET_ZT_BLOCK_SIZE, DEPTH, ONE_GOB);
        uint32_t zt_words[5] = {
            (uint32_t)(zt->gpu_va >> 32),
            (uint32_t)zt->gpu_va,
            zt_fmt,
            zt_block,
            (uint32_t)(zt->array_stride_B >> 2),
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_ZT_A, zt_words, 5)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_ZT_SELECT, 1U)) return false;
        uint32_t layers = zt->layer_count ? zt->layer_count : 1U;
        uint32_t zt_size[3] = {
            zt->row_stride_el ? zt->row_stride_el : zt->width,
            zt->height,
            NVVAL(NVC597, SET_ZT_SIZE_C, THIRD_DIMENSION, zt->base_layer + layers) |
                NVDEF(NVC597, SET_ZT_SIZE_C, CONTROL, THIRD_DIMENSION_DEFINES_ARRAY_SIZE),
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_ZT_SIZE_A, zt_size, 3)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_ZT_LAYER, zt->base_layer)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_Z_COMPRESSION,
                NVDEF(NVC597, SET_Z_COMPRESSION, ENABLE, FALSE))) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_STENCIL_COMPRESSION,
                NVDEF(NVC597, SET_STENCIL_COMPRESSION, ENABLE, FALSE))) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_ZT_SPARSE,
                NVDEF(NVC597, SET_ZT_SPARSE, ENABLE, FALSE))) return false;
    } else {
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_ZT_SELECT, 0U)) return false;
    }
    return true;
}

bool
nvd_pushbuf_emit_3d_mrt_clear(nvd_pushbuf_t *pb,
                              const nvd_color_target_desc_t *color_targets,
                              uint32_t color_target_count,
                              const nvd_zt_target_desc_t *zt_target,
                              uint32_t surface_width,
                              uint32_t surface_height)
{
    if (!emit_3d_mrt_and_zt_bindings(pb, color_targets, color_target_count,
                                     zt_target, surface_width, surface_height))
        return false;

    bool any_clear = (zt_target && zt_target->enabled &&
                      (zt_target->clear_depth || zt_target->clear_stencil));
    for (uint32_t i = 0; i < color_target_count && !any_clear; i++) {
        if (color_targets[i].enabled && color_targets[i].clear_enable)
            any_clear = true;
    }
    if (!any_clear)
        return true;

    /* Ensure all channels are writable during clear, matching nvk_cmd_clear.c:140-190. */
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_SINGLE_CT_WRITE_CONTROL, 1)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CT_WRITE(0), 0x1111)) return false;

    uint32_t rect[2] = { surface_width << 16, surface_height << 16 };
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_CLEAR_RECT_HORIZONTAL, rect, 2)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CLEAR_SURFACE_CONTROL,
            NVDEF(NVC597, SET_CLEAR_SURFACE_CONTROL, RESPECT_STENCIL_MASK, FALSE) |
            NVDEF(NVC597, SET_CLEAR_SURFACE_CONTROL, USE_CLEAR_RECT, TRUE) |
            NVDEF(NVC597, SET_CLEAR_SURFACE_CONTROL, USE_SCISSOR0, FALSE) |
            NVDEF(NVC597, SET_CLEAR_SURFACE_CONTROL, USE_VIEWPORT_CLIP0, FALSE)))
        return false;

    for (uint32_t i = 0; i < color_target_count; i++) {
        const nvd_color_target_desc_t *ct = &color_targets[i];
        if (!ct->enabled || !ct->clear_enable) continue;
        for (unsigned c = 0; c < 4; c++) {
            if (!isfinite(ct->clear_color[c])) return false;
        }
        uint32_t rgba[4];
        memcpy(rgba, ct->clear_color, sizeof(rgba));
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_COLOR_CLEAR_VALUE(0), rgba, 4))
            return false;
        uint32_t layers = ct->layer_count ? ct->layer_count : 1U;
        for (uint32_t l = 0; l < layers; l++) {
            uint32_t clear_val =
                NVDEF(NVC597, CLEAR_SURFACE, R_ENABLE, TRUE) |
                NVDEF(NVC597, CLEAR_SURFACE, G_ENABLE, TRUE) |
                NVDEF(NVC597, CLEAR_SURFACE, B_ENABLE, TRUE) |
                NVDEF(NVC597, CLEAR_SURFACE, A_ENABLE, TRUE) |
                NVVAL(NVC597, CLEAR_SURFACE, MRT_SELECT, i) |
                NVVAL(NVC597, CLEAR_SURFACE, RT_ARRAY_INDEX, ct->base_layer + l);
            if (!nvd_pushbuf_mthd1(pb, 0, NVC597_CLEAR_SURFACE, clear_val))
                return false;
        }
    }

    if (zt_target && zt_target->enabled && (zt_target->clear_depth || zt_target->clear_stencil)) {
        if (zt_target->clear_depth) {
            if (!isfinite(zt_target->clear_z)) return false;
            if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_Z_CLEAR_VALUE, float_bits(zt_target->clear_z)))
                return false;
        }
        if (zt_target->clear_stencil) {
            if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_STENCIL_CLEAR_VALUE, zt_target->clear_s))
                return false;
        }
        uint32_t layers = zt_target->layer_count ? zt_target->layer_count : 1U;
        for (uint32_t l = 0; l < layers; l++) {
            uint32_t clear_val =
                (zt_target->clear_depth ? NVDEF(NVC597, CLEAR_SURFACE, Z_ENABLE, TRUE) : 0) |
                (zt_target->clear_stencil ? NVDEF(NVC597, CLEAR_SURFACE, STENCIL_ENABLE, TRUE) : 0) |
                NVVAL(NVC597, CLEAR_SURFACE, RT_ARRAY_INDEX, zt_target->base_layer + l);
            if (!nvd_pushbuf_mthd1(pb, 0, NVC597_CLEAR_SURFACE, clear_val))
                return false;
        }
    }
    return true;
}

bool
nvd_pushbuf_emit_3d_depth_stencil_state(nvd_pushbuf_t *pb,
                                        const nvd_depth_stencil_state_t *ds,
                                        bool has_depth,
                                        bool has_stencil,
                                        uint8_t stencil_ref_front,
                                        uint8_t stencil_ref_back)
{
    /* Mesa nvk_cmd_draw.c:3844-3915, clc597.h depth/stencil methods. */
    if (!pb) return false;
    bool depth_test = ds && has_depth && ds->depth_test_enable;
    bool depth_write = ds && has_depth && ds->depth_write_enable;
    bool stencil_test = ds && has_stencil && ds->stencil_test_enable;

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DEPTH_TEST, depth_test ? 1U : 0U)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DEPTH_WRITE, depth_write ? 1U : 0U)) return false;
    if (ds) {
        uint32_t dfunc = 0;
        if (!to_c597_compare_op(ds->depth_compare, &dfunc)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DEPTH_FUNC, dfunc)) return false;
    } else {
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DEPTH_FUNC, NVC597_SET_DEPTH_FUNC_V_OGL_ALWAYS))
            return false;
    }

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_STENCIL_TEST, stencil_test ? 1U : 0U)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_TWO_SIDED_STENCIL_TEST,
            NVDEF(NVC597, SET_TWO_SIDED_STENCIL_TEST, ENABLE, TRUE)))
        return false;

    if (ds) {
        uint32_t f_fail, f_zfail, f_zpass, f_func;
        uint32_t b_fail, b_zfail, b_zpass, b_func;
        if (!to_c597_stencil_op(ds->front.fail_op, &f_fail) ||
            !to_c597_stencil_op(ds->front.depth_fail_op, &f_zfail) ||
            !to_c597_stencil_op(ds->front.pass_op, &f_zpass) ||
            !to_c597_compare_op(ds->front.compare, &f_func) ||
            !to_c597_stencil_op(ds->back.fail_op, &b_fail) ||
            !to_c597_stencil_op(ds->back.depth_fail_op, &b_zfail) ||
            !to_c597_stencil_op(ds->back.pass_op, &b_zpass) ||
            !to_c597_compare_op(ds->back.compare, &b_func))
            return false;

        uint32_t front_ops[4] = { f_fail, f_zfail, f_zpass, f_func };
        uint32_t back_ops[4] = { b_fail, b_zfail, b_zpass, b_func };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_STENCIL_OP_FAIL, front_ops, 4)) return false;
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_BACK_STENCIL_OP_FAIL, back_ops, 4)) return false;

        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_STENCIL_FUNC_MASK, ds->front.read_mask)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_STENCIL_MASK, ds->front.write_mask)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_BACK_STENCIL_FUNC_MASK, ds->back.read_mask)) return false;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_BACK_STENCIL_MASK, ds->back.write_mask)) return false;
    }

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_STENCIL_FUNC_REF, stencil_ref_front)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_BACK_STENCIL_FUNC_REF, stencil_ref_back)) return false;
    return true;
}

bool
nvd_pushbuf_emit_3d_blend_state(nvd_pushbuf_t *pb,
                                const nvd_blend_target_state_t *targets,
                                uint32_t target_count,
                                const float blend_color[4])
{
    /* Mesa nvk_cmd_draw.c:4050-4165, clc597.h per-target blend & write masks. */
    if (!pb || target_count > NVD_MAX_COLOR_TARGETS || (target_count > 0 && !targets))
        return false;

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_BLEND_STATE_PER_TARGET,
            NVDEF(NVC597, SET_BLEND_STATE_PER_TARGET, ENABLE, TRUE)))
        return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_SINGLE_ROP_CONTROL, 0)) return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_LOGIC_OP, 0)) return false;

    if (blend_color) {
        uint32_t bc[4];
        memcpy(bc, blend_color, sizeof(bc));
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_BLEND_CONST_RED, bc, 4)) return false;
    }

    /* Per-target color write masks (SET_SINGLE_CT_WRITE_CONTROL = 0 allows
     * independent write masks across all 8 MRT attachments). */
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_SINGLE_CT_WRITE_CONTROL, 0)) return false;
    for (uint32_t i = 0; i < NVD_MAX_COLOR_TARGETS; i++) {
        uint8_t mask = (i < target_count) ? targets[i].write_mask : 0U;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CT_WRITE(i), encode_ct_write_mask(mask)))
            return false;
    }

    for (uint32_t i = 0; i < NVD_MAX_COLOR_TARGETS; i++) {
        bool en = (i < target_count) && targets[i].enabled;
        if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_BLEND(i), en ? 1U : 0U))
            return false;
        if (!en) continue;
        uint32_t cop, csrc, cdst, aop, asrc, adst;
        if (!to_c597_blend_op(targets[i].rgb_op, &cop) ||
            !to_c597_blend_factor(targets[i].src_rgb, &csrc) ||
            !to_c597_blend_factor(targets[i].dst_rgb, &cdst) ||
            !to_c597_blend_op(targets[i].alpha_op, &aop) ||
            !to_c597_blend_factor(targets[i].src_alpha, &asrc) ||
            !to_c597_blend_factor(targets[i].dst_alpha, &adst))
            return false;
        const uint32_t eq[7] = {
            NVC597_SET_BLEND_PER_TARGET_SEPARATE_FOR_ALPHA_ENABLE_TRUE,
            cop, csrc, cdst, aop, asrc, adst,
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_BLEND_PER_TARGET_SEPARATE_FOR_ALPHA(i), eq, 7))
            return false;
    }
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_CT_MRT_ENABLE, 1U)) return false;
    return true;
}

bool
nvd_pushbuf_emit_3d_visibility_begin(nvd_pushbuf_t *pb)
{
    /* Mesa nvk_query_pool.c:601,648; clc597.h:2990-2993,3013-3031. */
    if (!pb) return false;
    return nvd_pushbuf_mthd1(pb, 0, NVC597_CLEAR_REPORT_VALUE,
               NVC597_CLEAR_REPORT_VALUE_TYPE_ZPASS_PIXEL_CNT) &&
           nvd_pushbuf_mthd1(pb, 0, NVC597_SET_ZPASS_PIXEL_COUNT,
               NVDEF(NVC597, SET_ZPASS_PIXEL_COUNT, ENABLE, TRUE));
}

bool
nvd_pushbuf_emit_3d_visibility_end(nvd_pushbuf_t *pb, uint64_t report_gpu_va)
{
    /* Mesa nvk_query_pool.c:735-746; clc597.h:3903-3983.
     * Emits a 4-word ZPASS_PIXEL_CNT64 report structure (64-bit count in words 0..1). */
    if (!pb || !report_gpu_va || (report_gpu_va & 7ULL) != 0 || report_gpu_va >= (1ULL << 40))
        return false;
    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_ZPASS_PIXEL_COUNT,
            NVDEF(NVC597, SET_ZPASS_PIXEL_COUNT, ENABLE, FALSE)))
        return false;
    uint32_t report_d =
        NVDEF(NVC597, SET_REPORT_SEMAPHORE_D, OPERATION, REPORT_ONLY) |
        NVDEF(NVC597, SET_REPORT_SEMAPHORE_D, PIPELINE_LOCATION, ALL) |
        NVDEF(NVC597, SET_REPORT_SEMAPHORE_D, REPORT, ZPASS_PIXEL_CNT64) |
        NVDEF(NVC597, SET_REPORT_SEMAPHORE_D, STRUCTURE_SIZE, FOUR_WORDS) |
        NVDEF(NVC597, SET_REPORT_SEMAPHORE_D, FLUSH_DISABLE, TRUE);
    uint32_t words[4] = {
        (uint32_t)(report_gpu_va >> 32),
        (uint32_t)report_gpu_va,
        0U,
        report_d,
    };
    return nvd_pushbuf_inc(pb, 0, NVC597_SET_REPORT_SEMAPHORE_A, words, 4);
}

bool
nvd_pushbuf_emit_3d_draw_mrt(nvd_pushbuf_t *pb, const nvd_draw_mrt_desc_t *desc)
{
    if (!pb || !desc || !desc->draw || !desc->fetch || !desc->fetch->layout || !desc->state)
        return false;
    const nvd_draw_params_t *draw = desc->draw;
    const nvd_render_state_t *state = desc->state;
    uint32_t hw_topology = 0;
    if (!to_c597_primitive_topology(desc->primitive_type, &hw_topology))
        return false;
    if (!draw->instances || draw->count < min_vertices_for_topology(desc->primitive_type))
        return false;
    if (!state->viewport_count || state->viewport_count > NVD_MAX_VIEWPORTS ||
        state->scissor_count > NVD_MAX_VIEWPORTS)
        return false;
    for (unsigned i = 0; i < state->viewport_count; i++) {
        const nvd_viewport_t *vp = &state->viewports[i];
        if (!isfinite(vp->x) || !isfinite(vp->y) ||
            !isfinite(vp->x + vp->width) || !isfinite(vp->y + vp->height) ||
            vp->width <= 0 || vp->height <= 0 ||
            !(vp->znear >= 0 && vp->znear <= 1 && vp->zfar >= 0 && vp->zfar <= 1))
            return false;
    }
    if (!desc->vertex_header || (desc->vertex_header & 127) || desc->vertex_header >= (1ULL << 40) ||
        !desc->vertex_cb0 || (desc->vertex_cb0 & 255) || !desc->vertex_gprs || desc->vertex_gprs > 255)
        return false;
    /* Fragment shader is optional for depth-only passes. */
    if (desc->fragment_header) {
        if ((desc->fragment_header & 127) || desc->fragment_header >= (1ULL << 40) ||
            !desc->fragment_cb0 || (desc->fragment_cb0 & 255) ||
            !desc->fragment_gprs || desc->fragment_gprs > 255)
            return false;
    }
    if (desc->checkpoint_va && ((desc->checkpoint_va & 7) || desc->checkpoint_va >= (1ULL << 40)))
        return false;
    bool vis_active = desc->visibility.mode != NVD_VISIBILITY_DISABLED;
    if (vis_active && (!desc->visibility.report_gpu_va ||
                       (desc->visibility.report_gpu_va & 7) ||
                       desc->visibility.report_gpu_va >= (1ULL << 40)))
        return false;

    if (!emit_3d_mrt_and_zt_bindings(pb, desc->color_targets, desc->color_target_count,
                                     &desc->zt_target, desc->surface_width, desc->surface_height))
        return false;
    if (desc->checkpoint_va &&
        !nvd_pushbuf_emit_gpfifo_sem_release(pb, desc->checkpoint_va, 10, true, true))
        return false;

#define M(method, value) do { if (!nvd_pushbuf_mthd1(pb, 0, (method), (value))) return false; } while (0)
    if (desc->pools && desc->pools->tic) {
        uint32_t tic[3] = { (uint32_t)(desc->pools->tic >> 32), (uint32_t)desc->pools->tic, desc->pools->tic_max };
        uint32_t tsc[3] = { (uint32_t)(desc->pools->tsc >> 32), (uint32_t)desc->pools->tsc, desc->pools->tsc_max };
        M(NVC597_WAIT_FOR_IDLE, 0);
        M(NVC597_SET_SAMPLER_BINDING, NVC597_SET_SAMPLER_BINDING_V_INDEPENDENTLY);
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_TEX_HEADER_POOL_A, tic, 3) ||
            !nvd_pushbuf_inc(pb, 0, NVC597_SET_TEX_SAMPLER_POOL_A, tsc, 3))
            return false;
        M(NVC597_INVALIDATE_TEXTURE_HEADER_CACHE, NVC597_INVALIDATE_TEXTURE_HEADER_CACHE_LINES_ALL);
        M(NVC597_INVALIDATE_SAMPLER_CACHE, NVC597_INVALIDATE_SAMPLER_CACHE_LINES_ALL);
        M(NVC597_INVALIDATE_TEXTURE_DATA_CACHE, NVC597_INVALIDATE_TEXTURE_DATA_CACHE_LINES_ALL);
    }

    M(NVC597_SET_SHADER_CACHE_CONTROL, 0);
    M(NVC597_CHECK_SPH_VERSION,
        NVVAL(NVC597, CHECK_SPH_VERSION, CURRENT, 3) |
        NVVAL(NVC597, CHECK_SPH_VERSION, OLDEST_SUPPORTED, 3));
    M(NVC597_CHECK_AAM_VERSION,
        NVVAL(NVC597, CHECK_AAM_VERSION, CURRENT, 2) |
        NVVAL(NVC597, CHECK_AAM_VERSION, OLDEST_SUPPORTED, 2));
    M(NVC597_SET_DA_OUTPUT, NVDEF(NVC597, SET_DA_OUTPUT, VERTEX_ID_USES_ARRAY_START, TRUE));
    M(NVC597_SET_RENDER_ENABLE_CONTROL,
        NVDEF(NVC597, SET_RENDER_ENABLE_CONTROL, CONDITIONAL_LOAD_CONSTANT_BUFFER, FALSE));
    M(NVC597_SET_PS_OUTPUT_SAMPLE_MASK_USAGE,
        NVDEF(NVC597, SET_PS_OUTPUT_SAMPLE_MASK_USAGE, ENABLE, TRUE) |
        NVDEF(NVC597, SET_PS_OUTPUT_SAMPLE_MASK_USAGE, QUALIFY_BY_ANTI_ALIAS_ENABLE, ENABLE));
    M(NVC597_SET_ATTRIBUTE_DEFAULT,
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, COLOR_FRONT_DIFFUSE, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, COLOR_FRONT_SPECULAR, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, GENERIC_VECTOR, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, FIXED_FNC_TEXTURE, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, DX9_COLOR0, VECTOR_0001) |
        NVDEF(NVC597, SET_ATTRIBUTE_DEFAULT, DX9_COLOR1_TO_COLOR15, VECTOR_0000));
    M(NVC597_SET_SHADER_LOCAL_MEMORY_WINDOW, 0xffu << 24);
    M(NVC597_SET_EDGE_FLAG, NVDEF(NVC597, SET_EDGE_FLAG, V, TRUE));
    M(NVC597_SET_DA_PRIMITIVE_RESTART, 0);
    M(NVC597_SET_DA_PRIMITIVE_RESTART_VERTEX_ARRAY, 0);
    M(NVC597_SET_PRIMITIVE_TOPOLOGY_CONTROL,
        NVDEF(NVC597, SET_PRIMITIVE_TOPOLOGY_CONTROL, OVERRIDE, USE_SEPARATE_TOPOLOGY_STATE));
    M(NVC597_SET_PRIMITIVE_TOPOLOGY, hw_topology);
    if (desc->primitive_type == NVD_PRIM_POINT) {
        M(NVC597_SET_POINT_SIZE, float_bits(1.0f));
        M(NVC597_SET_POINT_SPRITE, NVDEF(NVC597, SET_POINT_SPRITE, ENABLE, TRUE));
    }
    M(NVC597_SET_PS_WARP_WATERMARKS,
        NVVAL(NVC597, SET_PS_WARP_WATERMARKS, LOW, 8) |
        NVVAL(NVC597, SET_PS_WARP_WATERMARKS, HIGH, 32 * 2));
    M(NVC597_SET_PS_REGISTER_WATERMARKS,
        NVVAL(NVC597, SET_PS_REGISTER_WATERMARKS, LOW, 0x80) |
        NVVAL(NVC597, SET_PS_REGISTER_WATERMARKS, HIGH, 0x1000));
    M(NVC597_SET_RT_LAYER, NVDEF(NVC597, SET_RT_LAYER, CONTROL, V_SELECTS_LAYER));
    M(NVC597_SET_USER_CLIP_ENABLE, 0);
    M(NVC597_SET_USER_CLIP_OP, 0);
    if (!emit_vertex_fetch(pb, desc->fetch, draw)) return false;

    M(NVC597_SET_RASTER_ENABLE, 1);
    M(NVC597_SET_MESH_CONTROL, 0);
    M(NVC597_OGL_SET_FRONT_FACE, state->front_ccw ?
        NVC597_OGL_SET_FRONT_FACE_V_CCW : NVC597_OGL_SET_FRONT_FACE_V_CW);
    M(NVC597_OGL_SET_CULL, state->cull_front || state->cull_back);
    if (state->cull_front || state->cull_back)
        M(NVC597_OGL_SET_CULL_FACE, state->cull_front ?
            NVC597_OGL_SET_CULL_FACE_V_FRONT : NVC597_OGL_SET_CULL_FACE_V_BACK);
    M(NVC597_SET_FRONT_POLYGON_MODE, state->wireframe ?
        NVC597_SET_FRONT_POLYGON_MODE_V_LINE : NVC597_SET_FRONT_POLYGON_MODE_V_FILL);
    M(NVC597_SET_BACK_POLYGON_MODE, state->wireframe ?
        NVC597_SET_BACK_POLYGON_MODE_V_LINE : NVC597_SET_BACK_POLYGON_MODE_V_FILL);
    if (state->wireframe || desc->primitive_type == NVD_PRIM_LINE ||
        desc->primitive_type == NVD_PRIM_LINE_STRIP) {
        M(NVC597_SET_LINE_WIDTH_FLOAT, float_bits(1.0f));
        M(NVC597_SET_ALIASED_LINE_WIDTH_FLOAT, float_bits(1.0f));
    }
    const bool bias = state->depth_bias != 0 || state->slope_scale != 0;
    M(NVC597_SET_POLY_OFFSET_LINE, bias);
    M(NVC597_SET_POLY_OFFSET_FILL, bias);
    if (bias) {
        M(NVC597_SET_DEPTH_BIAS_CONTROL, NVDEF(NVC597, SET_DEPTH_BIAS_CONTROL, DEPTH_FORMAT_DEPENDENT, TRUE));
        M(NVC597_SET_DEPTH_BIAS, float_bits(state->depth_bias));
        M(NVC597_SET_SLOPE_SCALE_DEPTH_BIAS, float_bits(state->slope_scale));
        M(NVC597_SET_DEPTH_BIAS_CLAMP, float_bits(state->bias_clamp));
    }

    if (!nvd_pushbuf_emit_3d_depth_stencil_state(pb, desc->depth_stencil,
            desc->zt_target.enabled && desc->zt_target.has_depth,
            desc->zt_target.enabled && desc->zt_target.has_stencil,
            state->stencil_front, state->stencil_back))
        return false;

    M(NVC597_SET_ALPHA_TEST, 0);
    if (!nvd_pushbuf_emit_3d_blend_state(pb, desc->blend, desc->color_target_count,
                                         state->blend_color))
        return false;
    M(NVC597_SET_COLOR_CLAMP, 1);

    M(NVC597_SET_ANTI_ALIAS, 0);
    M(NVC597_SET_ANTI_ALIAS_ENABLE, 1);
    M(NVC597_SET_ANTI_ALIAS_ALPHA_CONTROL, 0);
    M(NVC597_SET_HYBRID_ANTI_ALIAS_CONTROL,
        NVVAL(NVC597, SET_HYBRID_ANTI_ALIAS_CONTROL, PASSES, 1) |
        NVDEF(NVC597, SET_HYBRID_ANTI_ALIAS_CONTROL, CENTROID, PER_FRAGMENT));
    M(NVC597_SET_POST_PS_INITIAL_COVERAGE, 1);
    for (unsigned i = 0; i < 16; i++)
        M(NVC597_SET_VARIABLE_PIXEL_RATE_SHADING_CONTROL(i), 0);
    const uint32_t sample_masks[4] = {0xffff, 0xffff, 0xffff, 0xffff};
    if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_SAMPLE_MASK_X0_Y0, sample_masks, 4)) return false;

    M(NVC597_SET_WINDOW_ORIGIN, 0);
    M(NVC597_SET_WINDOW_OFFSET_X, 0);
    M(NVC597_SET_WINDOW_OFFSET_Y, 0);
    M(NVC597_SET_WINDOW_CLIP_ENABLE, 0);
    M(NVC597_SET_CLIP_ID_TEST, 0);
    M(NVC597_SET_VIEWPORT_PIXEL, 0);
    M(NVC597_SET_VIEWPORT_SCALE_OFFSET, 1);
    M(NVC597_SET_VIEWPORT_Z_CLIP, NVC597_SET_VIEWPORT_Z_CLIP_RANGE_ZERO_TO_POSITIVE_W);
    uint32_t clip_mode = state->depth_clamp ?
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, Z_CLIP_RANGE, MIN_Z_MAX_Z) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_CLIP, FRUSTUM_XY_CLIP) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_GUARDBAND_Z, SCALE_256) :
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, MIN_Z_ZERO_MAX_Z_ONE, TRUE) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_CLIP, FRUSTUM_XYZ_CLIP) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, GEOMETRY_GUARDBAND_Z, SCALE_1);
    M(NVC597_SET_VIEWPORT_CLIP_CONTROL, clip_mode |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, PIXEL_MIN_Z, CLAMP) |
        NVDEF(NVC597, SET_VIEWPORT_CLIP_CONTROL, PIXEL_MAX_Z, CLAMP));
    for (unsigned i = 0; i < state->viewport_count; i++)
        if (!emit_viewport(pb, i, &state->viewports[i])) return false;
    for (unsigned i = 0; i < NVD_MAX_VIEWPORTS; i++) {
        const nvd_scissor_rect_t *scissor = &state->scissors[i];
        M(NVC597_SET_SCISSOR_ENABLE(i), i < state->scissor_count);
        if (i >= state->scissor_count) continue;
        uint32_t bounds[2] = {
            NVVAL(NVC597, SET_SCISSOR_HORIZONTAL, XMIN, scissor->x) |
                NVVAL(NVC597, SET_SCISSOR_HORIZONTAL, XMAX, scissor->x + scissor->width),
            NVVAL(NVC597, SET_SCISSOR_VERTICAL, YMIN, scissor->y) |
                NVVAL(NVC597, SET_SCISSOR_VERTICAL, YMAX, scissor->y + scissor->height),
        };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_SCISSOR_HORIZONTAL(i), bounds, 2))
            return false;
    }

    for (unsigned stage = 0; stage < 6; stage++) {
        if (stage == 1 || (stage == 5 && desc->fragment_header)) continue;
        M(NVC597_SET_PIPELINE_SHADER(stage), stage << 4);
    }
    for (unsigned i = 0; i < (desc->fragment_header ? 2U : 1U); i++) {
        unsigned stage = i ? 5 : 1, group = i ? 4 : 0;
        uint64_t address = i ? desc->fragment_header : desc->vertex_header;
        uint64_t cb = i ? desc->fragment_cb0 : desc->vertex_cb0;
        M(NVC597_SET_PIPELINE_SHADER(stage), 1 | (stage << 4));
        uint32_t program[2] = { (uint32_t)(address >> 32), (uint32_t)address };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_PIPELINE_PROGRAM_ADDRESS_A(stage), program, 2))
            return false;
        M(NVC597_SET_PIPELINE_REGISTER_COUNT(stage), i ? desc->fragment_gprs : desc->vertex_gprs);
        M(NVC597_SET_PIPELINE_BINDING(stage), group);
        uint32_t select[3] = { 256, (uint32_t)(cb >> 32), (uint32_t)cb };
        if (!nvd_pushbuf_inc(pb, 0, NVC597_SET_CONSTANT_BUFFER_SELECTOR_A, select, 3))
            return false;
        M(NVC597_BIND_GROUP_CONSTANT_BUFFER(group), 1);
    }

    M(NVC597_SET_SUBTILING_PERF_KNOB_A, 0x20164010);
    M(NVC597_SET_SUBTILING_PERF_KNOB_B, 0x20);
    M(NVC597_SET_API_MANDATED_EARLY_Z, 0);
    M(NVC597_SET_POST_Z_PS_IMASK, 0);
    M(NVC597_SET_ZCULL_BOUNDS, 0);
    M(NVC597_SET_GLOBAL_BASE_VERTEX_INDEX, (uint32_t)draw->base_vertex);
    M(NVC597_SET_VERTEX_ID_BASE, (uint32_t)draw->base_vertex);
    M(NVC597_SET_GLOBAL_BASE_INSTANCE_INDEX, draw->base_instance);
    M(NVC597_INVALIDATE_SHADER_CACHES,
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, INSTRUCTION, TRUE) |
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, DATA, TRUE) |
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, CONSTANT, TRUE) |
        NVDEF(NVC597, INVALIDATE_SHADER_CACHES, FLUSH_DATA, TRUE));

    if (vis_active && !nvd_pushbuf_emit_3d_visibility_begin(pb))
        return false;
    if (desc->checkpoint_va &&
        !nvd_pushbuf_emit_gpfifo_sem_release(pb, desc->checkpoint_va, 50, true, true))
        return false;

    M(NVC597_SET_DRAW_CONTROL_A,
        NVDEF(NVC597, SET_DRAW_CONTROL_A, PRIMITIVE_ID, FIRST) |
        NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ID, FIRST) |
        NVDEF(NVC597, SET_DRAW_CONTROL_A, SPLIT_MODE, NORMAL_BEGIN_NORMAL_END) |
        NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ITERATE_ENABLE, TRUE));
    M(NVC597_SET_DRAW_CONTROL_B, draw->instances);
    if (draw->index_bytes) {
        M(NVC597_DRAW_INDEX_BUFFER_BEGIN_END_A, draw->first);
        M(NVC597_DRAW_INDEX_BUFFER_BEGIN_END_B, draw->count);
    } else {
        M(NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_A, draw->first);
        M(NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B, draw->count);
    }

    if (vis_active && !nvd_pushbuf_emit_3d_visibility_end(pb, desc->visibility.report_gpu_va))
        return false;
    if (desc->checkpoint_va &&
        !nvd_pushbuf_emit_gpfifo_sem_release(pb, desc->checkpoint_va, 60, true, true))
        return false;
#undef M
    return true;
}

bool
nvd_pushbuf_emit_3d_draw_indirect(nvd_pushbuf_t *pb,
                                  nvd_primitive_type_t prim,
                                  uint64_t indirect_gpu_va,
                                  const nvd_draw_indirect_args_t *cpu_args,
                                  uint32_t mme_macro_idx)
{
    /* Mesa nvk_cmd_draw.c:5199-5208 (Turing MME indirect) and direct C597 fallback
     * when indirect buffer is CPU-readable (offline/staged). */
    uint32_t hw_topo = 0;
    if (!pb || !to_c597_primitive_topology(prim, &hw_topo) ||
        !indirect_gpu_va || (indirect_gpu_va & 3ULL) != 0 || indirect_gpu_va >= (1ULL << 40))
        return false;

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_PRIMITIVE_TOPOLOGY_CONTROL,
            NVDEF(NVC597, SET_PRIMITIVE_TOPOLOGY_CONTROL, OVERRIDE, USE_SEPARATE_TOPOLOGY_STATE)) ||
        !nvd_pushbuf_mthd1(pb, 0, NVC597_SET_PRIMITIVE_TOPOLOGY, hw_topo))
        return false;

    if (cpu_args) {
        if (cpu_args->vertex_count == 0 || cpu_args->instance_count == 0)
            return true;
        return nvd_pushbuf_mthd1(pb, 0, NVC597_SET_GLOBAL_BASE_VERTEX_INDEX, 0U) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VERTEX_ID_BASE, 0U) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_GLOBAL_BASE_INSTANCE_INDEX, cpu_args->base_instance) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DRAW_CONTROL_A,
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, PRIMITIVE_ID, FIRST) |
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ID, FIRST) |
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, SPLIT_MODE, NORMAL_BEGIN_NORMAL_END) |
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ITERATE_ENABLE, TRUE)) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DRAW_CONTROL_B, cpu_args->instance_count) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_A, cpu_args->vertex_start) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_DRAW_VERTEX_ARRAY_BEGIN_END_B, cpu_args->vertex_count);
    }

    /* Turing GPU-side MME indirect draw call (nvk_cmd_draw.c:5201-5207). */
    const uint32_t params[5] = {
        (uint32_t)(indirect_gpu_va >> 32),
        (uint32_t)indirect_gpu_va,
        1U,
        0U,
        (uint32_t)sizeof(nvd_draw_indirect_args_t),
    };
    return nvd_pushbuf_one_inc(pb, 0, NVC597_CALL_MME_MACRO(mme_macro_idx), params, 5);
}

bool
nvd_pushbuf_emit_3d_draw_indexed_indirect(nvd_pushbuf_t *pb,
                                          nvd_primitive_type_t prim,
                                          uint64_t index_gpu_va,
                                          uint64_t index_size_bytes,
                                          uint32_t index_bytes,
                                          uint64_t indirect_gpu_va,
                                          const nvd_draw_indexed_indirect_args_t *cpu_args,
                                          uint32_t mme_macro_idx)
{
    /* Mesa nvk_cmd_draw.c:5242-5310, clc597.h index buffer & MME indirect. */
    uint32_t hw_topo = 0;
    if (!pb || !to_c597_primitive_topology(prim, &hw_topo) ||
        (index_bytes != 2 && index_bytes != 4) ||
        !index_gpu_va || (index_gpu_va % index_bytes) != 0 || index_gpu_va >= (1ULL << 40) ||
        !index_size_bytes || index_size_bytes > (1ULL << 40) - index_gpu_va ||
        !indirect_gpu_va || (indirect_gpu_va & 3ULL) != 0 || indirect_gpu_va >= (1ULL << 40))
        return false;

    uint32_t hw_idx_type = (index_bytes == 2)
        ? NVC597_SET_INDEX_BUFFER_E_INDEX_SIZE_TWO_BYTES
        : NVC597_SET_INDEX_BUFFER_E_INDEX_SIZE_FOUR_BYTES;

    if (!nvd_pushbuf_mthd1(pb, 0, NVC597_SET_PRIMITIVE_TOPOLOGY_CONTROL,
            NVDEF(NVC597, SET_PRIMITIVE_TOPOLOGY_CONTROL, OVERRIDE, USE_SEPARATE_TOPOLOGY_STATE)) ||
        !nvd_pushbuf_mthd1(pb, 0, NVC597_SET_PRIMITIVE_TOPOLOGY, hw_topo) ||
        !emit_address(pb, NVC597_SET_INDEX_BUFFER_A, index_gpu_va) ||
        !emit_address(pb, NVC597_SET_INDEX_BUFFER_SIZE_A, index_size_bytes) ||
        !nvd_pushbuf_mthd1(pb, 0, NVC597_SET_INDEX_BUFFER_E, hw_idx_type))
        return false;

    if (cpu_args) {
        if (cpu_args->index_count == 0 || cpu_args->instance_count == 0)
            return true;
        return nvd_pushbuf_mthd1(pb, 0, NVC597_SET_GLOBAL_BASE_VERTEX_INDEX, (uint32_t)cpu_args->base_vertex) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_VERTEX_ID_BASE, (uint32_t)cpu_args->base_vertex) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_GLOBAL_BASE_INSTANCE_INDEX, cpu_args->base_instance) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DRAW_CONTROL_A,
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, PRIMITIVE_ID, FIRST) |
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ID, FIRST) |
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, SPLIT_MODE, NORMAL_BEGIN_NORMAL_END) |
                   NVDEF(NVC597, SET_DRAW_CONTROL_A, INSTANCE_ITERATE_ENABLE, TRUE)) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_SET_DRAW_CONTROL_B, cpu_args->instance_count) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_DRAW_INDEX_BUFFER_BEGIN_END_A, cpu_args->index_start) &&
               nvd_pushbuf_mthd1(pb, 0, NVC597_DRAW_INDEX_BUFFER_BEGIN_END_B, cpu_args->index_count);
    }

    const uint32_t params[5] = {
        (uint32_t)(indirect_gpu_va >> 32),
        (uint32_t)indirect_gpu_va,
        1U,
        0U,
        (uint32_t)sizeof(nvd_draw_indexed_indirect_args_t),
    };
    return nvd_pushbuf_one_inc(pb, 0, NVC597_CALL_MME_MACRO(mme_macro_idx), params, 5);
}

static bool
pb_reserve(nvd_pushbuf_t *pb, size_t needed)
{
    if (!pb || !pb->words || pb->overflowed || pb->count + needed > pb->capacity) {
        if (pb)
            pb->overflowed = true;
        return false;
    }
    return true;
}

bool
nvd_pushbuf_inc(nvd_pushbuf_t *pb,
                uint32_t subch,
                uint32_t method_bytes,
                const uint32_t *data,
                uint16_t count)
{
    if (count == 0 || count > NVD_PB_MAX_COUNT || !data || (method_bytes & 3U) != 0)
        return false;
    if (!pb_reserve(pb, (size_t)1U + count))
        return false;
    pb->words[pb->count++] = nvd_pb_hdr_inc(subch, method_bytes, count);
    memcpy(&pb->words[pb->count], data, (size_t)count * sizeof(uint32_t));
    pb->count += count;
    return true;
}

bool
nvd_pushbuf_non_inc(nvd_pushbuf_t *pb,
                    uint32_t subch,
                    uint32_t method_bytes,
                    const uint32_t *data,
                    uint16_t count)
{
    if (count == 0 || count > NVD_PB_MAX_COUNT || !data || (method_bytes & 3U) != 0)
        return false;
    if (!pb_reserve(pb, (size_t)1U + count))
        return false;
    pb->words[pb->count++] = nvd_pb_hdr_non_inc(subch, method_bytes, count);
    memcpy(&pb->words[pb->count], data, (size_t)count * sizeof(uint32_t));
    pb->count += count;
    return true;
}

bool
nvd_pushbuf_one_inc(nvd_pushbuf_t *pb,
                    uint32_t subch,
                    uint32_t method_bytes,
                    const uint32_t *data,
                    uint16_t count)
{
    if (count == 0 || count > NVD_PB_MAX_COUNT || !data || (method_bytes & 3U) != 0)
        return false;
    if (!pb_reserve(pb, (size_t)1U + count))
        return false;
    pb->words[pb->count++] = nvd_pb_hdr_one_inc(subch, method_bytes, count);
    memcpy(&pb->words[pb->count], data, (size_t)count * sizeof(uint32_t));
    pb->count += count;
    return true;
}

bool
nvd_pushbuf_immd(nvd_pushbuf_t *pb,
                 uint32_t subch,
                 uint32_t method_bytes,
                 uint16_t imm13)
{
    if (imm13 > NVD_PB_MAX_COUNT || (method_bytes & 3U) != 0)
        return false;
    if (!pb_reserve(pb, 1U))
        return false;
    pb->words[pb->count++] = nvd_pb_hdr_immd(subch, method_bytes, imm13);
    return true;
}

bool
nvd_pushbuf_mthd1(nvd_pushbuf_t *pb,
                  uint32_t subch,
                  uint32_t method_bytes,
                  uint32_t value)
{
    return nvd_pushbuf_inc(pb, subch, method_bytes, &value, 1U);
}

bool
nvd_pushbuf_emit_init_subchannels(nvd_pushbuf_t *pb,
                                  uint64_t shared_window_va,
                                  uint64_t local_window_va)
{
    if (!nvd_pushbuf_mthd1(pb, NVD_SUBCH_COMPUTE, NVC5C0_SET_OBJECT, TURING_COMPUTE_A))
        return false;

    const uint32_t shared_win[2] = {
        (uint32_t)NVVAL(NVC5C0, SET_SHADER_SHARED_MEMORY_WINDOW_A, BASE_ADDRESS_UPPER,
                        (shared_window_va >> 32) & 0x1FFFFULL),
        (uint32_t)(shared_window_va & 0xFFFFFFFFULL),
    };
    if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COMPUTE,
                         NVC5C0_SET_SHADER_SHARED_MEMORY_WINDOW_A, shared_win, 2U))
        return false;

    const uint32_t local_win[2] = {
        (uint32_t)NVVAL(NVC5C0, SET_SHADER_LOCAL_MEMORY_WINDOW_A, BASE_ADDRESS_UPPER,
                        (local_window_va >> 32) & 0x1FFFFULL),
        (uint32_t)(local_window_va & 0xFFFFFFFFULL),
    };
    if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COMPUTE,
                         NVC5C0_SET_SHADER_LOCAL_MEMORY_WINDOW_A, local_win, 2U))
        return false;

    if (!nvd_pushbuf_mthd1(pb, NVD_SUBCH_COPY, NVC46F_SET_OBJECT, TURING_DMA_COPY_A))
        return false;

    return true;
}

bool
nvd_pushbuf_emit_invalidate_shader_caches(nvd_pushbuf_t *pb,
                                          bool instruction,
                                          bool data,
                                          bool constant,
                                          bool flush_data)
{
    uint32_t val = 0;
    if (instruction)
        val |= (uint32_t)NVDEF(NVC5C0, INVALIDATE_SHADER_CACHES, INSTRUCTION, TRUE);
    if (data)
        val |= (uint32_t)NVDEF(NVC5C0, INVALIDATE_SHADER_CACHES, DATA, TRUE);
    if (constant)
        val |= (uint32_t)NVDEF(NVC5C0, INVALIDATE_SHADER_CACHES, CONSTANT, TRUE);
    if (flush_data)
        val |= (uint32_t)NVDEF(NVC5C0, INVALIDATE_SHADER_CACHES, FLUSH_DATA, TRUE);

    return nvd_pushbuf_immd(pb, NVD_SUBCH_COMPUTE,
                            NVC5C0_INVALIDATE_SHADER_CACHES, (uint16_t)val);
}

bool
nvd_pushbuf_emit_compute_wfi(nvd_pushbuf_t *pb)
{
    return nvd_pushbuf_immd(pb, NVD_SUBCH_COMPUTE, NVC5C0_WAIT_FOR_IDLE, 0U);
}

// Mesa nvk_queue.c binds independent image and sampler heaps on compute.
// clc5c0.h defines the Turing methods. QMD v2.2 selects independent indices
// and invalidates texture data (nvd_turing_qmd.c).
bool
nvd_pushbuf_emit_compute_pools(nvd_pushbuf_t *pb, const nvd_sample_pools_t *pools)
{
    if (!pools || !pools->tic || !pools->tsc) return false;
    const uint32_t tic[] = {pools->tic >> 32, (uint32_t)pools->tic, pools->tic_max};
    const uint32_t tsc[] = {pools->tsc >> 32, (uint32_t)pools->tsc, pools->tsc_max};
    return nvd_pushbuf_emit_compute_wfi(pb) &&
        nvd_pushbuf_inc(pb, NVD_SUBCH_COMPUTE, NVC5C0_SET_TEX_HEADER_POOL_A, tic, 3) &&
        nvd_pushbuf_immd(pb, NVD_SUBCH_COMPUTE, NVC5C0_INVALIDATE_TEXTURE_HEADER_CACHE_NO_WFI,
                        NVC5C0_INVALIDATE_TEXTURE_HEADER_CACHE_NO_WFI_LINES_ALL) &&
        nvd_pushbuf_inc(pb, NVD_SUBCH_COMPUTE, NVC5C0_SET_TEX_SAMPLER_POOL_A, tsc, 3) &&
        nvd_pushbuf_immd(pb, NVD_SUBCH_COMPUTE, NVC5C0_INVALIDATE_SAMPLER_CACHE_NO_WFI,
                        NVC5C0_INVALIDATE_SAMPLER_CACHE_NO_WFI_LINES_ALL);
}

bool
nvd_pushbuf_emit_compute_dispatch(nvd_pushbuf_t *pb,
                                  uint64_t qmd_gpu_va,
                                  bool invalidate_caches)
{
    if (qmd_gpu_va == 0 || (qmd_gpu_va & 0xFFULL) != 0 || qmd_gpu_va >= (1ULL << 40))
        return false;

    if (invalidate_caches) {
        if (!nvd_pushbuf_emit_invalidate_shader_caches(pb, true, true, true, false))
            return false;
    }

    /* NVC5C0_SEND_PCAS_A takes QMD VA >> 8 (clc5c0.h:356-357). */
    uint32_t pcas_a = (uint32_t)(qmd_gpu_va >> 8);
    if (!nvd_pushbuf_mthd1(pb, NVD_SUBCH_COMPUTE, NVC5C0_SEND_PCAS_A, pcas_a))
        return false;

    /* Turing (NVC5C0) uses SEND_SIGNALING_PCAS_B (0x02BC) with INVALIDATE_TRUE |
     * SCHEDULE_TRUE (clc5c0.h:363-369; nvk_cmd_dispatch.c:344-348). */
    uint16_t pcas_b = (uint16_t)(NVDEF(NVC5C0, SEND_SIGNALING_PCAS_B, INVALIDATE, TRUE) |
                                 NVDEF(NVC5C0, SEND_SIGNALING_PCAS_B, SCHEDULE, TRUE));
    return nvd_pushbuf_immd(pb, NVD_SUBCH_COMPUTE, NVC5C0_SEND_SIGNALING_PCAS_B, pcas_b);
}

bool
nvd_pushbuf_emit_copy_buffer(nvd_pushbuf_t *pb,
                             uint64_t src_gpu_va,
                             uint64_t dst_gpu_va,
                             uint64_t size_bytes)
{
    if (size_bytes == 0)
        return true;
    if (src_gpu_va == 0 || dst_gpu_va == 0 ||
        src_gpu_va >= (1ULL << 49) || dst_gpu_va >= (1ULL << 49))
        return false;

    const uint16_t launch = (uint16_t)(
        NVDEF(NVC5B5, LAUNCH_DMA, DATA_TRANSFER_TYPE, PIPELINED) |
        NVDEF(NVC5B5, LAUNCH_DMA, FLUSH_ENABLE, TRUE) |
        NVDEF(NVC5B5, LAUNCH_DMA, SRC_MEMORY_LAYOUT, PITCH) |
        NVDEF(NVC5B5, LAUNCH_DMA, DST_MEMORY_LAYOUT, PITCH) |
        NVDEF(NVC5B5, LAUNCH_DMA, MULTI_LINE_ENABLE, TRUE) |
        NVDEF(NVC5B5, LAUNCH_DMA, SRC_TYPE, VIRTUAL) |
        NVDEF(NVC5B5, LAUNCH_DMA, DST_TYPE, VIRTUAL));

    uint64_t src = src_gpu_va;
    uint64_t dst = dst_gpu_va;
    uint64_t rem = size_bytes;

    while (rem > 0) {
        uint64_t chunk = rem < NVD_COPY_CHUNK_BYTES ? rem : NVD_COPY_CHUNK_BYTES;

        const uint32_t addrs[4] = {
            (uint32_t)NVVAL(NVC5B5, OFFSET_IN_UPPER, UPPER, (src >> 32) & 0x1FFFFULL),
            (uint32_t)(src & 0xFFFFFFFFULL),
            (uint32_t)NVVAL(NVC5B5, OFFSET_OUT_UPPER, UPPER, (dst >> 32) & 0x1FFFFULL),
            (uint32_t)(dst & 0xFFFFFFFFULL),
        };
        if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COPY, NVC5B5_OFFSET_IN_UPPER, addrs, 4U))
            return false;

        const uint32_t dims[2] = { (uint32_t)chunk, 1U };
        if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COPY, NVC5B5_LINE_LENGTH_IN, dims, 2U))
            return false;

        if (!nvd_pushbuf_immd(pb, NVD_SUBCH_COPY, NVC5B5_LAUNCH_DMA, launch))
            return false;

        src += chunk;
        dst += chunk;
        rem -= chunk;
    }
    return true;
}

bool
nvd_pushbuf_emit_fill_buffer(nvd_pushbuf_t *pb,
                             uint64_t dst_gpu_va,
                             uint64_t size_bytes,
                             uint8_t value)
{
    if (size_bytes == 0)
        return true;
    if (dst_gpu_va == 0 || dst_gpu_va >= (1ULL << 49))
        return false;

    const uint32_t fill32 = (uint32_t)value * 0x01010101U;
    const bool aligned4 = ((dst_gpu_va & 3ULL) == 0) && ((size_bytes & 3ULL) == 0);
    const uint32_t elem_size = aligned4 ? 4U : 1U;

    const uint32_t remap_comp = aligned4
        ? (uint32_t)(NVDEF(NVC5B5, SET_REMAP_COMPONENTS, DST_X, CONST_A) |
                     NVDEF(NVC5B5, SET_REMAP_COMPONENTS, COMPONENT_SIZE, FOUR) |
                     NVDEF(NVC5B5, SET_REMAP_COMPONENTS, NUM_SRC_COMPONENTS, ONE) |
                     NVDEF(NVC5B5, SET_REMAP_COMPONENTS, NUM_DST_COMPONENTS, ONE))
        : (uint32_t)(NVDEF(NVC5B5, SET_REMAP_COMPONENTS, DST_X, CONST_B) |
                     NVDEF(NVC5B5, SET_REMAP_COMPONENTS, COMPONENT_SIZE, ONE) |
                     NVDEF(NVC5B5, SET_REMAP_COMPONENTS, NUM_SRC_COMPONENTS, ONE) |
                     NVDEF(NVC5B5, SET_REMAP_COMPONENTS, NUM_DST_COMPONENTS, ONE));

    const uint32_t remap[3] = { fill32, fill32, remap_comp };
    if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COPY, NVC5B5_SET_REMAP_CONST_A, remap, 3U))
        return false;

    const uint16_t launch = (uint16_t)(
        NVDEF(NVC5B5, LAUNCH_DMA, DATA_TRANSFER_TYPE, PIPELINED) |
        NVDEF(NVC5B5, LAUNCH_DMA, FLUSH_ENABLE, TRUE) |
        NVDEF(NVC5B5, LAUNCH_DMA, SRC_MEMORY_LAYOUT, PITCH) |
        NVDEF(NVC5B5, LAUNCH_DMA, DST_MEMORY_LAYOUT, PITCH) |
        NVDEF(NVC5B5, LAUNCH_DMA, REMAP_ENABLE, TRUE) |
        NVDEF(NVC5B5, LAUNCH_DMA, DST_TYPE, VIRTUAL));

    uint64_t dst = dst_gpu_va;
    uint64_t rem = size_bytes;
    while (rem > 0) {
        uint64_t chunk = rem < NVD_COPY_CHUNK_BYTES ? rem : NVD_COPY_CHUNK_BYTES;
        uint32_t elems = (uint32_t)(chunk / elem_size);

        const uint32_t out_addr[2] = {
            (uint32_t)NVVAL(NVC5B5, OFFSET_OUT_UPPER, UPPER, (dst >> 32) & 0x1FFFFULL),
            (uint32_t)(dst & 0xFFFFFFFFULL),
        };
        if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COPY, NVC5B5_OFFSET_OUT_UPPER, out_addr, 2U))
            return false;

        const uint32_t dims[2] = { elems, 1U };
        if (!nvd_pushbuf_inc(pb, NVD_SUBCH_COPY, NVC5B5_LINE_LENGTH_IN, dims, 2U))
            return false;

        if (!nvd_pushbuf_immd(pb, NVD_SUBCH_COPY, NVC5B5_LAUNCH_DMA, launch))
            return false;

        dst += chunk;
        rem -= chunk;
    }
    return true;
}

bool
nvd_pushbuf_emit_gpfifo_sem_release(nvd_pushbuf_t *pb,
                                    uint64_t sem_gpu_va,
                                    uint64_t payload,
                                    bool is_64bit,
                                    bool wfi)
{
    if (sem_gpu_va == 0 || (sem_gpu_va & 3ULL) != 0 || sem_gpu_va >= (1ULL << 40))
        return false;
    if (is_64bit && (sem_gpu_va & 7ULL) != 0)
        return false;

    uint32_t sem_exec = (uint32_t)(
        NVDEF(NVC56F, SEM_EXECUTE, OPERATION, RELEASE) |
        (wfi ? NVDEF(NVC56F, SEM_EXECUTE, RELEASE_WFI, EN)
             : NVDEF(NVC56F, SEM_EXECUTE, RELEASE_WFI, DIS)) |
        (is_64bit ? NVDEF(NVC56F, SEM_EXECUTE, PAYLOAD_SIZE, 64BIT)
                  : NVDEF(NVC56F, SEM_EXECUTE, PAYLOAD_SIZE, 32BIT)) |
        NVDEF(NVC56F, SEM_EXECUTE, RELEASE_TIMESTAMP, DIS));

    const uint32_t words[5] = {
        (uint32_t)NVVAL(NVC56F, SEM_ADDR_LO, OFFSET, (sem_gpu_va & 0xFFFFFFFFULL) >> 2),
        (uint32_t)NVVAL(NVC56F, SEM_ADDR_HI, OFFSET, (sem_gpu_va >> 32) & 0xFFULL),
        (uint32_t)(payload & 0xFFFFFFFFULL),
        (uint32_t)(payload >> 32),
        sem_exec,
    };

    return nvd_pushbuf_inc(pb, NVD_SUBCH_HOST, NVC56F_SEM_ADDR_LO, words, 5U);
}
