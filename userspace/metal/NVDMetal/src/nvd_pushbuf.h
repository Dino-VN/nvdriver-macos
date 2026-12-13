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
bool nvd_pushbuf_emit_3d_barrier(nvd_pushbuf_t *pb);
bool nvd_encode_sampler(const struct nvd_sampler_desc *sampler, uint32_t words[8]);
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
