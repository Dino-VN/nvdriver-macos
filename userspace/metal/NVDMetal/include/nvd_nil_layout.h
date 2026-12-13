/* SPDX-License-Identifier: MIT
 *
 * Mesa nil (NVIDIA Image Layout) texture layout helper targeting
 * Turing TU106 (SM 7.5, cls_eng3d = 0xC597).
 */

#ifndef NVD_NIL_LAYOUT_H
#define NVD_NIL_LAYOUT_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct nvd_texture_desc nvd_texture_desc_t;

typedef struct nvd_nil_layout {
    bool valid;
    bool is_linear;
    uint64_t size_B;          /* Total aligned image allocation size in bytes */
    uint32_t align_B;         /* Required GPU virtual address alignment in bytes */
    uint64_t array_stride_B;  /* Stride between array slices in bytes */
    uint32_t row_stride_B;    /* Level 0 row stride in bytes (pitch-linear or 0 for tiled) */
    uint16_t tile_mode;       /* Turing hardware tile_mode (y_log2 << 4 | z_log2 << 8) */
    uint8_t gob_type;         /* nil_gob_type (e.g. NIL_GOB_TYPE_TURING_COLOR2_D) */
    uint32_t gob_height;      /* Height of one GOB in rows (8 for Turing color 2D) */
    uint8_t tile_x_log2;      /* Level 0 tile X dimension log2 in GOBs */
    uint8_t tile_y_log2;      /* Level 0 tile Y dimension log2 in GOBs */
    uint8_t tile_z_log2;      /* Level 0 tile Z dimension log2 in GOBs */
    uint8_t pte_kind;         /* Turing MMU PTE kind */
    uint32_t num_levels;      /* Number of mip levels computed */
} nvd_nil_layout_t;

/* Compute Turing TU106 block-linear (or pitch-linear when linear=true) image
 * layout using Mesa's nil_image_init().
 *
 * Returns true on success and fills *out_layout (with out_layout->valid = true).
 * Returns false if the pixel format or dimensions are unsupported by nil.
 */
bool nvd_nil_compute_layout(const nvd_texture_desc_t *desc,
                            bool linear,
                            nvd_nil_layout_t *out_layout);

/* Linear color subset (<= 8 bytes/texel for legacy 8-byte clear staging) and
 * full color/depth-stencil helpers. Pixel formats use SDK MTLPixelFormat values. */
uint32_t nvd_linear_texel_bytes(uint32_t pixel_format);
uint32_t nvd_color_texel_bytes(uint32_t pixel_format);
uint32_t nvd_nil_color_target(uint32_t pixel_format);
uint32_t nvd_nil_color_target_any(uint32_t pixel_format);
void nvd_pack_clear_color(uint32_t pixel_format, const float color[4], uint8_t pixel[8]);
void nvd_pack_clear_color16(uint32_t pixel_format, const float color[4], uint8_t pixel[16]);

/* Depth/stencil format helpers (Turing C597 SET_ZT_FORMAT via Mesa nil). */
uint32_t nvd_nil_zt_format(uint32_t pixel_format);
uint32_t nvd_nil_zt_texel_bytes(uint32_t pixel_format);
bool nvd_nil_format_has_depth(uint32_t pixel_format);
bool nvd_nil_format_has_stencil(uint32_t pixel_format);

/* Encode a single-level normalized 2D texture view over linear GPU memory. */
bool nvd_nil_linear_texture_descriptor(uint64_t gpu_va, uint32_t width, uint32_t height,
                                       uint32_t pitch, uint32_t pixel_format, uint32_t words[8]);
bool nvd_nil_linear_view_descriptor(uint64_t gpu_va, uint32_t width, uint32_t height,
                                    uint32_t pitch, uint32_t pixel_format, const uint8_t swizzle[4],
                                    uint32_t words[8]);

#ifdef __cplusplus
}
#endif

#endif /* NVD_NIL_LAYOUT_H */
