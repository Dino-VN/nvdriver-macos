/* SPDX-License-Identifier: MIT
 *
 * Mesa nil (NVIDIA Image Layout) texture layout helper targeting
 * Turing TU106 (SM 7.5, PCI 10de:1f08, cls_eng3d = 0xC597).
 *
 * Sources:
 *   - Mesa 26.3.1 src/nouveau/nil/nil.h (nil_image_init, nil_gob_type_height)
 *   - MacOSX SDK Metal/MTLPixelFormat.h & Metal/MTLTexture.h enum values
 */

#include "nvd_nil_layout.h"
#include "nvd_metal_backend.h"

#include <string.h>

#include "nouveau/headers/nv_device_info.h"
#include "nouveau/nil/nil.h"
#include "util/format/u_format.h"

/* Apple Metal MTLPixelFormat numeric values (MacOSX SDK MTLPixelFormat.h). */
enum {
    NVD_MTL_PF_A8Unorm           = 1,
    NVD_MTL_PF_R8Unorm           = 10,
    NVD_MTL_PF_R8Snorm           = 12,
    NVD_MTL_PF_R8Uint            = 13,
    NVD_MTL_PF_R8Sint            = 14,
    NVD_MTL_PF_R16Unorm          = 20,
    NVD_MTL_PF_R16Snorm          = 22,
    NVD_MTL_PF_R16Uint           = 23,
    NVD_MTL_PF_R16Sint           = 24,
    NVD_MTL_PF_R16Float          = 25,
    NVD_MTL_PF_RG8Unorm          = 30,
    NVD_MTL_PF_RG8Snorm          = 32,
    NVD_MTL_PF_RG8Uint           = 33,
    NVD_MTL_PF_RG8Sint           = 34,
    NVD_MTL_PF_R32Uint           = 53,
    NVD_MTL_PF_R32Sint           = 54,
    NVD_MTL_PF_R32Float          = 55,
    NVD_MTL_PF_RG16Unorm         = 60,
    NVD_MTL_PF_RG16Snorm         = 62,
    NVD_MTL_PF_RG16Uint          = 63,
    NVD_MTL_PF_RG16Sint          = 64,
    NVD_MTL_PF_RG16Float         = 65,
    NVD_MTL_PF_RGBA8Unorm        = 70,
    NVD_MTL_PF_RGBA8Unorm_sRGB   = 71,
    NVD_MTL_PF_RGBA8Snorm        = 72,
    NVD_MTL_PF_RGBA8Uint         = 73,
    NVD_MTL_PF_RGBA8Sint         = 74,
    NVD_MTL_PF_BGRA8Unorm        = 80,
    NVD_MTL_PF_BGRA8Unorm_sRGB   = 81,
    NVD_MTL_PF_RGB10A2Unorm      = 90,
    NVD_MTL_PF_RGB10A2Uint       = 91,
    NVD_MTL_PF_RG11B10Float      = 92,
    NVD_MTL_PF_RGB9E5Float       = 93,
    NVD_MTL_PF_BGR10A2Unorm      = 94,
    NVD_MTL_PF_RG32Uint          = 103,
    NVD_MTL_PF_RG32Sint          = 104,
    NVD_MTL_PF_RG32Float         = 105,
    NVD_MTL_PF_RGBA16Unorm       = 110,
    NVD_MTL_PF_RGBA16Snorm       = 112,
    NVD_MTL_PF_RGBA16Uint        = 113,
    NVD_MTL_PF_RGBA16Sint        = 114,
    NVD_MTL_PF_RGBA16Float       = 115,
    NVD_MTL_PF_RGBA32Uint        = 123,
    NVD_MTL_PF_RGBA32Sint        = 124,
    NVD_MTL_PF_RGBA32Float       = 125,
    NVD_MTL_PF_Depth16Unorm      = 250,
    NVD_MTL_PF_Depth32Float      = 252,
    NVD_MTL_PF_Stencil8          = 253,
    NVD_MTL_PF_Depth24Unorm_Stencil8 = 255,
    NVD_MTL_PF_Depth32Float_Stencil8 = 260,
    NVD_MTL_PF_X32_Stencil8          = 261,
    NVD_MTL_PF_X24_Stencil8          = 262,
};

/* Apple Metal MTLTextureType numeric values (MacOSX SDK MTLTexture.h). */
enum {
    NVD_MTL_TEX_1D               = 0,
    NVD_MTL_TEX_1DArray          = 1,
    NVD_MTL_TEX_2D               = 2,
    NVD_MTL_TEX_2DArray          = 3,
    NVD_MTL_TEX_2DMultisample    = 4,
    NVD_MTL_TEX_Cube             = 5,
    NVD_MTL_TEX_CubeArray        = 6,
    NVD_MTL_TEX_3D               = 7,
    NVD_MTL_TEX_2DMultisampleArray = 8,
};

static enum pipe_format
mtl_pixel_format_to_pipe(uint32_t mtl_fmt)
{
    switch (mtl_fmt) {
    case NVD_MTL_PF_A8Unorm:         return PIPE_FORMAT_A8_UNORM;
    case NVD_MTL_PF_RGB10A2Unorm:    return PIPE_FORMAT_R10G10B10A2_UNORM;
    case NVD_MTL_PF_RGB10A2Uint:     return PIPE_FORMAT_R10G10B10A2_UINT;
    case NVD_MTL_PF_RG11B10Float:    return PIPE_FORMAT_R11G11B10_FLOAT;
    case NVD_MTL_PF_RGB9E5Float:     return PIPE_FORMAT_R9G9B9E5_FLOAT;
    case NVD_MTL_PF_BGR10A2Unorm:    return PIPE_FORMAT_B10G10R10A2_UNORM;
    case NVD_MTL_PF_R8Unorm:         return PIPE_FORMAT_R8_UNORM;
    case NVD_MTL_PF_R8Snorm:         return PIPE_FORMAT_R8_SNORM;
    case NVD_MTL_PF_R8Uint:          return PIPE_FORMAT_R8_UINT;
    case NVD_MTL_PF_R8Sint:          return PIPE_FORMAT_R8_SINT;
    case NVD_MTL_PF_R16Unorm:        return PIPE_FORMAT_R16_UNORM;
    case NVD_MTL_PF_R16Snorm:        return PIPE_FORMAT_R16_SNORM;
    case NVD_MTL_PF_R16Uint:         return PIPE_FORMAT_R16_UINT;
    case NVD_MTL_PF_R16Sint:         return PIPE_FORMAT_R16_SINT;
    case NVD_MTL_PF_R16Float:        return PIPE_FORMAT_R16_FLOAT;
    case NVD_MTL_PF_RG8Unorm:        return PIPE_FORMAT_R8G8_UNORM;
    case NVD_MTL_PF_RG8Snorm:        return PIPE_FORMAT_R8G8_SNORM;
    case NVD_MTL_PF_RG8Uint:         return PIPE_FORMAT_R8G8_UINT;
    case NVD_MTL_PF_RG8Sint:         return PIPE_FORMAT_R8G8_SINT;
    case NVD_MTL_PF_R32Uint:         return PIPE_FORMAT_R32_UINT;
    case NVD_MTL_PF_R32Sint:         return PIPE_FORMAT_R32_SINT;
    case NVD_MTL_PF_R32Float:        return PIPE_FORMAT_R32_FLOAT;
    case NVD_MTL_PF_RG16Unorm:       return PIPE_FORMAT_R16G16_UNORM;
    case NVD_MTL_PF_RG16Snorm:       return PIPE_FORMAT_R16G16_SNORM;
    case NVD_MTL_PF_RG16Uint:        return PIPE_FORMAT_R16G16_UINT;
    case NVD_MTL_PF_RG16Sint:        return PIPE_FORMAT_R16G16_SINT;
    case NVD_MTL_PF_RG16Float:       return PIPE_FORMAT_R16G16_FLOAT;
    case NVD_MTL_PF_RGBA8Unorm:      return PIPE_FORMAT_R8G8B8A8_UNORM;
    case NVD_MTL_PF_RGBA8Unorm_sRGB: return PIPE_FORMAT_R8G8B8A8_SRGB;
    case NVD_MTL_PF_RGBA8Snorm:      return PIPE_FORMAT_R8G8B8A8_SNORM;
    case NVD_MTL_PF_RGBA8Uint:       return PIPE_FORMAT_R8G8B8A8_UINT;
    case NVD_MTL_PF_RGBA8Sint:       return PIPE_FORMAT_R8G8B8A8_SINT;
    case NVD_MTL_PF_BGRA8Unorm:      return PIPE_FORMAT_B8G8R8A8_UNORM;
    case NVD_MTL_PF_BGRA8Unorm_sRGB: return PIPE_FORMAT_B8G8R8A8_SRGB;
    case NVD_MTL_PF_RG32Uint:        return PIPE_FORMAT_R32G32_UINT;
    case NVD_MTL_PF_RG32Sint:        return PIPE_FORMAT_R32G32_SINT;
    case NVD_MTL_PF_RG32Float:       return PIPE_FORMAT_R32G32_FLOAT;
    case NVD_MTL_PF_RGBA16Unorm:     return PIPE_FORMAT_R16G16B16A16_UNORM;
    case NVD_MTL_PF_RGBA16Snorm:     return PIPE_FORMAT_R16G16B16A16_SNORM;
    case NVD_MTL_PF_RGBA16Uint:      return PIPE_FORMAT_R16G16B16A16_UINT;
    case NVD_MTL_PF_RGBA16Sint:      return PIPE_FORMAT_R16G16B16A16_SINT;
    case NVD_MTL_PF_RGBA16Float:     return PIPE_FORMAT_R16G16B16A16_FLOAT;
    case NVD_MTL_PF_RGBA32Uint:      return PIPE_FORMAT_R32G32B32A32_UINT;
    case NVD_MTL_PF_RGBA32Sint:      return PIPE_FORMAT_R32G32B32A32_SINT;
    case NVD_MTL_PF_RGBA32Float:     return PIPE_FORMAT_R32G32B32A32_FLOAT;
    case NVD_MTL_PF_Depth16Unorm:    return PIPE_FORMAT_Z16_UNORM;
    case NVD_MTL_PF_Depth32Float:    return PIPE_FORMAT_Z32_FLOAT;
    case NVD_MTL_PF_Stencil8:        return PIPE_FORMAT_S8_UINT;
    case NVD_MTL_PF_Depth24Unorm_Stencil8: return PIPE_FORMAT_Z24_UNORM_S8_UINT;
    case NVD_MTL_PF_Depth32Float_Stencil8: return PIPE_FORMAT_Z32_FLOAT_S8X24_UINT;
    case NVD_MTL_PF_X32_Stencil8:    return PIPE_FORMAT_X32_S8X24_UINT;
    case NVD_MTL_PF_X24_Stencil8:    return PIPE_FORMAT_X24S8_UINT;
    default:                         return PIPE_FORMAT_NONE;
    }
}

/* Turing TU106 (RTX 2060, SM 7.5, cls_eng3d = 0xC597 TURING_A). */
static const struct nv_device_info turing_tu106 = {
    .type = NV_DEVICE_TYPE_DIS,
    .device_id = 0x1f08,
    .chipset = 0x166,
    .sm = 75,
    .max_warps_per_mp = 32,
    .cls_eng3d = 0xC597,
    .cls_compute = 0xC5C0,
    .cls_copy = 0xC5B5,
    .cls_eng2d = 0x902D,
};

bool
nvd_nil_compute_layout(const nvd_texture_desc_t *desc,
                       bool linear,
                       nvd_nil_layout_t *out_layout)
{
    if (!desc || !out_layout)
        return false;
    memset(out_layout, 0, sizeof(*out_layout));

    if (desc->width == 0 || desc->height == 0 || desc->depth == 0)
        return false;

    enum pipe_format pfmt = mtl_pixel_format_to_pipe(desc->pixel_format);
    if (pfmt == PIPE_FORMAT_NONE)
        return false;

    nil_image_dim dim = NIL_IMAGE_DIM_2D;
    uint32_t width = desc->width;
    uint32_t height = desc->height;
    uint32_t depth = desc->depth;
    uint32_t array_len = desc->array_length ? desc->array_length : 1;

    switch (desc->texture_type) {
    case NVD_MTL_TEX_1D:
    case NVD_MTL_TEX_1DArray:
        dim = NIL_IMAGE_DIM_1D;
        height = 1;
        depth = 1;
        break;
    case NVD_MTL_TEX_3D:
        dim = NIL_IMAGE_DIM_3D;
        array_len = 1;
        break;
    case NVD_MTL_TEX_Cube:
        dim = NIL_IMAGE_DIM_2D;
        depth = 1;
        array_len = 6;
        break;
    case NVD_MTL_TEX_CubeArray:
        dim = NIL_IMAGE_DIM_2D;
        depth = 1;
        array_len = array_len * 6;
        break;
    case NVD_MTL_TEX_2D:
    case NVD_MTL_TEX_2DArray:
    case NVD_MTL_TEX_2DMultisample:
    case NVD_MTL_TEX_2DMultisampleArray:
    default:
        dim = NIL_IMAGE_DIM_2D;
        depth = 1;
        break;
    }

    uint32_t levels = desc->mipmap_level_count ? desc->mipmap_level_count : 1;
    if (levels > NIL_MAX_LEVELS)
        levels = NIL_MAX_LEVELS;
    uint32_t samples = desc->sample_count ? desc->sample_count : 1;

    struct nil_image_init_info info;
    memset(&info, 0, sizeof(info));
    info.dim = dim;
    info.format = nil_format(pfmt);
    info.extent_px.width = width;
    info.extent_px.height = height;
    info.extent_px.depth = depth;
    info.extent_px.array_len = array_len;
    info.levels = levels;
    info.samples = samples;
    info.usage = linear ? NIL_IMAGE_USAGE_LINEAR_BIT : 0;
    info.modifier = linear ? nil_DRM_FORMAT_MOD_LINEAR : nil_DRM_FORMAT_MOD_INVALID;

    struct nil_image img;
    memset(&img, 0, sizeof(img));
    if (!nil_image_init(&turing_tu106, &img, &info))
        return false;

    out_layout->valid = true;
    out_layout->is_linear = (img.levels[0].tiling.gob_type == NIL_GOB_TYPE_LINEAR);
    out_layout->size_B = img.size_B;
    out_layout->align_B = img.align_B;
    out_layout->array_stride_B = img.array_stride_B;
    out_layout->row_stride_B = img.levels[0].row_stride_B;
    out_layout->tile_mode = img.tile_mode;
    out_layout->gob_type = img.levels[0].tiling.gob_type;
    out_layout->gob_height = nil_gob_type_height(img.levels[0].tiling.gob_type);
    out_layout->tile_x_log2 = img.levels[0].tiling.x_log2;
    out_layout->tile_y_log2 = img.levels[0].tiling.y_log2;
    out_layout->tile_z_log2 = img.levels[0].tiling.z_log2;
    out_layout->pte_kind = img.pte_kind;
    out_layout->num_levels = img.num_levels;
    return true;
}

uint32_t
nvd_color_texel_bytes(uint32_t pixel_format)
{
    switch (pixel_format) {
    case NVD_MTL_PF_A8Unorm:
    case NVD_MTL_PF_R8Unorm: case NVD_MTL_PF_R8Snorm:
    case NVD_MTL_PF_R8Uint: case NVD_MTL_PF_R8Sint:
    case NVD_MTL_PF_R16Unorm: case NVD_MTL_PF_R16Snorm:
    case NVD_MTL_PF_R16Uint: case NVD_MTL_PF_R16Sint: case NVD_MTL_PF_R16Float:
    case NVD_MTL_PF_RG8Unorm: case NVD_MTL_PF_RG8Snorm:
    case NVD_MTL_PF_RG8Uint: case NVD_MTL_PF_RG8Sint:
    case NVD_MTL_PF_R32Uint: case NVD_MTL_PF_R32Sint: case NVD_MTL_PF_R32Float:
    case NVD_MTL_PF_RG16Unorm: case NVD_MTL_PF_RG16Snorm:
    case NVD_MTL_PF_RG16Uint: case NVD_MTL_PF_RG16Sint: case NVD_MTL_PF_RG16Float:
    case NVD_MTL_PF_RGBA8Unorm: case NVD_MTL_PF_RGBA8Unorm_sRGB:
    case NVD_MTL_PF_RGBA8Snorm: case NVD_MTL_PF_RGBA8Uint: case NVD_MTL_PF_RGBA8Sint:
    case NVD_MTL_PF_BGRA8Unorm: case NVD_MTL_PF_BGRA8Unorm_sRGB:
    case NVD_MTL_PF_RGB10A2Unorm: case NVD_MTL_PF_RGB10A2Uint:
    case NVD_MTL_PF_BGR10A2Unorm: case NVD_MTL_PF_RG11B10Float:
    case NVD_MTL_PF_RG32Uint: case NVD_MTL_PF_RG32Sint: case NVD_MTL_PF_RG32Float:
    case NVD_MTL_PF_RGBA16Unorm: case NVD_MTL_PF_RGBA16Snorm:
    case NVD_MTL_PF_RGBA16Uint: case NVD_MTL_PF_RGBA16Sint: case NVD_MTL_PF_RGBA16Float:
    case NVD_MTL_PF_RGBA32Uint: case NVD_MTL_PF_RGBA32Sint: case NVD_MTL_PF_RGBA32Float:
        return util_format_get_blocksize(mtl_pixel_format_to_pipe(pixel_format));
    default: return 0;
    }
}

uint32_t
nvd_linear_texel_bytes(uint32_t pixel_format)
{
    uint32_t b = nvd_color_texel_bytes(pixel_format);
    /* Cap legacy linear helper at 8 bytes/texel so callers with uint8_t pixel[8]
     * clear staging never overflow. Use nvd_color_texel_bytes for 16-byte formats. */
    return b <= 8 ? b : 0;
}

/* Mesa nouveau/nil/nil_formats.csv and format.rs supply the C597 target
 * format. Use the same pipe format for offline clear readback and TICs. */
uint32_t
nvd_nil_color_target(uint32_t pixel_format)
{
    enum pipe_format f = mtl_pixel_format_to_pipe(pixel_format);
    return nvd_linear_texel_bytes(pixel_format) && nil_format_supports_color_targets(&turing_tu106, f)
        ? nil_format_to_color_target(f) : 0;
}

uint32_t
nvd_nil_color_target_any(uint32_t pixel_format)
{
    enum pipe_format f = mtl_pixel_format_to_pipe(pixel_format);
    return nvd_color_texel_bytes(pixel_format) && nil_format_supports_color_targets(&turing_tu106, f)
        ? nil_format_to_color_target(f) : 0;
}

uint32_t
nvd_nil_zt_format(uint32_t pixel_format)
{
    enum pipe_format f = mtl_pixel_format_to_pipe(pixel_format);
    if (f == PIPE_FORMAT_NONE) return 0;
    return nil_format_supports_depth_stencil(&turing_tu106, f)
        ? nil_format_to_depth_stencil(f) : 0;
}

uint32_t
nvd_nil_zt_texel_bytes(uint32_t pixel_format)
{
    enum pipe_format f = mtl_pixel_format_to_pipe(pixel_format);
    if (f == PIPE_FORMAT_NONE || !nil_format_supports_depth_stencil(&turing_tu106, f))
        return 0;
    return util_format_get_blocksize(f);
}

bool
nvd_nil_format_has_depth(uint32_t pixel_format)
{
    switch (pixel_format) {
    case NVD_MTL_PF_Depth16Unorm:
    case NVD_MTL_PF_Depth32Float:
    case NVD_MTL_PF_Depth24Unorm_Stencil8:
    case NVD_MTL_PF_Depth32Float_Stencil8:
        return true;
    default:
        return false;
    }
}

bool
nvd_nil_format_has_stencil(uint32_t pixel_format)
{
    switch (pixel_format) {
    case NVD_MTL_PF_Stencil8:
    case NVD_MTL_PF_Depth24Unorm_Stencil8:
    case NVD_MTL_PF_Depth32Float_Stencil8:
    case NVD_MTL_PF_X32_Stencil8:
    case NVD_MTL_PF_X24_Stencil8:
        return true;
    default:
        return false;
    }
}

void
nvd_pack_clear_color16(uint32_t pixel_format, const float color[4], uint8_t pixel[16])
{
    memset(pixel, 0, 16);
    enum pipe_format f = mtl_pixel_format_to_pipe(pixel_format);
    if (f == PIPE_FORMAT_NONE) return;
    if (util_format_is_pure_uint(f)) {
        uint32_t u[4] = { (uint32_t)color[0], (uint32_t)color[1], (uint32_t)color[2], (uint32_t)color[3] };
        util_format_pack_rgba(f, pixel, u, 1);
    } else if (util_format_is_pure_sint(f)) {
        int32_t s[4] = { (int32_t)color[0], (int32_t)color[1], (int32_t)color[2], (int32_t)color[3] };
        util_format_pack_rgba(f, pixel, s, 1);
    } else {
        util_format_pack_rgba(f, pixel, color, 1);
    }
}

void
nvd_pack_clear_color(uint32_t pixel_format, const float color[4], uint8_t pixel[8])
{
    uint8_t tmp[16];
    nvd_pack_clear_color16(pixel_format, color, tmp);
    memcpy(pixel, tmp, 8);
}

bool
nvd_nil_linear_texture_descriptor(uint64_t gpu_va, uint32_t width, uint32_t height,
                                  uint32_t pitch, uint32_t pixel_format, uint32_t words[8])
{
    return nvd_nil_linear_view_descriptor(gpu_va, width, height, pitch, pixel_format, NULL, words);
}

bool
nvd_nil_linear_view_descriptor(uint64_t gpu_va, uint32_t width, uint32_t height,
                                  uint32_t pitch, uint32_t pixel_format, const uint8_t swizzle[4],
                                  uint32_t words[8])
{
    /* nil/image.rs::new_linear and nil/descriptor.rs::nvcb97_fill_image_view_desc. */
    uint32_t bytes = nvd_color_texel_bytes(pixel_format);
    if (!bytes || !words || !gpu_va || (gpu_va & 31) || gpu_va >= (1ULL << 40) ||
        !width || !height || width > 16384 || height > 16384 ||
        (pitch & 31) || pitch < width * bytes || pitch >= (1U << 22) ||
        (uint64_t)pitch * height > (1ULL << 40) - gpu_va)
        return false;

    struct nil_format format = nil_format(mtl_pixel_format_to_pipe(pixel_format));
    struct nil_image_init_info info = {
        .dim = NIL_IMAGE_DIM_2D,
        .format = format,
        .extent_px = { width, height, 1, 1 },
        .levels = 1,
        .samples = 1,
        .usage = NIL_IMAGE_USAGE_LINEAR_BIT,
        .modifier = nil_DRM_FORMAT_MOD_LINEAR,
        .explicit_row_stride_B = pitch,
    };
    struct nil_image image = {0};
    if (!nil_image_init(&turing_tu106, &image, &info))
        return false;

    struct nil_view view = {
        .view_type = NIL_VIEW_TYPE_2D,
        .access = NIL_VIEW_ACCESS_TEXTURE,
        .format = format,
        .num_levels = 1,
        .array_len = 1,
        .swizzle = { PIPE_SWIZZLE_X, PIPE_SWIZZLE_Y, PIPE_SWIZZLE_Z, PIPE_SWIZZLE_W },
    };
    // MTLTexture.h MTLTextureSwizzle -> Mesa util/format/u_format.h.
    if (swizzle) {
        const uint8_t channels[] = { PIPE_SWIZZLE_0, PIPE_SWIZZLE_1,
            PIPE_SWIZZLE_X, PIPE_SWIZZLE_Y, PIPE_SWIZZLE_Z, PIPE_SWIZZLE_W };
        for (unsigned i = 0; i < 4; i++) {
            if (swizzle[i] >= sizeof(channels)) return false;
            view.swizzle[i] = channels[swizzle[i]];
        }
    }
    struct nil_descriptor descriptor = nil_image_view_descriptor(&turing_tu106, &image, &view, gpu_va);
    memcpy(words, descriptor.bits, sizeof(descriptor.bits));
    return true;
}
