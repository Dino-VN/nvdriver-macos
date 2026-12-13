/* SPDX-License-Identifier: MIT
 *
 * Turing TU106 GPFIFO pushbuffer encoder & decoder.
 *
 * Hardware method & bitfield citations (Mesa 26.3.1 MIT Nouveau headers):
 *   - src/nouveau/headers/nv_push.h (subchannels, PKHDR inc/non-inc/immd/1inc)
 *   - src/nouveau/headers/nvidia/classes/clc46f.h (TURING_CHANNEL_GPFIFO_A 0xC46F)
 *   - src/nouveau/headers/nvidia/classes/clc56f.h (AMPERE_CHANNEL_GPFIFO_A 0xC56F;
 *     identical DMA/GP_ENTRY/SEM_* offsets to C46F)
 *   - src/nouveau/headers/nvidia/classes/clc5c0.h (TURING_COMPUTE_A 0xC5C0)
 *   - src/nouveau/headers/nvidia/classes/clc5b5.h (TURING_DMA_COPY_A 0xC5B5)
 *   - src/nouveau/vulkan/nvk_cmd_dispatch.c:340-352 (Turing SEND_PCAS_A +
 *     SEND_SIGNALING_PCAS_B vs Ampere+ SEND_SIGNALING_PCAS2_B)
 *   - src/nouveau/vulkan/nvk_cmd_copy.c:373-411,899-950 (C5B5 copy & remap fill)
 *   - core/nv-core/src/channels.rs (Turing GpEntry and method_header encoding)
 *   - core/nv-core/src/gpu/gv100_ce_scrub.rs (CE subchannel 4 & remap fill)
 */

#ifndef NVD_PUSHBUF_H
#define NVD_PUSHBUF_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "nvd_metal_backend.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Fixed hardware subchannels (nv_push.h:68-96, gv100_ce_scrub.rs:9). */
#define NVD_SUBCH_HOST    0U /* GPFIFO host methods (< 0x100: C46F/C56F) */
#define NVD_SUBCH_COMPUTE 1U /* TURING_COMPUTE_A (0xC5C0) */
#define NVD_SUBCH_COPY    4U /* TURING_DMA_COPY_A (0xC5B5) */

/* Turing hardware class IDs. */
#define NVD_CLASS_TURING_GPFIFO_A   0xC46FU
#define NVD_CLASS_AMPERE_GPFIFO_A   0xC56FU
#define NVD_CLASS_TURING_DMA_COPY_A 0xC5B5U
#define NVD_CLASS_TURING_COMPUTE_A  0xC5C0U
#define NVD_CLASS_TURING_3D_A       0xC597U

/* DMA method secondary opcodes (clc46f.h:299-336 / clc56f.h:299-336). */
#define NVD_PB_OP_INC      1U /* NVC56F_DMA_INCR_OPCODE_VALUE */
#define NVD_PB_OP_NON_INC  3U /* NVC56F_DMA_NONINCR_OPCODE_VALUE */
#define NVD_PB_OP_IMMD     4U /* NVC56F_DMA_IMMD_OPCODE_VALUE */
#define NVD_PB_OP_ONE_INC  5U /* NVC56F_DMA_ONEINCR_OPCODE_VALUE */

#define NVD_PB_MAX_COUNT   0x1FFFU /* 13-bit count / immediate field */

/* Common method byte offsets (verified via _Static_assert in nvd_pushbuf.c). */
#define NVD_MTHD_SET_OBJECT                          0x0000U

/* GPFIFO host semaphore methods (clc46f.h:200-241 / clc56f.h:205-246). */
#define NVD_MTHD_C56F_SEM_ADDR_LO                    0x005CU
#define NVD_MTHD_C56F_SEM_ADDR_HI                    0x0060U
#define NVD_MTHD_C56F_SEM_PAYLOAD_LO                 0x0064U
#define NVD_MTHD_C56F_SEM_PAYLOAD_HI                 0x0068U
#define NVD_MTHD_C56F_SEM_EXECUTE                    0x006CU
#define NVD_MTHD_C56F_WFI                            0x0078U

/* Turing Compute A methods (clc5c0.h). */
#define NVD_MTHD_C5C0_WAIT_FOR_IDLE                  0x0110U
#define NVD_MTHD_C5C0_INVALIDATE_SHADER_CACHES       0x021CU
#define NVD_MTHD_C5C0_SET_SHADER_SHARED_MEM_WIN_A    0x02A0U
#define NVD_MTHD_C5C0_SET_SHADER_SHARED_MEM_WIN_B    0x02A4U
#define NVD_MTHD_C5C0_SEND_PCAS_A                    0x02B4U
#define NVD_MTHD_C5C0_SEND_SIGNALING_PCAS_B          0x02BCU
#define NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_WIN_A     0x07B0U
#define NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_WIN_B     0x07B4U

/* Turing DMA Copy A methods (clc5b5.h). */
#define NVD_MTHD_C5B5_LAUNCH_DMA                     0x0300U
#define NVD_MTHD_C5B5_OFFSET_IN_UPPER                0x0400U
#define NVD_MTHD_C5B5_OFFSET_IN_LOWER                0x0404U
#define NVD_MTHD_C5B5_OFFSET_OUT_UPPER               0x0408U
#define NVD_MTHD_C5B5_OFFSET_OUT_LOWER               0x040CU
#define NVD_MTHD_C5B5_PITCH_IN                       0x0410U
#define NVD_MTHD_C5B5_PITCH_OUT                      0x0414U
#define NVD_MTHD_C5B5_LINE_LENGTH_IN                 0x0418U
#define NVD_MTHD_C5B5_LINE_COUNT                     0x041CU
#define NVD_MTHD_C5B5_SET_REMAP_CONST_A              0x0700U
#define NVD_MTHD_C5B5_SET_REMAP_CONST_B              0x0704U
#define NVD_MTHD_C5B5_SET_REMAP_COMPONENTS           0x0708U

typedef struct nvd_pb_hdr_decoded {
    uint32_t op;          /* NVD_PB_OP_* (bits 31:29) */
    uint32_t count_or_imm;/* Count (inc/non-inc/1inc) or immediate data (bits 28:16) */
    uint32_t subch;       /* Subchannel (bits 15:13) */
    uint32_t method;      /* Byte offset (bits 11:0 shifted left by 2) */
} nvd_pb_hdr_decoded_t;

typedef struct nvd_pushbuf {
    uint32_t *words;
    size_t count;
    size_t capacity;
    bool overflowed;
} nvd_pushbuf_t;

/* Method header encoders & decoder. */
uint32_t nvd_pb_hdr_inc(uint32_t subch, uint32_t method_bytes, uint16_t count);
uint32_t nvd_pb_hdr_non_inc(uint32_t subch, uint32_t method_bytes, uint16_t count);
uint32_t nvd_pb_hdr_immd(uint32_t subch, uint32_t method_bytes, uint16_t imm13);
uint32_t nvd_pb_hdr_one_inc(uint32_t subch, uint32_t method_bytes, uint16_t count);
nvd_pb_hdr_decoded_t nvd_pb_hdr_decode(uint32_t hdr);

/* 64-bit GPFIFO ring entry encoder/decoder (clc46f.h:265-278 / clc56f.h:265-278). */
uint64_t nvd_gpfifo_entry_encode(uint64_t pb_gpu_va, uint32_t num_dwords, bool sync_wait);
void nvd_gpfifo_entry_decode(uint64_t entry,
                             uint64_t *out_pb_gpu_va,
                             uint32_t *out_num_dwords,
                             bool *out_sync_wait);

/* Pushbuffer cursor helpers. */
void nvd_pushbuf_init(nvd_pushbuf_t *pb, uint32_t *words, size_t capacity_dwords);
bool nvd_pushbuf_inc(nvd_pushbuf_t *pb,
                     uint32_t subch,
                     uint32_t method_bytes,
                     const uint32_t *data,
                     uint16_t count);
bool nvd_pushbuf_non_inc(nvd_pushbuf_t *pb,
                         uint32_t subch,
                         uint32_t method_bytes,
                         const uint32_t *data,
                         uint16_t count);
bool nvd_pushbuf_one_inc(nvd_pushbuf_t *pb,
                         uint32_t subch,
                         uint32_t method_bytes,
                         const uint32_t *data,
                         uint16_t count);
bool nvd_pushbuf_immd(nvd_pushbuf_t *pb,
                      uint32_t subch,
                      uint32_t method_bytes,
                      uint16_t imm13);
bool nvd_pushbuf_mthd1(nvd_pushbuf_t *pb,
                       uint32_t subch,
                       uint32_t method_bytes,
                       uint32_t value);

/* High-level Turing command emitters. */

/* Bind subchannels 1 (0xC5C0) and 4 (0xC5B5) and configure shared/local windows. */
bool nvd_pushbuf_emit_init_subchannels(nvd_pushbuf_t *pb,
                                       uint64_t shared_window_va,
                                       uint64_t local_window_va);

/* Emit NVC5C0_INVALIDATE_SHADER_CACHES on compute subchannel. */
bool nvd_pushbuf_emit_invalidate_shader_caches(nvd_pushbuf_t *pb,
                                               bool instruction,
                                               bool data,
                                               bool constant,
                                               bool flush_data);

/* Emit NVC5C0_WAIT_FOR_IDLE on compute subchannel. */
bool nvd_pushbuf_emit_compute_wfi(nvd_pushbuf_t *pb);

typedef struct nvd_sample_pools {
    uint64_t tic, tsc;
    uint32_t tic_max, tsc_max;
} nvd_sample_pools_t;

bool nvd_pushbuf_emit_compute_pools(nvd_pushbuf_t *pb, const nvd_sample_pools_t *pools);

/* Emit Turing compute dispatch: optional cache invalidation, SEND_PCAS_A (qmd_va >> 8),
 * and SEND_SIGNALING_PCAS_B (INVALIDATE_TRUE | SCHEDULE_TRUE).
 * Note: Turing (NVC5C0) uses SEND_SIGNALING_PCAS_B (0x02BC); Ampere+ (NVC6C0) added
 * SEND_SIGNALING_PCAS2_B (0x02C0). */
bool nvd_pushbuf_emit_compute_dispatch(nvd_pushbuf_t *pb,
                                       uint64_t qmd_gpu_va,
                                       bool invalidate_caches);

/* Emit Turing DMA Copy A (NVC5B5) linear buffer-to-buffer copy on subchannel 4. */
bool nvd_pushbuf_emit_copy_buffer(nvd_pushbuf_t *pb,
                                  uint64_t src_gpu_va,
                                  uint64_t dst_gpu_va,
                                  uint64_t size_bytes);

/* Emit Turing DMA Copy A (NVC5B5) remap constant fill on subchannel 4. */
bool nvd_pushbuf_emit_fill_buffer(nvd_pushbuf_t *pb,
                                  uint64_t dst_gpu_va,
                                  uint64_t size_bytes,
                                  uint8_t value);

/* Emit Turing GPFIFO host semaphore release (NVC46F/NVC56F SEM_ADDR_LO..SEM_EXECUTE). */
bool nvd_pushbuf_emit_gpfifo_sem_release(nvd_pushbuf_t *pb,
                                         uint64_t sem_gpu_va,
                                         uint64_t payload,
                                         bool is_64bit,
                                         bool wfi);

/* Initialize fragment helper loads on the C597 context. */
bool nvd_pushbuf_emit_3d_helper_init(nvd_pushbuf_t *pb);
bool nvd_mme_helper_self_test(void);
/* Clear one 2D linear RGBA8/BGRA8 target. */
bool nvd_pushbuf_emit_3d_clear(nvd_pushbuf_t *pb, uint64_t color_gpu_va,
                               uint32_t width, uint32_t height,
                               uint32_t row_pitch, uint32_t pixel_format,
                               const float clear_color[4]);
/* Optional checkpoint VA uses host WFI releases: 10=target/clear complete,
 * 50=shader/raster state complete, 60=draw complete. Zero disables checkpoints. */
struct nvd_sampler_desc;

typedef enum nvd_vertex_type {
    NVD_VERTEX_FLOAT, NVD_VERTEX_UINT, NVD_VERTEX_SINT, NVD_VERTEX_UNORM, NVD_VERTEX_SNORM,
} nvd_vertex_type_t;

typedef struct nvd_vertex_format {
    unsigned bits, lanes;
    nvd_vertex_type_t type;
    bool swap_rb;
} nvd_vertex_format_t;

bool nvd_vertex_attribute(nvd_vertex_layout_t *layout, unsigned index, unsigned stream,
    uint64_t offset, uint64_t stride, bool per_instance, uint32_t divisor, nvd_vertex_format_t format);

typedef struct nvd_fetch_range {
    uint64_t address, size;
} nvd_fetch_range_t;

typedef struct nvd_vertex_fetch {
    const nvd_vertex_layout_t *layout;
    nvd_fetch_range_t streams[NVD_MAX_BUFFER_BINDINGS], indices;
    uint64_t zero_page;
} nvd_vertex_fetch_t;
/* --------------------------------------------------------------------------
 * Metal 3 direct graphics state descriptors & C597 Turing emitters:
 * MRT (up to 8 color targets), ZT depth/stencil targets & two-sided state,
 * per-target blend/write masks, 5 primitive topologies, full Turing TSC
 * sampler encoding, visibility queries (ZPASS_PIXEL_CNT64), and indirect draw.
 * -------------------------------------------------------------------------- */

#define NVD_MAX_COLOR_TARGETS 8U

/* Primitive topologies matching Metal MTLPrimitiveType (MTLRenderCommandEncoder.h). */
typedef enum nvd_primitive_type {
    NVD_PRIM_POINT          = 0, /* NVC597_SET_PRIMITIVE_TOPOLOGY_V_POINTLIST */
    NVD_PRIM_LINE           = 1, /* NVC597_SET_PRIMITIVE_TOPOLOGY_V_LINELIST */
    NVD_PRIM_LINE_STRIP     = 2, /* NVC597_SET_PRIMITIVE_TOPOLOGY_V_LINESTRIP */
    NVD_PRIM_TRIANGLE       = 3, /* NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLELIST */
    NVD_PRIM_TRIANGLE_STRIP = 4, /* NVC597_SET_PRIMITIVE_TOPOLOGY_V_TRIANGLESTRIP */
} nvd_primitive_type_t;

/* Blend operations matching Metal MTLBlendOperation (MTLRenderPipeline.h). */
typedef enum nvd_blend_op {
    NVD_BLEND_OP_ADD              = 0,
    NVD_BLEND_OP_SUBTRACT         = 1,
    NVD_BLEND_OP_REVERSE_SUBTRACT = 2,
    NVD_BLEND_OP_MIN              = 3,
    NVD_BLEND_OP_MAX              = 4,
} nvd_blend_op_t;

/* Blend factors matching Metal MTLBlendFactor (MTLRenderPipeline.h). */
typedef enum nvd_blend_factor {
    NVD_BLEND_FACTOR_ZERO                     = 0,
    NVD_BLEND_FACTOR_ONE                      = 1,
    NVD_BLEND_FACTOR_SRC_COLOR                = 2,
    NVD_BLEND_FACTOR_ONE_MINUS_SRC_COLOR      = 3,
    NVD_BLEND_FACTOR_SRC_ALPHA                = 4,
    NVD_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA      = 5,
    NVD_BLEND_FACTOR_DST_COLOR                = 6,
    NVD_BLEND_FACTOR_ONE_MINUS_DST_COLOR      = 7,
    NVD_BLEND_FACTOR_DST_ALPHA                = 8,
    NVD_BLEND_FACTOR_ONE_MINUS_DST_ALPHA      = 9,
    NVD_BLEND_FACTOR_SRC_ALPHA_SATURATED      = 10,
    NVD_BLEND_FACTOR_BLEND_COLOR              = 11,
    NVD_BLEND_FACTOR_ONE_MINUS_BLEND_COLOR    = 12,
    NVD_BLEND_FACTOR_BLEND_ALPHA              = 13,
    NVD_BLEND_FACTOR_ONE_MINUS_BLEND_ALPHA    = 14,
    NVD_BLEND_FACTOR_SRC1_COLOR               = 15,
    NVD_BLEND_FACTOR_ONE_MINUS_SRC1_COLOR     = 16,
    NVD_BLEND_FACTOR_SRC1_ALPHA               = 17,
    NVD_BLEND_FACTOR_ONE_MINUS_SRC1_ALPHA     = 18,
} nvd_blend_factor_t;

/* Per-channel color write mask bits (converted to C597 SET_CT_WRITE R/G/B/A). */
#define NVD_COLOR_WRITE_R (1U << 0)
#define NVD_COLOR_WRITE_G (1U << 1)
#define NVD_COLOR_WRITE_B (1U << 2)
#define NVD_COLOR_WRITE_A (1U << 3)
#define NVD_COLOR_WRITE_ALL 0xFU

typedef struct nvd_blend_target_state {
    bool enabled;
    nvd_blend_op_t rgb_op;
    nvd_blend_op_t alpha_op;
    nvd_blend_factor_t src_rgb;
    nvd_blend_factor_t dst_rgb;
    nvd_blend_factor_t src_alpha;
    nvd_blend_factor_t dst_alpha;
    uint8_t write_mask; /* NVD_COLOR_WRITE_* bitmask */
} nvd_blend_target_state_t;

/* Compare functions matching Metal MTLCompareFunction (MTLDepthStencil.h). */
typedef enum nvd_compare_func {
    NVD_CMP_NEVER         = 0,
    NVD_CMP_LESS          = 1,
    NVD_CMP_EQUAL         = 2,
    NVD_CMP_LESS_EQUAL    = 3,
    NVD_CMP_GREATER       = 4,
    NVD_CMP_NOT_EQUAL     = 5,
    NVD_CMP_GREATER_EQUAL = 6,
    NVD_CMP_ALWAYS        = 7,
} nvd_compare_func_t;

/* Stencil operations matching Metal MTLStencilOperation (MTLDepthStencil.h). */
typedef enum nvd_stencil_op {
    NVD_STENCIL_KEEP            = 0,
    NVD_STENCIL_ZERO            = 1,
    NVD_STENCIL_REPLACE         = 2,
    NVD_STENCIL_INCREMENT_CLAMP = 3,
    NVD_STENCIL_DECREMENT_CLAMP = 4,
    NVD_STENCIL_INVERT          = 5,
    NVD_STENCIL_INCREMENT_WRAP  = 6,
    NVD_STENCIL_DECREMENT_WRAP  = 7,
} nvd_stencil_op_t;

typedef struct nvd_stencil_face_state {
    nvd_compare_func_t compare;
    nvd_stencil_op_t fail_op;
    nvd_stencil_op_t depth_fail_op;
    nvd_stencil_op_t pass_op;
    uint8_t read_mask;
    uint8_t write_mask;
} nvd_stencil_face_state_t;

typedef struct nvd_depth_stencil_state {
    bool depth_test_enable;
    bool depth_write_enable;
    nvd_compare_func_t depth_compare;
    bool stencil_test_enable;
    nvd_stencil_face_state_t front;
    nvd_stencil_face_state_t back;
} nvd_depth_stencil_state_t;

/* One color render target slot (linear or block-linear). */
typedef struct nvd_color_target_desc {
    bool enabled;
    bool is_block_linear;
    uint64_t gpu_va;
    uint32_t width;
    uint32_t height;
    uint32_t pitch;          /* Pitch in bytes (linear) or row stride in elements (block-linear) */
    uint32_t pixel_format;   /* Metal MTLPixelFormat */
    uint8_t tile_y_log2;     /* Block-linear GOB height log2 (nil_tiling.y_log2) */
    uint8_t tile_z_log2;     /* Block-linear GOB depth log2 (nil_tiling.z_log2) */
    uint32_t layer_count;    /* 0 or 1 for 2D; > 1 for array/3D */
    uint32_t base_layer;
    uint64_t array_stride_B;
    bool is_3d;
    bool clear_enable;
    float clear_color[4];
} nvd_color_target_desc_t;

/* Depth/stencil (ZT) attachment descriptor (Turing C597 SET_ZT_*). */
typedef struct nvd_zt_target_desc {
    bool enabled;
    bool has_depth;
    bool has_stencil;
    uint64_t gpu_va;
    uint32_t width;
    uint32_t height;
    uint32_t row_stride_el;  /* Row stride in texels (0 defaults to width) */
    uint32_t pixel_format;   /* Metal MTLPixelFormat (Depth32Float, Depth24Unorm_Stencil8, etc.) */
    uint8_t tile_y_log2;     /* Block-linear GOB height log2 (nil_tiling.y_log2) */
    uint32_t layer_count;    /* 0 or 1 for 2D */
    uint32_t base_layer;
    uint64_t array_stride_B;
    bool clear_depth;
    bool clear_stencil;
    float clear_z;
    uint8_t clear_s;
} nvd_zt_target_desc_t;

typedef enum nvd_visibility_mode {
    NVD_VISIBILITY_DISABLED = 0,
    NVD_VISIBILITY_BOOLEAN  = 1,
    NVD_VISIBILITY_COUNTING = 2,
} nvd_visibility_mode_t;

typedef struct nvd_visibility_query {
    nvd_visibility_mode_t mode;
    uint64_t report_gpu_va; /* 16-byte aligned (or 8-byte for 64-bit counter slot) */
} nvd_visibility_query_t;

/* Extended sampler descriptor covering full Metal MTLSamplerDescriptor -> Turing TSC. */
typedef enum nvd_sampler_address_ex {
    NVD_SAMPLER_EX_CLAMP_TO_EDGE        = 0,
    NVD_SAMPLER_EX_MIRROR_CLAMP_TO_EDGE = 1,
    NVD_SAMPLER_EX_REPEAT               = 2,
    NVD_SAMPLER_EX_MIRROR_REPEAT        = 3,
    NVD_SAMPLER_EX_CLAMP_TO_ZERO        = 4,
    NVD_SAMPLER_EX_CLAMP_TO_BORDER      = 5,
} nvd_sampler_address_ex_t;

typedef enum nvd_sampler_mip_filter {
    NVD_MIP_FILTER_NONE    = 0, /* MTLSamplerMipFilterNotMipmapped */
    NVD_MIP_FILTER_NEAREST = 1, /* MTLSamplerMipFilterNearest */
    NVD_MIP_FILTER_LINEAR  = 2, /* MTLSamplerMipFilterLinear */
} nvd_sampler_mip_filter_t;

typedef enum nvd_sampler_border_color {
    NVD_BORDER_TRANSPARENT_BLACK = 0, /* {0, 0, 0, 0} */
    NVD_BORDER_OPAQUE_BLACK      = 1, /* {0, 0, 0, 1} */
    NVD_BORDER_OPAQUE_WHITE      = 2, /* {1, 1, 1, 1} */
} nvd_sampler_border_color_t;

typedef enum nvd_sampler_reduction_mode {
    NVD_REDUCTION_WEIGHTED_AVG = 0,
    NVD_REDUCTION_MINIMUM      = 1,
    NVD_REDUCTION_MAXIMUM      = 2,
} nvd_sampler_reduction_mode_t;

typedef struct nvd_sampler_desc_ex {
    nvd_sampler_address_ex_t address[3];
    bool min_linear;
    bool mag_linear;
    nvd_sampler_mip_filter_t mip_filter;
    bool normalized_coordinates;
    uint32_t max_anisotropy;
    float lod_min_clamp;
    float lod_max_clamp;
    float lod_bias;
    bool compare_enable;
    nvd_compare_func_t compare_func;
    nvd_sampler_border_color_t border_color;
    nvd_sampler_reduction_mode_t reduction_mode;
} nvd_sampler_desc_ex_t;

/* Indirect draw argument layouts matching Metal SDK headers. */
typedef struct nvd_draw_indirect_args {
    uint32_t vertex_count;
    uint32_t instance_count;
    uint32_t vertex_start;
    uint32_t base_instance;
} nvd_draw_indirect_args_t;

typedef struct nvd_draw_indexed_indirect_args {
    uint32_t index_count;
    uint32_t instance_count;
    uint32_t index_start;
    int32_t  base_vertex;
    uint32_t base_instance;
} nvd_draw_indexed_indirect_args_t;

/* Complete Turing C597 3D draw descriptor (MRT + ZT + DS + blend + raster + visibility). */
typedef struct nvd_draw_mrt_desc {
    nvd_color_target_desc_t color_targets[NVD_MAX_COLOR_TARGETS];
    uint32_t color_target_count;
    nvd_zt_target_desc_t zt_target;
    uint32_t surface_width;
    uint32_t surface_height;
    uint64_t vertex_header;
    uint64_t fragment_header;
    uint32_t vertex_gprs;
    uint32_t fragment_gprs;
    uint64_t vertex_cb0;
    uint64_t fragment_cb0;
    nvd_primitive_type_t primitive_type;
    const nvd_draw_params_t *draw;
    const nvd_vertex_fetch_t *fetch;
    nvd_blend_target_state_t blend[NVD_MAX_COLOR_TARGETS];
    const nvd_depth_stencil_state_t *depth_stencil; /* NULL = depth/stencil disabled */
    const nvd_render_state_t *state;
    const nvd_sample_pools_t *pools;
    nvd_visibility_query_t visibility;
    uint64_t checkpoint_va;
} nvd_draw_mrt_desc_t;

bool nvd_pushbuf_emit_3d_barrier(nvd_pushbuf_t *pb);
bool nvd_encode_sampler(const struct nvd_sampler_desc *sampler, uint32_t words[8]);
bool nvd_encode_sampler_ex(const nvd_sampler_desc_ex_t *sampler, uint32_t words[8]);

/* Bind up to 8 MRT color targets + optional ZT attachment, and execute all
 * requested color/depth/stencil clears via C597 CLEAR_SURFACE. */
bool nvd_pushbuf_emit_3d_mrt_clear(nvd_pushbuf_t *pb,
                                   const nvd_color_target_desc_t *color_targets,
                                   uint32_t color_target_count,
                                   const nvd_zt_target_desc_t *zt_target,
                                   uint32_t surface_width,
                                   uint32_t surface_height);

/* Emit C597 depth & two-sided stencil test/write/func/op/mask/ref state. */
bool nvd_pushbuf_emit_3d_depth_stencil_state(nvd_pushbuf_t *pb,
                                             const nvd_depth_stencil_state_t *ds,
                                             bool has_depth,
                                             bool has_stencil,
                                             uint8_t stencil_ref_front,
                                             uint8_t stencil_ref_back);

/* Emit C597 per-target blend enable, equations/factors, write masks & CT_SELECT. */
bool nvd_pushbuf_emit_3d_blend_state(nvd_pushbuf_t *pb,
                                     const nvd_blend_target_state_t *targets,
                                     uint32_t target_count,
                                     const float blend_color[4]);

/* Emit C597 ZPASS_PIXEL_CNT64 occlusion/visibility query begin & end reports. */
bool nvd_pushbuf_emit_3d_visibility_begin(nvd_pushbuf_t *pb);
bool nvd_pushbuf_emit_3d_visibility_end(nvd_pushbuf_t *pb, uint64_t report_gpu_va);

/* Emit full Turing C597 draw supporting MRT (0..8), ZT, depth/stencil state,
 * per-target blending/write masks, all 5 topologies, and visibility queries. */
bool nvd_pushbuf_emit_3d_draw_mrt(nvd_pushbuf_t *pb, const nvd_draw_mrt_desc_t *desc);

/* Emit Turing C597 indirect draw (non-indexed / indexed). When cpu_args is
 * provided (offline/staged CPU-readable buffer), emits direct C597 launch
 * methods; otherwise emits a Turing MME indirect draw call (CALL_MME_MACRO). */
bool nvd_pushbuf_emit_3d_draw_indirect(nvd_pushbuf_t *pb,
                                       nvd_primitive_type_t prim,
                                       uint64_t indirect_gpu_va,
                                       const nvd_draw_indirect_args_t *cpu_args,
                                       uint32_t mme_macro_idx);
bool nvd_pushbuf_emit_3d_draw_indexed_indirect(nvd_pushbuf_t *pb,
                                               nvd_primitive_type_t prim,
                                               uint64_t index_gpu_va,
                                               uint64_t index_size_bytes,
                                               uint32_t index_bytes,
                                               uint64_t indirect_gpu_va,
                                               const nvd_draw_indexed_indirect_args_t *cpu_args,
                                               uint32_t mme_macro_idx);

/* Legacy 1-target draw helper (retained for compatibility with existing callers). */
bool nvd_pushbuf_emit_3d_draw(nvd_pushbuf_t *pb, uint64_t va, uint32_t width, uint32_t height,
    uint32_t pitch, uint32_t pixel_format, uint64_t vertex_header, uint64_t fragment_header,
    uint32_t vertex_gprs, uint32_t fragment_gprs, uint64_t vertex_cb0, uint64_t fragment_cb0,
    const nvd_draw_params_t *draw, const nvd_vertex_fetch_t *fetch,
    bool triangle_strip, bool premultiplied_alpha, uint64_t checkpoint_va,
    const nvd_sample_pools_t *pools,
    const struct nvd_render_state *state);

#ifdef __cplusplus
}
#endif

#endif /* NVD_PUSHBUF_H */
