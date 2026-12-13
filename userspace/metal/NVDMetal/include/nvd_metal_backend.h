/* SPDX-License-Identifier: MIT
 *
 * Clean C backend interface separating NVDMetal Objective-C objects from
 * GPU memory allocation, shader compilation, and command submission.
 *
 * Offline host tests plug in nvd_mock_backend; real hardware bring-up will
 * plug in librmapi + nv_push + nil + NAK.
 */

#ifndef NVD_METAL_BACKEND_H
#define NVD_METAL_BACKEND_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "nvd_nil_layout.h"

#ifdef __cplusplus
extern "C" {
#endif

#define NVD_MAX_BUFFER_BINDINGS 31
#define NVD_MAX_TEXTURE_BINDINGS 16
#define NVD_MAX_SAMPLER_BINDINGS 16
#define NVD_MAX_THREADGROUP_MEM_BINDINGS 31

typedef struct nvd_backend nvd_backend_t;
typedef struct nvd_buffer nvd_buffer_t;
typedef struct nvd_texture nvd_texture_t;
typedef struct nvd_shader nvd_shader_t;
typedef struct nvd_queue nvd_queue_t;

typedef struct nvd_device_info {
    char name[128];
    char vendor[64];
    char family[64];
    uint32_t sm_version; /* e.g. 75 for Turing TU106 SM 7.5 */
    uint32_t warp_size;
    uint32_t max_threads_per_threadgroup;
    uint32_t max_threadgroup_memory_bytes;
    uint64_t max_buffer_length;
    uint64_t vram_bytes;
    bool has_unified_memory;
} nvd_device_info_t;

typedef enum nvd_storage_mode {
    NVD_STORAGE_SHARED = 0,
    NVD_STORAGE_MANAGED = 1,
    NVD_STORAGE_PRIVATE = 2,
    NVD_STORAGE_MEMORYLESS = 3,
} nvd_storage_mode_t;

typedef struct nvd_texture_desc {
    uint32_t texture_type;
    uint32_t pixel_format;
    uint32_t width;
    uint32_t height;
    uint32_t depth;
    uint32_t mipmap_level_count;
    uint32_t sample_count;
    uint32_t array_length;
    uint32_t usage;
    uint32_t bytes_per_pixel;
    nvd_storage_mode_t storage_mode;
} nvd_texture_desc_t;

typedef enum nvd_shader_ir_kind {
    NVD_SHADER_IR_STUB = 0,
    NVD_SHADER_IR_AIR = 1,
    NVD_SHADER_IR_SPIRV = 2,
} nvd_shader_ir_kind_t;

typedef struct nvd_shader_function_constant {
    uint32_t index;
    const uint8_t *data;
    uint32_t byte_size;
} nvd_shader_function_constant_t;

typedef struct nvd_shader_linked_function {
    const char *name;
    const char *symbol; /* Optional bitcode symbol name (NULL => match name) */
    const uint8_t *bitcode;
    size_t bitcode_len;
    const nvd_shader_function_constant_t *function_constants;
    size_t function_constant_count;
} nvd_shader_linked_function_t;

typedef struct nvd_shader_info {
    uint32_t max_total_threads_per_threadgroup;
    uint32_t thread_execution_width;
    uint32_t static_threadgroup_memory_length;
    uint32_t sm_version;
    uint32_t sass_size;
    uint32_t num_instrs;
    uint32_t num_gprs;
    uint32_t num_barriers;
    uint32_t buffer_binding_mask;
    uint32_t vertex_attributes, float_attributes;
    uint32_t workgroup_size[3];
    uint32_t stage;
    uint32_t scratch_bytes; /* Per-thread shader local memory (SLM) bytes */
} nvd_shader_info_t;

typedef struct nvd_shader_precompiled {
    const uint8_t *sass_bytes;
    size_t sass_size;
    nvd_shader_info_t info;
    uint32_t graphics_header[32];
    uint32_t required_textures;
    uint32_t required_samplers;
    bool writes_texture;
    bool has_graphics_header;
} nvd_shader_precompiled_t;

typedef struct nvd_shader_compile_req {
    nvd_shader_ir_kind_t ir_kind;
    const char *entry_name;
    const void *ir_bytes;
    size_t ir_size;
    uint32_t stage; /* 0=compute, 1=vertex, 2=fragment */
    const nvd_shader_function_constant_t *function_constants;
    size_t function_constant_count;
    const nvd_shader_linked_function_t *linked_functions;
    size_t linked_function_count;
    const uint32_t *threadgroup_mem_lengths;
    size_t threadgroup_mem_count;
    const nvd_shader_precompiled_t *precompiled; /* Optional binary-archive cache hit */
} nvd_shader_compile_req_t;

typedef enum nvd_cmd_type {
    NVD_CMD_NOP = 0,
    NVD_CMD_BLIT_COPY_BUFFER = 1,
    NVD_CMD_BLIT_FILL_BUFFER = 2,
    NVD_CMD_COMPUTE_DISPATCH = 3,
    NVD_CMD_MEMORY_BARRIER = 4,
    NVD_CMD_CLEAR_COLOR = 5,
    NVD_CMD_DRAW_TRIANGLES = 6,
} nvd_cmd_type_t;

typedef struct nvd_cmd_blit_copy_buffer {
    nvd_buffer_t *src;
    uint64_t src_offset;
    nvd_buffer_t *dst;
    uint64_t dst_offset;
    uint64_t size;
} nvd_cmd_blit_copy_buffer_t;

typedef struct nvd_cmd_blit_fill_buffer {
    nvd_buffer_t *dst;
    uint64_t offset;
    uint64_t size;
    uint8_t value;
} nvd_cmd_blit_fill_buffer_t;

typedef struct nvd_texture_binding {
    nvd_buffer_t *buffer;
    uint64_t offset;
    uint32_t width, height, row_pitch;
    uint32_t pixel_format;
    uint8_t swizzle[4]; /* MTLTextureSwizzle, MTLTexture.h */
} nvd_texture_binding_t;

typedef struct nvd_buffer_binding {
    nvd_buffer_t *buffer;
    uint64_t offset;
    bool bound;
} nvd_buffer_binding_t;

typedef enum nvd_sampler_address_mode {
    NVD_SAMPLER_CLAMP_TO_EDGE = 0,
    NVD_SAMPLER_REPEAT,
    NVD_SAMPLER_MIRROR_REPEAT,
    NVD_SAMPLER_MIRROR_CLAMP_TO_EDGE,
} nvd_sampler_address_mode_t;

typedef struct nvd_sampler_desc {
    nvd_sampler_address_mode_t address[3];
    bool min_linear, mag_linear;
    /* Turing TSC controls.  These mirror Metal's sampler descriptor rather
     * than assuming normalized coordinates or a 1:1 footprint. */
    bool normalized_coordinates;
    uint32_t max_anisotropy;
} nvd_sampler_desc_t;

/* Texture and sampler arguments have independent Metal indices. */
typedef struct nvd_sample_bindings {
    uint32_t texture_mask, sampler_mask;
    nvd_texture_binding_t textures[NVD_MAX_TEXTURE_BINDINGS];
    nvd_sampler_desc_t samplers[NVD_MAX_SAMPLER_BINDINGS];
} nvd_sample_bindings_t;

typedef struct nvd_cmd_compute_dispatch {
    nvd_shader_t *shader;
    uint32_t grid_size[3];         /* threadgroups (or threads if is_threads) */
    uint32_t threadgroup_size[3];  /* threads per threadgroup */
    bool dispatch_threads;         /* false = dispatchThreadgroups, true = dispatchThreads */
    nvd_buffer_binding_t buffers[NVD_MAX_BUFFER_BINDINGS];
    nvd_sample_bindings_t samples;
    uint32_t threadgroup_mem_lengths[NVD_MAX_THREADGROUP_MEM_BINDINGS];
} nvd_cmd_compute_dispatch_t;

typedef struct nvd_cmd_memory_barrier {
    uint64_t scope;
    bool render;
} nvd_cmd_memory_barrier_t;

/* A 2D pitch-linear render target aliasing an owned GPU buffer. */
typedef struct nvd_cmd_clear_color {
    nvd_buffer_t *buffer;
    uint64_t offset;
    uint32_t width, height, row_pitch;
    uint32_t pixel_format;
    float color[4];
} nvd_cmd_clear_color_t;

typedef struct nvd_viewport {
    float x, y, width, height, znear, zfar;
} nvd_viewport_t;

typedef struct nvd_scissor_rect {
    uint32_t x, y, width, height;
} nvd_scissor_rect_t;

// C597 provides 16 viewport/scissor slots (Mesa nvk_cmd_draw.c).
#define NVD_MAX_VIEWPORTS 16

typedef struct nvd_render_state {
    nvd_viewport_t viewports[NVD_MAX_VIEWPORTS];
    nvd_scissor_rect_t scissors[NVD_MAX_VIEWPORTS];
    unsigned viewport_count, scissor_count;
    bool front_ccw, cull_front, cull_back, depth_clamp, wireframe;
    float depth_bias, slope_scale, bias_clamp;
    float blend_color[4];
    uint8_t stencil_front, stencil_back;
} nvd_render_state_t;

/* Pipeline-owned copy, independent of subsequent Metal descriptor edits. */
typedef struct nvd_vertex_stream {
    uint32_t stride, divisor, extent; /* Last attribute end, in bytes */
    bool per_instance;
} nvd_vertex_stream_t;

typedef struct nvd_vertex_layout {
    uint32_t attributes[NVD_MAX_BUFFER_BINDINGS]; /* C597 SET_VERTEX_ATTRIBUTE_A */
    nvd_vertex_stream_t streams[NVD_MAX_BUFFER_BINDINGS];
    uint32_t attribute_mask, stream_mask;
} nvd_vertex_layout_t;

typedef struct nvd_draw_params {
    uint32_t first, count, instances, base_instance;
    int32_t base_vertex;
    uint32_t index_bytes; /* 0 for a non-indexed draw */
} nvd_draw_params_t;

typedef struct nvd_cmd_draw_triangles {
    nvd_cmd_clear_color_t target;
    nvd_shader_t *vertex, *fragment;
    nvd_buffer_binding_t vertex_buffers[NVD_MAX_BUFFER_BINDINGS];
    nvd_buffer_binding_t fragment_buffers[NVD_MAX_BUFFER_BINDINGS];
    nvd_sample_bindings_t samples;
    nvd_render_state_t state;
    nvd_vertex_layout_t layout;
    nvd_draw_params_t params;
    nvd_buffer_binding_t indices;
    bool premultiplied_alpha;
    bool triangle_strip;
} nvd_cmd_draw_triangles_t;

typedef struct nvd_cmd {
    nvd_cmd_type_t type;
    union {
        nvd_cmd_blit_copy_buffer_t blit_copy;
        nvd_cmd_blit_fill_buffer_t blit_fill;
        nvd_cmd_compute_dispatch_t compute;
        nvd_cmd_memory_barrier_t barrier;
        nvd_cmd_clear_color_t clear_color;
        nvd_cmd_draw_triangles_t draw;
    } u;
} nvd_cmd_t;

typedef struct nvd_backend_ops {
    void (*destroy)(nvd_backend_t *backend);
    void (*get_device_info)(nvd_backend_t *backend, nvd_device_info_t *out_info);

    nvd_buffer_t *(*buffer_alloc)(nvd_backend_t *backend,
                                  uint64_t length,
                                  nvd_storage_mode_t storage_mode,
                                  const void *initial_bytes);
    void (*buffer_free)(nvd_backend_t *backend, nvd_buffer_t *buf);
    void *(*buffer_cpu_ptr)(nvd_backend_t *backend, nvd_buffer_t *buf);
    uint64_t (*buffer_gpu_va)(nvd_backend_t *backend, nvd_buffer_t *buf);
    uint64_t (*buffer_length)(nvd_backend_t *backend, nvd_buffer_t *buf);
    void (*buffer_did_modify)(nvd_backend_t *backend,
                              nvd_buffer_t *buf,
                              uint64_t offset,
                              uint64_t length);

    nvd_texture_t *(*texture_alloc)(nvd_backend_t *backend,
                                    const nvd_texture_desc_t *desc);
    void (*texture_free)(nvd_backend_t *backend, nvd_texture_t *tex);
    bool (*texture_get_layout)(nvd_backend_t *backend,
                               nvd_texture_t *tex,
                               nvd_nil_layout_t *out_layout);
    int (*texture_upload)(nvd_backend_t *backend,
                          nvd_texture_t *tex,
                          uint32_t mip_level,
                          uint32_t slice,
                          uint32_t x, uint32_t y, uint32_t z,
                          uint32_t w, uint32_t h, uint32_t d,
                          const void *src_bytes,
                          uint64_t bytes_per_row,
                          uint64_t bytes_per_image);
    int (*texture_download)(nvd_backend_t *backend,
                            nvd_texture_t *tex,
                            uint32_t mip_level,
                            uint32_t slice,
                            uint32_t x, uint32_t y, uint32_t z,
                            uint32_t w, uint32_t h, uint32_t d,
                            void *dst_bytes,
                            uint64_t bytes_per_row,
                            uint64_t bytes_per_image);

    nvd_shader_t *(*shader_compile)(nvd_backend_t *backend,
                                    const nvd_shader_compile_req_t *req,
                                    nvd_shader_info_t *out_info,
                                    char *err_buf,
                                    size_t err_buf_size);
    const void *(*shader_sass_bytes)(nvd_backend_t *backend,
                                     nvd_shader_t *shader,
                                     size_t *out_size);
    bool (*shader_get_precompiled)(nvd_backend_t *backend,
                                   nvd_shader_t *shader,
                                   nvd_shader_precompiled_t *out_precompiled);
    void (*shader_destroy)(nvd_backend_t *backend, nvd_shader_t *shader);

    nvd_queue_t *(*queue_create)(nvd_backend_t *backend, uint32_t max_cmd_buffers);
    void (*queue_destroy)(nvd_backend_t *backend, nvd_queue_t *queue);

    int (*submit)(nvd_backend_t *backend,
                  nvd_queue_t *queue,
                  const nvd_cmd_t *cmds,
                  size_t cmd_count);
    /* Graphics backends which sample pitch-linear RGBA8/BGRA8 buffers. */
    bool linear_color_sampling;
    /* Optional read-only sample backing. Caller owns the IOSurface CPU mapping
     * until buffer_free. NULL means the caller must stage instead. */
    nvd_buffer_t *(*buffer_import_iosurface)(nvd_backend_t *backend,
                                             uint32_t surface_id,
                                             uint64_t length,
                                             void *address);
    /* Borrow a nonempty slice of an ordinary buffer. The caller must keep
     * parent alive until it has released the view with buffer_free. */
    nvd_buffer_t *(*buffer_view)(nvd_backend_t *backend, nvd_buffer_t *parent,
                                 uint64_t offset, uint64_t length);
} nvd_backend_ops_t;

struct nvd_backend {
    const nvd_backend_ops_t *ops;
};

#ifdef __cplusplus
}
#endif

#endif /* NVD_METAL_BACKEND_H */
