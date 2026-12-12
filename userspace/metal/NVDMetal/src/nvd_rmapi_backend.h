/* SPDX-License-Identifier: MIT
 *
 * Turing TU106 Metal backend backed by librmapi (live IOKit NVDCore or
 * offline librmapi MockTransport), Mesa AIR->SM75 SASS, Mesa nil layouts,
 * Turing QMD v2.2 (NVC5C0), and Turing GPFIFO pushbuffers (C5C0/C5B5/C56F).
 */

#ifndef NVD_RMAPI_BACKEND_H
#define NVD_RMAPI_BACKEND_H

#include "nvd_metal_backend.h"
#include "nvd_turing_qmd.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Captured prefix only. Decode gp_entry for the full hardware length. */
#define NVD_RMAPI_MAX_PB_DWORDS   2048U
#define NVD_RMAPI_MAX_DISPATCHES  16U
#define NVD_RMAPI_MAX_SUBMISSIONS 64U

/* Backend submission errors, propagated to MTLCommandBuffer.error. */
#define NVD_RMAPI_ERROR_TIMEOUT       (-11)
#define NVD_RMAPI_ERROR_QUEUE_FAILED  (-12)
#define NVD_RMAPI_ERROR_INVALID_COMMAND (-13)

typedef struct nvd_rmapi_dispatch_record {
    char entry_name[128];
    uint64_t program_gpu_va;
    uint64_t qmd_gpu_va;
    uint64_t cb0_gpu_va;
    uint32_t cb0_size;
    uint64_t cb0_entries[NVD_MAX_BUFFER_BINDINGS];
    uint32_t bound_buffer_mask;
    uint32_t register_count;
    uint32_t shared_mem_bytes;
    uint32_t barrier_count;
    nvd_turing_qmd_t qmd;
} nvd_rmapi_dispatch_record_t;

typedef struct nvd_rmapi_submission_record {
    uint64_t queue_id;
    uint64_t fence_value;
    uint64_t gp_entry;
    uint64_t pb_gpu_va;
    uint32_t pb_dwords[NVD_RMAPI_MAX_PB_DWORDS];
    size_t pb_dword_count;
    uint64_t sem_gpu_va;
    uint64_t qmd_sem_gpu_va;
    size_t dispatch_count;
    nvd_rmapi_dispatch_record_t dispatches[NVD_RMAPI_MAX_DISPATCHES];
} nvd_rmapi_submission_record_t;

typedef struct nvd_rmapi_stats {
    bool live_mode;
    uint32_t h_client;
    uint32_t h_device;
    uint32_t h_subdevice;
    uint32_t h_vaspace;
    uint32_t h_usermode;
    uint64_t buffers_allocated;
    uint64_t buffers_freed;
    uint64_t textures_allocated;
    uint64_t textures_freed;
    uint64_t shaders_compiled;
    uint64_t queues_created;
    uint64_t submissions;
    uint64_t last_fence;
    uint64_t schedule_controls;
    uint64_t token_controls;
    uint64_t doorbell_writes;
    uint32_t last_work_submit_token;
    uint64_t completed_submissions;
    uint64_t completion_timeouts;
} nvd_rmapi_stats_t;

/* Create a live RMAPI backend targeting NVDCore via librmapi IokitTransport.
 * Returns NULL if NVDCore is not loaded or RM initialization fails. */
nvd_backend_t *nvd_rmapi_backend_create_live(void);
/* Create a live backend over the type-8 queue of an NVDAccel2 service. */
nvd_backend_t *nvd_rmapi_backend_create_accelerator(uint32_t service);
/* Per-thread failure detail from creation, queue setup or completion timeout. */
const char *nvd_rmapi_backend_last_error(void);

/* Create an offline RMAPI-mock backend backed by librmapi MockTransport
 * (RTX 2060 TU106 simulation). Never opens IOKit or touches hardware. */
nvd_backend_t *nvd_rmapi_backend_create_mock(void);
/* Offline compatibility test: report NV_ERR_NOT_SUPPORTED for this RM class. */
nvd_backend_t *nvd_rmapi_backend_create_mock_rejecting_class(uint32_t class_id);

/* Offline fault injection; both functions refuse live backends. */
bool nvd_rmapi_backend_mock_fail_next_control(nvd_backend_t *backend,
                                              uint32_t command, uint32_t status);
bool nvd_rmapi_backend_mock_stall_next_submission(nvd_backend_t *backend);

/* Inspection helpers for offline tests & command-stream verification. */
void nvd_rmapi_backend_get_stats(const nvd_backend_t *backend,
                                 nvd_rmapi_stats_t *out_stats);
size_t nvd_rmapi_backend_get_submissions(const nvd_backend_t *backend,
                                         nvd_rmapi_submission_record_t *out_records,
                                         size_t max_records);
const void *nvd_rmapi_backend_gpu_va_to_cpu(const nvd_backend_t *backend,
                                            uint64_t gpu_va,
                                            size_t len);
uint64_t nvd_rmapi_backend_shader_gpu_va(const nvd_backend_t *backend,
                                         const nvd_shader_t *shader);

#ifdef __cplusplus
}
#endif

#endif /* NVD_RMAPI_BACKEND_H */
