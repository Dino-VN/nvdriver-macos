/* SPDX-License-Identifier: MIT
 * Packed host storage for both backends. MTLTexture.h defines array slices,
 * cube faces, mip levels and image strides. This is not a GPU tile layout.
 */
#ifndef NVD_TEXTURE_SHADOW_H
#define NVD_TEXTURE_SHADOW_H
#include "nvd_metal_backend.h"
#include <string.h>

static inline uint32_t nvd_mip_extent(uint32_t n, unsigned level)
{
    return (n >> level) ? (n >> level) : 1;
}

static inline size_t nvd_shadow_offset(const nvd_texture_desc_t *t, unsigned levels)
{
    size_t offset = 0;
    for (unsigned l = 0; l < levels; l++)
        offset += (size_t)nvd_mip_extent(t->width, l) * nvd_mip_extent(t->height, l) *
                  nvd_mip_extent(t->depth, l) * t->bytes_per_pixel;
    return offset;
}

static inline size_t nvd_shadow_size(const nvd_texture_desc_t *t)
{
    if (!t->mipmap_level_count || t->mipmap_level_count > 15 || !t->array_length ||
        t->array_length > 2048 || t->width > 16384 || t->height > 16384 ||
        t->depth > 2048 || !t->bytes_per_pixel || t->bytes_per_pixel > 16)
        return 0;
    // MTLTextureTypeCube and MTLTextureTypeCubeArray (MTLTexture.h).
    unsigned faces = (t->texture_type == 5 || t->texture_type == 6) ? 6 : 1;
    return nvd_shadow_offset(t, t->mipmap_level_count) * t->array_length * faces;
}

static inline int nvd_shadow_transfer(const nvd_texture_desc_t *t, uint8_t *data, size_t length,
    unsigned level, unsigned slice, unsigned x, unsigned y, unsigned z,
    unsigned w, unsigned h, unsigned d, void *bytes, size_t row, size_t image, bool upload)
{
    if (!bytes || !data || level >= t->mipmap_level_count || !w || !h || !d) return -1;
    size_t stride = nvd_shadow_offset(t, t->mipmap_level_count);
    unsigned width = nvd_mip_extent(t->width, level), height = nvd_mip_extent(t->height, level);
    unsigned depth = nvd_mip_extent(t->depth, level);
    if (!stride || slice >= length / stride || x >= width || w > width - x ||
        y >= height || h > height - y || z >= depth || d > depth - z) return -1;
    size_t bpp = t->bytes_per_pixel, span = w * bpp;
    if (!row) row = span;
    if (row < span || row > SIZE_MAX / h) return -1;
    if (!image) image = row * h;
    if (d > 1 && (image < row * h || image > SIZE_MAX / d)) return -1;
    data += stride * slice + nvd_shadow_offset(t, level);
    for (unsigned k = 0; k < d; k++) {
        for (unsigned j = 0; j < h; j++) {
            uint8_t *pixel = data + ((((size_t)z + k) * height + y + j) * width + x) * bpp;
            uint8_t *external = (uint8_t *)bytes + k * image + j * row;
            if (upload) memcpy(pixel, external, span);
            else memcpy(external, pixel, span);
        }
    }
    return 0;
}
#endif
