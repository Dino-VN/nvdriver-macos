/* SPDX-License-Identifier: MIT
 *
 * Offline mock GPU backend for host-side testing of NVDMetal.bundle without
 * opening any IOKit accelerator port or touching live hardware.
 */

#ifndef NVD_MOCK_BACKEND_H
#define NVD_MOCK_BACKEND_H

#include "nvd_metal_backend.h"

#ifdef __cplusplus
extern "C" {
#endif

typedef struct nvd_mock_shader_record {
    nvd_shader_ir_kind_t ir_kind;
    char entry_name[128];
    size_t ir_size;
    uint32_t ir_magic;
    bool valid_header;
    bool compiled_sass;
    uint32_t sass_size;
    uint32_t num_instrs;
    uint32_t num_gprs;
    uint32_t num_barriers;
    uint32_t buffer_binding_mask;
} nvd_mock_shader_record_t;

typedef struct nvd_mock_cmd_record {
    nvd_cmd_type_t type;
    union {
        struct {
            uint64_t src_gpu_va;
            uint64_t src_offset;
            uint64_t dst_gpu_va;
            uint64_t dst_offset;
            uint64_t size;
        } blit_copy;
        struct {
            uint64_t dst_gpu_va;
            uint64_t offset;
            uint64_t size;
            uint8_t value;
        } blit_fill;
        struct {
            char entry_name[128];
            uint32_t grid_size[3];
            uint32_t threadgroup_size[3];
            bool dispatch_threads;
            uint32_t bound_buffer_mask;
            uint64_t buffer_gpu_vas[8];
            uint64_t buffer_offsets[8];
        } compute;
        struct {
            uint64_t scope;
        } barrier;
    } u;
} nvd_mock_cmd_record_t;

typedef struct nvd_mock_stats {
    uint64_t buffers_allocated;
    uint64_t buffers_freed;
    uint64_t textures_allocated;
    uint64_t textures_freed;
    uint64_t shaders_compiled;
    uint64_t queues_created;
    uint64_t submissions;
    uint64_t commands_recorded;
} nvd_mock_stats_t;

/* Create an offline mock backend targeting Turing TU106 (SM 7.5). */
nvd_backend_t *nvd_mock_backend_create(void);

/* Query recorded commands and stats for test assertions. */
void nvd_mock_backend_get_stats(const nvd_backend_t *backend,
                                nvd_mock_stats_t *out_stats);
size_t nvd_mock_backend_get_records(const nvd_backend_t *backend,
                                    nvd_mock_cmd_record_t *out_records,
                                    size_t max_records);
size_t nvd_mock_backend_get_shader_records(const nvd_backend_t *backend,
                                           nvd_mock_shader_record_t *out_records,
                                           size_t max_records);
void nvd_mock_backend_reset_records(nvd_backend_t *backend);

#ifdef __cplusplus
}
#endif

#endif /* NVD_MOCK_BACKEND_H */
