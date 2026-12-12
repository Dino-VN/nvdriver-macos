/* SPDX-License-Identifier: MIT
 *
 * Offline mock GPU backend implementation for host-side testing.
 */

#include "nvd_mock_backend.h"
#include "nvd_air_compiler.h"
#include "nvd_nil_layout.h"

#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define NVD_MOCK_MAX_RECORDS 256
#define NVD_MOCK_MAX_SHADERS 64
#define NVD_MOCK_VA_BASE 0x0000100000000000ULL
#define NVD_MOCK_VA_ALIGN 0x1000ULL

/* Known shader IR magic words (little-endian). */
#define NVD_MAGIC_LLVM_BC 0xDEC04342U      /* 'B', 'C', 0xC0, 0xDE */
#define NVD_MAGIC_LLVM_WRAPPER 0x0B17C0DEU /* Apple/LLVM bitcode wrapper */
#define NVD_MAGIC_SPIRV 0x07230203U        /* Khronos SPIR-V */

struct nvd_buffer {
    nvd_backend_t *owner;
    void *cpu_ptr;
    uint64_t gpu_va;
    uint64_t length;
    nvd_storage_mode_t storage_mode;
    bool is_view;
};

struct nvd_texture {
    nvd_texture_desc_t desc;
    nvd_nil_layout_t layout;
    uint8_t *data;
    size_t data_size;
};

struct nvd_shader {
    char entry_name[128];
    nvd_shader_ir_kind_t ir_kind;
    nvd_shader_info_t info;
    uint8_t *sass_code;
    size_t sass_size;
};

struct nvd_queue {
    uint32_t max_cmd_buffers;
    uint64_t id;
};

typedef struct nvd_mock_backend {
    nvd_backend_t base;
    pthread_mutex_t lock;
    uint64_t next_va;
    uint64_t next_queue_id;
    nvd_mock_stats_t stats;
    nvd_mock_cmd_record_t records[NVD_MOCK_MAX_RECORDS];
    size_t record_count;
    nvd_mock_shader_record_t shader_records[NVD_MOCK_MAX_SHADERS];
    size_t shader_record_count;
} nvd_mock_backend_t;

static uint64_t
align_up(uint64_t val, uint64_t align)
{
    return (val + align - 1ULL) & ~(align - 1ULL);
}

static void
mock_destroy(nvd_backend_t *base)
{
    if (!base)
        return;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_destroy(&m->lock);
    free(m);
}

static void
mock_get_device_info(nvd_backend_t *base, nvd_device_info_t *out)
{
    (void)base;
    memset(out, 0, sizeof(*out));
    snprintf(out->name, sizeof(out->name), "NVIDIA GeForce RTX 2060 (NVDMetal Mock)");
    snprintf(out->vendor, sizeof(out->vendor), "NVIDIA");
    snprintf(out->family, sizeof(out->family), "Turing TU106");
    out->sm_version = 75;
    out->warp_size = 32;
    out->max_threads_per_threadgroup = 1024;
    out->max_threadgroup_memory_bytes = 48 * 1024; /* 48 KiB Turing default shared mem */
    out->max_buffer_length = 256ULL * 1024 * 1024;
    out->vram_bytes = 6ULL * 1024 * 1024 * 1024; /* 6 GiB RTX 2060 */
    out->has_unified_memory = false;
}

static nvd_buffer_t *
mock_buffer_alloc(nvd_backend_t *base,
                  uint64_t length,
                  nvd_storage_mode_t storage_mode,
                  const void *initial_bytes)
{
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    nvd_buffer_t *buf = calloc(1, sizeof(*buf));
    if (!buf)
        return NULL;

    size_t alloc_len = length > 0 ? (size_t)length : 1;
    buf->cpu_ptr = calloc(1, alloc_len);
    if (!buf->cpu_ptr) {
        free(buf);
        return NULL;
    }

    if (initial_bytes && length > 0)
        memcpy(buf->cpu_ptr, initial_bytes, (size_t)length);

    buf->owner = base;
    buf->length = length;
    buf->storage_mode = storage_mode;

    pthread_mutex_lock(&m->lock);
    buf->gpu_va = m->next_va;
    m->next_va += align_up(alloc_len, NVD_MOCK_VA_ALIGN);
    m->stats.buffers_allocated++;
    pthread_mutex_unlock(&m->lock);

    return buf;
}

static nvd_buffer_t *
mock_buffer_view(nvd_backend_t *base, nvd_buffer_t *parent,
                 uint64_t offset, uint64_t length)
{
    if (!base || !parent || parent->owner != base || parent->is_view ||
        !length || offset > parent->length || length > parent->length - offset ||
        parent->gpu_va > UINT64_MAX - (offset + length))
        return NULL;

    nvd_buffer_t *view = calloc(1, sizeof(*view));
    if (!view)
        return NULL;
    view->owner = base;
    view->is_view = true;
    view->gpu_va = parent->gpu_va + offset;
    view->cpu_ptr = (uint8_t *)parent->cpu_ptr + offset;
    view->length = length;
    view->storage_mode = parent->storage_mode;
    return view;
}

static void
mock_buffer_free(nvd_backend_t *base, nvd_buffer_t *buf)
{
    if (!buf)
        return;
    if (buf->is_view) {
        free(buf);
        return;
    }
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    m->stats.buffers_freed++;
    pthread_mutex_unlock(&m->lock);
    free(buf->cpu_ptr);
    free(buf);
}

static void *
mock_buffer_cpu_ptr(nvd_backend_t *base, nvd_buffer_t *buf)
{
    (void)base;
    return buf && buf->storage_mode != NVD_STORAGE_PRIVATE ? buf->cpu_ptr : NULL;
}

static uint64_t
mock_buffer_gpu_va(nvd_backend_t *base, nvd_buffer_t *buf)
{
    (void)base;
    return buf ? buf->gpu_va : 0;
}

static uint64_t
mock_buffer_length(nvd_backend_t *base, nvd_buffer_t *buf)
{
    (void)base;
    return buf ? buf->length : 0;
}

static void
mock_buffer_did_modify(nvd_backend_t *base,
                       nvd_buffer_t *buf,
                       uint64_t offset,
                       uint64_t length)
{
    (void)base;
    (void)buf;
    (void)offset;
    (void)length;
}

static nvd_texture_t *
mock_texture_alloc(nvd_backend_t *base, const nvd_texture_desc_t *desc)
{
    if (!desc || desc->width == 0 || desc->height == 0 || desc->depth == 0)
        return NULL;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    nvd_texture_t *tex = calloc(1, sizeof(*tex));
    if (!tex)
        return NULL;

    tex->desc = *desc;
    uint32_t bpp = desc->bytes_per_pixel ? desc->bytes_per_pixel : 4;
    tex->desc.bytes_per_pixel = bpp;
    uint32_t slices = desc->array_length ? desc->array_length : 1;
    tex->data_size = (size_t)desc->width * desc->height * desc->depth * slices * bpp;
    tex->data = calloc(1, tex->data_size > 0 ? tex->data_size : 1);
    if (!tex->data) {
        free(tex);
        return NULL;
    }

    /* Compute real Turing TU106 block-linear layout via Mesa nil. */
    (void)nvd_nil_compute_layout(&tex->desc, false, &tex->layout);

    pthread_mutex_lock(&m->lock);
    m->stats.textures_allocated++;
    pthread_mutex_unlock(&m->lock);
    return tex;
}

static bool
mock_texture_get_layout(nvd_backend_t *base,
                        nvd_texture_t *tex,
                        nvd_nil_layout_t *out_layout)
{
    (void)base;
    if (!tex || !out_layout || !tex->layout.valid)
        return false;
    *out_layout = tex->layout;
    return true;
}

static void
mock_texture_free(nvd_backend_t *base, nvd_texture_t *tex)
{
    if (!tex)
        return;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    m->stats.textures_freed++;
    pthread_mutex_unlock(&m->lock);
    free(tex->data);
    free(tex);
}

static int
mock_texture_upload(nvd_backend_t *base,
                    nvd_texture_t *tex,
                    uint32_t mip_level,
                    uint32_t slice,
                    uint32_t x, uint32_t y, uint32_t z,
                    uint32_t w, uint32_t h, uint32_t d,
                    const void *src_bytes,
                    uint64_t bytes_per_row,
                    uint64_t bytes_per_image)
{
    (void)base;
    (void)mip_level;
    (void)bytes_per_image;
    if (!tex || !src_bytes)
        return -1;
    if (x + w > tex->desc.width || y + h > tex->desc.height || z + d > tex->desc.depth)
        return -1;

    uint32_t bpp = tex->desc.bytes_per_pixel;
    size_t dst_stride = (size_t)tex->desc.width * bpp;
    size_t slice_stride = dst_stride * tex->desc.height * tex->desc.depth;
    size_t copy_bytes = (size_t)w * bpp;
    size_t src_stride = bytes_per_row ? (size_t)bytes_per_row : copy_bytes;

    for (uint32_t row = 0; row < h; row++) {
        size_t dst_off = slice * slice_stride + (size_t)(y + row) * dst_stride + (size_t)x * bpp;
        if (dst_off + copy_bytes > tex->data_size)
            return -1;
        memcpy(tex->data + dst_off,
               (const uint8_t *)src_bytes + (size_t)row * src_stride,
               copy_bytes);
    }
    return 0;
}

static int
mock_texture_download(nvd_backend_t *base,
                      nvd_texture_t *tex,
                      uint32_t mip_level,
                      uint32_t slice,
                      uint32_t x, uint32_t y, uint32_t z,
                      uint32_t w, uint32_t h, uint32_t d,
                      void *dst_bytes,
                      uint64_t bytes_per_row,
                      uint64_t bytes_per_image)
{
    (void)base;
    (void)mip_level;
    (void)bytes_per_image;
    if (!tex || !dst_bytes)
        return -1;
    if (x + w > tex->desc.width || y + h > tex->desc.height || z + d > tex->desc.depth)
        return -1;

    uint32_t bpp = tex->desc.bytes_per_pixel;
    size_t src_stride = (size_t)tex->desc.width * bpp;
    size_t slice_stride = src_stride * tex->desc.height * tex->desc.depth;
    size_t copy_bytes = (size_t)w * bpp;
    size_t dst_stride = bytes_per_row ? (size_t)bytes_per_row : copy_bytes;

    for (uint32_t row = 0; row < h; row++) {
        size_t src_off = slice * slice_stride + (size_t)(y + row) * src_stride + (size_t)x * bpp;
        if (src_off + copy_bytes > tex->data_size)
            return -1;
        memcpy((uint8_t *)dst_bytes + (size_t)row * dst_stride,
               tex->data + src_off,
               copy_bytes);
    }
    return 0;
}

static nvd_shader_t *
mock_shader_compile(nvd_backend_t *base,
                    const nvd_shader_compile_req_t *req,
                    nvd_shader_info_t *out_info,
                    char *err_buf,
                    size_t err_buf_size)
{
    if (!req || !req->entry_name) {
        if (err_buf && err_buf_size)
            snprintf(err_buf, err_buf_size, "missing shader compile request or entry_name");
        return NULL;
    }

    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    uint32_t magic = 0;
    bool valid_header = true;
    if (req->ir_bytes && req->ir_size >= sizeof(uint32_t)) {
        memcpy(&magic, req->ir_bytes, sizeof(uint32_t));
        if (req->ir_kind == NVD_SHADER_IR_AIR) {
            valid_header = (magic == NVD_MAGIC_LLVM_BC || magic == NVD_MAGIC_LLVM_WRAPPER);
        } else if (req->ir_kind == NVD_SHADER_IR_SPIRV) {
            valid_header = (magic == NVD_MAGIC_SPIRV);
        }
    } else if (req->ir_kind != NVD_SHADER_IR_STUB) {
        valid_header = false;
    }

    nvd_shader_t *shader = calloc(1, sizeof(*shader));
    if (!shader) {
        if (err_buf && err_buf_size)
            snprintf(err_buf, err_buf_size, "out of memory allocating mock shader");
        return NULL;
    }

    snprintf(shader->entry_name, sizeof(shader->entry_name), "%s", req->entry_name);
    shader->ir_kind = req->ir_kind;
    shader->info.max_total_threads_per_threadgroup = 1024;
    shader->info.thread_execution_width = 32;
    shader->info.static_threadgroup_memory_length = 0;
    shader->info.sm_version = 75;
    shader->info.sass_size = 0;

    bool compiled_sass = false;
    if (req->ir_kind == NVD_SHADER_IR_AIR) {
        if (!valid_header || !req->ir_bytes || req->ir_size < sizeof(uint32_t)) {
            if (err_buf && err_buf_size)
                snprintf(err_buf, err_buf_size,
                         "invalid AIR bitcode header (magic=0x%08x, size=%zu)",
                         magic, req->ir_size);
            free(shader);
            return NULL;
        }

        nvd_air_compile_opts_t opts;
        memset(&opts, 0, sizeof(opts));
        nvd_air_compile_result_t comp;
        memset(&comp, 0, sizeof(comp));

        if (!nvd_air_compile_compute_sm75((const uint8_t *)req->ir_bytes,
                                          req->ir_size,
                                          req->entry_name,
                                          &opts,
                                          &comp,
                                          err_buf,
                                          err_buf_size)) {
            free(shader);
            return NULL;
        }

        shader->sass_code = comp.sass_code;
        shader->sass_size = comp.sass_size;
        comp.sass_code = NULL; /* transferred to shader */

        shader->info.sm_version = comp.sm_version;
        shader->info.sass_size = comp.sass_size;
        shader->info.num_instrs = comp.num_instrs;
        shader->info.num_gprs = comp.num_gprs;
        shader->info.num_barriers = comp.num_barriers;
        shader->info.static_threadgroup_memory_length = comp.smem_bytes;
        shader->info.buffer_binding_mask = comp.buffer_binding_mask;
        shader->info.workgroup_size[0] = comp.workgroup_size[0];
        shader->info.workgroup_size[1] = comp.workgroup_size[1];
        shader->info.workgroup_size[2] = comp.workgroup_size[2];
        compiled_sass = true;

        nvd_air_compile_result_free(&comp);
    }

    if (out_info)
        *out_info = shader->info;

    pthread_mutex_lock(&m->lock);
    m->stats.shaders_compiled++;
    if (m->shader_record_count < NVD_MOCK_MAX_SHADERS) {
        nvd_mock_shader_record_t *rec = &m->shader_records[m->shader_record_count++];
        memset(rec, 0, sizeof(*rec));
        rec->ir_kind = req->ir_kind;
        snprintf(rec->entry_name, sizeof(rec->entry_name), "%s", req->entry_name);
        rec->ir_size = req->ir_size;
        rec->ir_magic = magic;
        rec->valid_header = valid_header;
        rec->compiled_sass = compiled_sass;
        rec->sass_size = shader->info.sass_size;
        rec->num_instrs = shader->info.num_instrs;
        rec->num_gprs = shader->info.num_gprs;
        rec->num_barriers = shader->info.num_barriers;
        rec->buffer_binding_mask = shader->info.buffer_binding_mask;
    }
    pthread_mutex_unlock(&m->lock);

    return shader;
}

static const void *
mock_shader_sass_bytes(nvd_backend_t *base, nvd_shader_t *shader, size_t *out_size)
{
    (void)base;
    if (!shader || !shader->sass_code || shader->sass_size == 0) {
        if (out_size)
            *out_size = 0;
        return NULL;
    }
    if (out_size)
        *out_size = shader->sass_size;
    return shader->sass_code;
}

static void
mock_shader_destroy(nvd_backend_t *base, nvd_shader_t *shader)
{
    (void)base;
    if (!shader)
        return;
    free(shader->sass_code);
    free(shader);
}

static nvd_queue_t *
mock_queue_create(nvd_backend_t *base, uint32_t max_cmd_buffers)
{
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    nvd_queue_t *q = calloc(1, sizeof(*q));
    if (!q)
        return NULL;
    q->max_cmd_buffers = max_cmd_buffers ? max_cmd_buffers : 64;

    pthread_mutex_lock(&m->lock);
    q->id = ++m->next_queue_id;
    m->stats.queues_created++;
    pthread_mutex_unlock(&m->lock);
    return q;
}

static void
mock_queue_destroy(nvd_backend_t *base, nvd_queue_t *queue)
{
    (void)base;
    free(queue);
}

static int
mock_submit(nvd_backend_t *base,
            nvd_queue_t *queue,
            const nvd_cmd_t *cmds,
            size_t cmd_count)
{
    (void)queue;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    /* Reject unsupported graphics/unknown commands before any preceding
     * blit can mutate memory. Graphics stream tests use the RM mock. */
    for (size_t i = 0; i < cmd_count; i++) {
        if (cmds[i].type > NVD_CMD_MEMORY_BARRIER) {
            pthread_mutex_unlock(&m->lock);
            return -13;
        }
    }
    m->stats.submissions++;

    for (size_t i = 0; i < cmd_count; i++) {
        const nvd_cmd_t *cmd = &cmds[i];
        nvd_mock_cmd_record_t rec;
        memset(&rec, 0, sizeof(rec));
        rec.type = cmd->type;

        switch (cmd->type) {
        case NVD_CMD_BLIT_COPY_BUFFER: {
            const nvd_cmd_blit_copy_buffer_t *c = &cmd->u.blit_copy;
            if (!c->src || !c->dst ||
                c->src_offset > c->src->length || c->size > c->src->length - c->src_offset ||
                c->dst_offset > c->dst->length || c->size > c->dst->length - c->dst_offset) {
                pthread_mutex_unlock(&m->lock);
                return -1;
            }
            if (c->size > 0) {
                memmove((uint8_t *)c->dst->cpu_ptr + c->dst_offset,
                        (const uint8_t *)c->src->cpu_ptr + c->src_offset,
                        (size_t)c->size);
            }
            rec.u.blit_copy.src_gpu_va = c->src->gpu_va;
            rec.u.blit_copy.src_offset = c->src_offset;
            rec.u.blit_copy.dst_gpu_va = c->dst->gpu_va;
            rec.u.blit_copy.dst_offset = c->dst_offset;
            rec.u.blit_copy.size = c->size;
            break;
        }
        case NVD_CMD_BLIT_FILL_BUFFER: {
            const nvd_cmd_blit_fill_buffer_t *f = &cmd->u.blit_fill;
            if (!f->dst || f->offset > f->dst->length || f->size > f->dst->length - f->offset) {
                pthread_mutex_unlock(&m->lock);
                return -1;
            }
            if (f->size > 0) {
                memset((uint8_t *)f->dst->cpu_ptr + f->offset, f->value, (size_t)f->size);
            }
            rec.u.blit_fill.dst_gpu_va = f->dst->gpu_va;
            rec.u.blit_fill.offset = f->offset;
            rec.u.blit_fill.size = f->size;
            rec.u.blit_fill.value = f->value;
            break;
        }
        case NVD_CMD_COMPUTE_DISPATCH: {
            const nvd_cmd_compute_dispatch_t *d = &cmd->u.compute;
            if (d->shader) {
                snprintf(rec.u.compute.entry_name,
                         sizeof(rec.u.compute.entry_name),
                         "%s", d->shader->entry_name);
            }
            memcpy(rec.u.compute.grid_size, d->grid_size, sizeof(d->grid_size));
            memcpy(rec.u.compute.threadgroup_size, d->threadgroup_size, sizeof(d->threadgroup_size));
            rec.u.compute.dispatch_threads = d->dispatch_threads;
            for (unsigned b = 0; b < NVD_MAX_BUFFER_BINDINGS; b++) {
                if (d->buffers[b].bound && d->buffers[b].buffer) {
                    rec.u.compute.bound_buffer_mask |= (1U << b);
                    if (b < 8) {
                        rec.u.compute.buffer_gpu_vas[b] = d->buffers[b].buffer->gpu_va;
                        rec.u.compute.buffer_offsets[b] = d->buffers[b].offset;
                    }
                }
            }
            break;
        }
        case NVD_CMD_MEMORY_BARRIER:
            rec.u.barrier.scope = cmd->u.barrier.scope;
            break;
        case NVD_CMD_CLEAR_COLOR:
        case NVD_CMD_DRAW_TRIANGLES:
            pthread_mutex_unlock(&m->lock);
            return -13; /* Use the RM mock for C597 command-stream testing. */
        case NVD_CMD_NOP:
        default:
            continue;
        }

        m->stats.commands_recorded++;
        if (m->record_count < NVD_MOCK_MAX_RECORDS)
            m->records[m->record_count++] = rec;
    }

    pthread_mutex_unlock(&m->lock);
    return 0;
}

static const nvd_backend_ops_t g_mock_ops = {
    .destroy = mock_destroy,
    .get_device_info = mock_get_device_info,
    .buffer_alloc = mock_buffer_alloc,
    .buffer_view = mock_buffer_view,
    .buffer_free = mock_buffer_free,
    .buffer_cpu_ptr = mock_buffer_cpu_ptr,
    .buffer_gpu_va = mock_buffer_gpu_va,
    .buffer_length = mock_buffer_length,
    .buffer_did_modify = mock_buffer_did_modify,
    .texture_alloc = mock_texture_alloc,
    .texture_free = mock_texture_free,
    .texture_get_layout = mock_texture_get_layout,
    .texture_upload = mock_texture_upload,
    .texture_download = mock_texture_download,
    .shader_compile = mock_shader_compile,
    .shader_sass_bytes = mock_shader_sass_bytes,
    .shader_destroy = mock_shader_destroy,
    .queue_create = mock_queue_create,
    .queue_destroy = mock_queue_destroy,
    .submit = mock_submit,
};

nvd_backend_t *
nvd_mock_backend_create(void)
{
    nvd_mock_backend_t *m = calloc(1, sizeof(*m));
    if (!m)
        return NULL;
    m->base.ops = &g_mock_ops;
    pthread_mutex_init(&m->lock, NULL);
    m->next_va = NVD_MOCK_VA_BASE;
    return &m->base;
}

void
nvd_mock_backend_get_stats(const nvd_backend_t *base, nvd_mock_stats_t *out_stats)
{
    if (!base || !out_stats)
        return;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    *out_stats = m->stats;
    pthread_mutex_unlock(&m->lock);
}

size_t
nvd_mock_backend_get_records(const nvd_backend_t *base,
                             nvd_mock_cmd_record_t *out_records,
                             size_t max_records)
{
    if (!base)
        return 0;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    size_t count = m->record_count;
    if (out_records && max_records > 0) {
        size_t n = count < max_records ? count : max_records;
        memcpy(out_records, m->records, n * sizeof(*out_records));
    }
    pthread_mutex_unlock(&m->lock);
    return count;
}

size_t
nvd_mock_backend_get_shader_records(const nvd_backend_t *base,
                                    nvd_mock_shader_record_t *out_records,
                                    size_t max_records)
{
    if (!base)
        return 0;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    size_t count = m->shader_record_count;
    if (out_records && max_records > 0) {
        size_t n = count < max_records ? count : max_records;
        memcpy(out_records, m->shader_records, n * sizeof(*out_records));
    }
    pthread_mutex_unlock(&m->lock);
    return count;
}

void
nvd_mock_backend_reset_records(nvd_backend_t *base)
{
    if (!base)
        return;
    nvd_mock_backend_t *m = (nvd_mock_backend_t *)base;
    pthread_mutex_lock(&m->lock);
    m->record_count = 0;
    m->shader_record_count = 0;
    pthread_mutex_unlock(&m->lock);
}
