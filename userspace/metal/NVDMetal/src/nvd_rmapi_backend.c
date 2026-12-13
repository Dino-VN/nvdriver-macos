/* SPDX-License-Identifier: MIT
 *
 * Turing TU106 Metal backend backed by librmapi (userspace/rmapi/librmapi).
 *
 * Wire struct layouts match userspace/rmapi/nvd-uapi/src/{wire,classes,controls}.rs
 * and are verified at compile time with _Static_assert(sizeof/offsetof).
 */

#include "nvd_rmapi_backend.h"
#include "nvd_air_compiler.h"
#include "nvd_air.h"
#include "nvd_nil_layout.h"
#include "nvd_texture_shadow.h"
#include "nvd_pushbuf.h"
#include "nvd_turing_qmd.h"

#include <pthread.h>
#include <math.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

/* --------------------------------------------------------------------------
 * librmapi C ABI declarations (userspace/rmapi/librmapi/src/cabi.rs)
 * and wire structs (userspace/rmapi/nvd-uapi/src/{wire,classes,controls}.rs)
 * -------------------------------------------------------------------------- */

typedef struct NvdRmHandle NvdRmHandle;

#define NVD_RM_OK                          0x00000000U
#define NVD_RM_DRIVER_VERSION              "580.178.04"

#define NVD_RM_CLASS_ROOT_CLIENT           0x0041U
#define NVD_RM_CLASS_DEVICE                0x0080U
#define NVD_RM_CLASS_SUBDEVICE             0x2080U
#define NVD_RM_CLASS_VASPACE_FERMI         0x90F1U
#define NVD_RM_CLASS_MEMORY_SYSTEM         0x003EU
#define NVD_RM_CLASS_MEMORY_LOCAL_USER     0x0040U
#define NVD_RM_CLASS_KEPLER_CHANNEL_GRP_A  0xA06CU
#define NVD_RM_CLASS_TURING_USERMODE_A     0xC461U
#define NVD_RM_CLASS_TURING_GPFIFO_A       0xC46FU
#define NVD_RM_CLASS_TURING_DMA_COPY_A     0xC5B5U
#define NVD_RM_CLASS_TURING_COMPUTE_A      0xC5C0U
#define NVD_RM_CLASS_TURING_3D_A           0xC597U

#define NVD_RM_CMD_GPU_GET_NAME_STRING     0x20800110U
#define NVD_RM_CMD_FB_GET_INFO_V2          0x20801303U
#define NVD_RM_FB_INFO_RAM_SIZE            0x08U
/* core/nv-core/src/rmapi/channel.rs: schedule (3 bytes), work_submit_token (4 bytes). */
#define NVD_RM_CMD_TSG_GPFIFO_SCHEDULE     0xA06C0101U
#define NVD_RM_CMD_GPFIFO_GET_SUBMIT_TOKEN 0xC36F0108U

#define NVD_RM_ATTR_LOCATION_VIDMEM        (0U << 25)
#define NVD_RM_ATTR_LOCATION_PCI           (1U << 25)
#define NVD_RM_ATTR_PHYS_CONTIGUOUS        (1U << 27)
#define NVD_RM_ATTR_PHYS_NONCONTIGUOUS     (2U << 27)
#define NVD_RM_ATTR_COHERENCY_CACHED       (1U << 29)
#define NVD_RM_ATTR_COHERENCY_WC           (2U << 29)

/* USERD GPGet/GPPut offsets (clc46f.h:60-61) & Turing Usermode doorbell (fifo.rs:246-248). */
#define NVD_USERD_OFFSET_GPGET             0x88U
#define NVD_USERD_OFFSET_GPPUT             0x8CU
#define NVD_USERMODE_DOORBELL_OFFSET       0x90U

/* Compute shader virtual windows (core/nv-core/src/compute/gv100.rs:144-147). */
#define NVD_SHADER_SHARED_WINDOW_VA        0x00000000FE000000ULL
#define NVD_SHADER_LOCAL_WINDOW_VA         0x00000000FF000000ULL

/* Turing Compute A SLM methods (Mesa clc5c0.h:376-383,494-498 & nvk_queue.c:224-233). */
#define NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_NON_THROTTLED_A 0x02E4U
#define NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_A               0x0790U

/* TU106 SM 7.5 SLM geometry (Mesa nouveau_device.c:129-130,209-210 & nvk_device.c:68-100). */
#define NVD_TU106_MAX_WARPS_PER_MP                         32ULL
#define NVD_TU106_MP_PER_TPC                               2ULL
#define NVD_TU106_MAX_TPC_COUNT                            18ULL

typedef struct nvd_rm_pci_info {
    uint32_t domain;
    uint8_t bus;
    uint8_t slot;
    uint8_t function;
    uint8_t _pad;
    uint16_t vendor_id;
    uint16_t device_id;
} nvd_rm_pci_info_t;

typedef struct nvd_rm_card_info {
    uint8_t valid;
    uint8_t _pad0[3];
    nvd_rm_pci_info_t pci_info;
    uint32_t gpu_id;
    uint16_t interrupt_line;
    uint16_t _pad1;
    uint64_t reg_address;
    uint64_t reg_size;
    uint64_t fb_address;
    uint64_t fb_size;
    uint32_t minor_number;
    uint8_t dev_name[10];
    uint8_t _pad2[2];
} nvd_rm_card_info_t;

typedef struct nvd_rm_api_version {
    uint32_t cmd;
    uint32_t reply;
    uint8_t version_string[64];
} nvd_rm_api_version_t;

typedef struct nvd_rm_alloc {
    uint32_t h_root;
    uint32_t h_parent;
    uint32_t h_new;
    uint32_t class_id;
    uint64_t params;
    uint64_t rights;
    uint32_t params_size;
    uint32_t flags;
    uint32_t status;
    uint32_t _pad;
} nvd_rm_alloc_t;

typedef struct nvd_rm_free {
    uint32_t h_root;
    uint32_t h_parent;
    uint32_t h_object;
    uint32_t status;
} nvd_rm_free_t;

typedef struct nvd_rm_control {
    uint32_t h_client;
    uint32_t h_object;
    uint32_t cmd;
    uint32_t flags;
    uint64_t params;
    uint32_t params_size;
    uint32_t status;
} nvd_rm_control_t;

typedef struct nvd_rm_map_memory {
    uint32_t h_client;
    uint32_t h_device;
    uint32_t h_memory;
    uint32_t _pad0;
    uint64_t offset;
    uint64_t length;
    uint64_t p_linear_address;
    uint32_t status;
    uint32_t flags;
    int32_t fd;
    uint32_t _pad1;
} nvd_rm_map_memory_t;

typedef struct nvd_rm_unmap_memory {
    uint32_t h_client;
    uint32_t h_device;
    uint32_t h_memory;
    uint32_t _pad0;
    uint64_t p_linear_address;
    uint32_t status;
    uint32_t flags;
} nvd_rm_unmap_memory_t;

typedef struct nvd_rm_map_memory_dma {
    uint32_t h_client;
    uint32_t h_device;
    uint32_t h_dma;
    uint32_t h_memory;
    uint64_t offset;
    uint64_t length;
    uint32_t flags;
    uint32_t flags2;
    uint32_t kind_override;
    uint32_t _pad0;
    uint64_t dma_offset;
    uint32_t status;
    uint32_t _pad1;
} nvd_rm_map_memory_dma_t;

typedef struct nvd_rm_unmap_memory_dma {
    uint32_t h_client;
    uint32_t h_device;
    uint32_t h_dma;
    uint32_t h_memory;
    uint32_t flags;
    uint32_t _pad0;
    uint64_t dma_offset;
    uint64_t size;
    uint32_t status;
    uint32_t _pad1;
} nvd_rm_unmap_memory_dma_t;

typedef struct nvd_nv0080_alloc_params {
    uint32_t device_id;
    uint32_t h_client_share;
    uint32_t h_target_client;
    uint32_t h_target_device;
    uint32_t flags;
    uint32_t _pad0;
    uint64_t va_space_size;
    uint64_t va_start_internal;
    uint64_t va_limit_internal;
    uint32_t va_mode;
    uint32_t _pad1;
} nvd_nv0080_alloc_params_t;

typedef struct nvd_nv2080_alloc_params {
    uint32_t sub_device_id;
} nvd_nv2080_alloc_params_t;

typedef struct nvd_nv_vaspace_alloc_params {
    uint32_t index;
    uint32_t flags;
    uint64_t va_size;
    uint64_t va_start_internal;
    uint64_t va_limit_internal;
    uint32_t big_page_size;
    uint32_t _pad0;
    uint64_t va_base;
    uint32_t pasid;
    uint32_t _pad1;
} nvd_nv_vaspace_alloc_params_t;

typedef struct nvd_nv_memory_alloc_params {
    uint32_t owner;
    uint32_t kind;
    uint32_t flags;
    uint32_t width;
    uint32_t height;
    uint32_t pitch;
    uint32_t attr;
    uint32_t attr2;
    uint32_t format;
    uint32_t compr_covg;
    uint32_t zcull_covg;
    uint32_t _pad0;
    uint64_t range_lo;
    uint64_t range_hi;
    uint64_t size;
    uint64_t alignment;
    uint64_t offset;
    uint64_t limit;
    uint64_t address;
    uint32_t ctag_offset;
    uint32_t h_va_space;
    uint32_t internal_flags;
    uint32_t tag;
    int32_t numa_node;
    uint32_t _pad1;
} nvd_nv_memory_alloc_params_t;

typedef struct nvd_nv_channel_group_alloc_params {
    uint32_t h_object_error;
    uint32_t h_object_ecc_error;
    uint32_t h_va_space;
    uint32_t engine_type;
    uint32_t _reserved;
} nvd_nv_channel_group_alloc_params_t;

typedef struct nvd_nv_channel_alloc_params {
    uint32_t h_object_error;
    uint32_t h_object_buffer;
    uint64_t gp_fifo_offset;
    uint32_t gp_fifo_entries;
    uint32_t flags;
    uint32_t h_context_share;
    uint32_t h_va_space;
    uint32_t h_userd_memory[8];
    uint64_t userd_offset[8];
    uint32_t engine_type;
    uint32_t cid;
    uint32_t sub_device_id;
    uint32_t h_object_ecc_error;
    uint8_t kernel_tail[224];
} nvd_nv_channel_alloc_params_t;

typedef struct nvd_ctrl_gpu_name_string {
    uint32_t flags;
    char name[128];
} nvd_ctrl_gpu_name_string_t;

typedef struct nvd_ctrl_fb_info_entry {
    uint32_t index;
    uint32_t data;
} nvd_ctrl_fb_info_entry_t;

typedef struct nvd_ctrl_fb_get_info_v2 {
    uint32_t fb_info_list_size;
    nvd_ctrl_fb_info_entry_t fb_info_list[128];
} nvd_ctrl_fb_get_info_v2_t;

/* R580 ctrla06fgpfifo.h:69-73 (NVA06F_CTRL_GPFIFO_SCHEDULE_PARAMS). */
typedef struct nvd_ctrl_gpfifo_schedule {
    uint8_t b_enable;
    uint8_t b_skip_submit;
    uint8_t b_skip_enable;
} nvd_ctrl_gpfifo_schedule_t;

/* R580 ctrlc36f.h:83-85 (NVC36F_CTRL_CMD_GPFIFO_GET_WORK_SUBMIT_TOKEN_PARAMS). */
typedef struct nvd_ctrl_work_submit_token {
    uint32_t work_submit_token;
} nvd_ctrl_work_submit_token_t;

_Static_assert(sizeof(nvd_ctrl_gpfifo_schedule_t) == 3, "GpfifoSchedule ABI mismatch");
_Static_assert(sizeof(nvd_ctrl_work_submit_token_t) == 4, "WorkSubmitToken ABI mismatch");

_Static_assert(sizeof(nvd_rm_pci_info_t) == 12, "PciInfo ABI mismatch");
_Static_assert(sizeof(nvd_rm_card_info_t) == 72, "CardInfo ABI mismatch");
_Static_assert(sizeof(nvd_rm_api_version_t) == 72, "RmApiVersion ABI mismatch");
_Static_assert(sizeof(nvd_rm_alloc_t) == 48 && offsetof(nvd_rm_alloc_t, status) == 40,
               "RmAlloc ABI mismatch");
_Static_assert(sizeof(nvd_rm_free_t) == 16 && offsetof(nvd_rm_free_t, status) == 12,
               "RmFree ABI mismatch");
_Static_assert(sizeof(nvd_rm_control_t) == 32 && offsetof(nvd_rm_control_t, status) == 28,
               "RmControl ABI mismatch");
_Static_assert(sizeof(nvd_rm_map_memory_t) == 56 && offsetof(nvd_rm_map_memory_t, status) == 40,
               "RmMapMemory ABI mismatch");
_Static_assert(sizeof(nvd_rm_unmap_memory_t) == 32 && offsetof(nvd_rm_unmap_memory_t, status) == 24,
               "RmUnmapMemory ABI mismatch");
_Static_assert(sizeof(nvd_rm_map_memory_dma_t) == 64 &&
                   offsetof(nvd_rm_map_memory_dma_t, dma_offset) == 48 &&
                   offsetof(nvd_rm_map_memory_dma_t, status) == 56,
               "RmMapMemoryDma ABI mismatch");
_Static_assert(sizeof(nvd_rm_unmap_memory_dma_t) == 48 &&
                   offsetof(nvd_rm_unmap_memory_dma_t, status) == 40,
               "RmUnmapMemoryDma ABI mismatch");
_Static_assert(sizeof(nvd_nv0080_alloc_params_t) == 56, "Nv0080AllocParams ABI mismatch");
_Static_assert(sizeof(nvd_nv2080_alloc_params_t) == 4, "Nv2080AllocParams ABI mismatch");
_Static_assert(sizeof(nvd_nv_vaspace_alloc_params_t) == 56, "NvVaspaceAllocParams ABI mismatch");
_Static_assert(sizeof(nvd_nv_memory_alloc_params_t) == 128, "NvMemoryAllocParams ABI mismatch");
_Static_assert(sizeof(nvd_nv_channel_group_alloc_params_t) == 20, "NvChannelGroupAllocParams ABI mismatch");
_Static_assert(sizeof(nvd_nv_channel_alloc_params_t) == 368 &&
                   offsetof(nvd_nv_channel_alloc_params_t, cid) == 0x84,
               "NvChannelAllocParams ABI mismatch");
_Static_assert(sizeof(nvd_ctrl_gpu_name_string_t) == 132, "CtrlGpuNameString ABI mismatch");
_Static_assert(sizeof(nvd_ctrl_fb_get_info_v2_t) == 1028, "CtrlFbGetInfoV2 ABI mismatch");

extern NvdRmHandle *nvd_rm_open_live(void);
extern NvdRmHandle *nvd_rm_open_accelerator(uint32_t service);
extern NvdRmHandle *nvd_rm_open_mock(void);
extern void nvd_rm_close(NvdRmHandle *handle);
extern uint32_t nvd_rm_card_info(NvdRmHandle *handle,
                                 nvd_rm_card_info_t *out_cards,
                                 size_t max_cards,
                                 size_t *out_count);
extern uint32_t nvd_rm_negotiate_version(NvdRmHandle *handle, nvd_rm_api_version_t *req);
extern uint32_t nvd_rm_alloc(NvdRmHandle *handle, nvd_rm_alloc_t *req, void *params);
extern uint32_t nvd_rm_import_iosurface(NvdRmHandle *handle, uint32_t client, uint32_t device,
                                         uint32_t memory, uint32_t surface_id, uint64_t bytes,
                                         uint64_t user_address);
extern uint32_t nvd_rm_free(NvdRmHandle *handle, nvd_rm_free_t *req);
extern uint32_t nvd_rm_control(NvdRmHandle *handle, nvd_rm_control_t *req, void *params);
extern bool nvd_rm_mock_fail_next_control(NvdRmHandle *handle, uint32_t command, uint32_t status);
extern bool nvd_rm_mock_fail_next_alloc(NvdRmHandle *handle, uint32_t class_id, uint32_t status);
extern uint32_t nvd_rm_map_memory(NvdRmHandle *handle,
                                  nvd_rm_map_memory_t *req,
                                  uint64_t *out_va,
                                  uint64_t *out_size);
extern uint32_t nvd_rm_unmap_memory(NvdRmHandle *handle, nvd_rm_unmap_memory_t *req);
extern uint32_t nvd_rm_map_memory_dma(NvdRmHandle *handle, nvd_rm_map_memory_dma_t *req);
extern uint32_t nvd_rm_unmap_memory_dma(NvdRmHandle *handle, nvd_rm_unmap_memory_dma_t *req);

/* --------------------------------------------------------------------------
 * Backend internal structures
 * -------------------------------------------------------------------------- */

#define NVD_RMAPI_MAX_VA_ENTRIES  512U

/* Per-queue 1 MiB sysmem ring layout (all sub-regions >= 256 B aligned). */
#define NVD_Q_RING_TOTAL_BYTES    0x100000ULL /* 1 MiB */
#define NVD_Q_OFF_USERD           0x00000ULL  /* 4 KiB: Nvc46fControl */
#define NVD_Q_OFF_GPFIFO          0x01000ULL  /* 8 KiB: 1024 x 8 B GP entries */
#define NVD_Q_GPFIFO_ENTRIES      1024U
#define NVD_Q_OFF_SEM_MAIN        0x03000ULL  /* 8 B: 64-bit GPFIFO completion fence */
#define NVD_Q_OFF_SEM_QMD         0x03010ULL  /* 4 B: 32-bit QMD release0 semaphore */
#define NVD_Q_OFF_SEM_DRAW        0x03020ULL  /* 8 B: pre/post-draw completion checkpoint */
#define NVD_Q_OFF_INIT_PB         0x04000ULL  /* 4 KiB: channel init pushbuf */
#define NVD_Q_OFF_ZERO_PAGE       0x05000ULL  /* 4 KiB: C597 vertex stream substitute */
#define NVD_Q_OFF_PB_RING         0x08000ULL  /* 256 KiB: pushbuffer ring */
#define NVD_Q_PB_RING_BYTES       0x40000ULL
#define NVD_Q_OFF_QMD_RING        0x48000ULL  /* 256 KiB: 1024 x 256 B QMD slots */
#define NVD_Q_QMD_SLOTS           1024U
#define NVD_Q_OFF_CB0_RING        0x88000ULL  /* 256 KiB: 1024 x 256 B CB0 slots */
#define NVD_Q_CB0_SLOTS           1024U
#define NVD_Q_CB0_SLOT_BYTES      256U
#define NVD_Q_OFF_SAMPLE_POOLS    0xc8000ULL
#define NVD_Q_POOL_BYTES          0x1000ULL /* page-aligned TIC and TSC tables */
/* Each sampled draw or dispatch keeps its own descriptor pair up to the fence. */
#define NVD_DESCRIPTOR_WORDS 8U /* nil_descriptor and nvd_encode_sampler */
_Static_assert((NVD_AIR_SAMPLE_POOL_INDEX + NVD_MAX_TEXTURE_BINDINGS) * NVD_DESCRIPTOR_WORDS * 4 <= NVD_Q_POOL_BYTES &&
               (NVD_AIR_SAMPLE_POOL_INDEX + NVD_MAX_SAMPLER_BINDINGS) * NVD_DESCRIPTOR_WORDS * 4 <= NVD_Q_POOL_BYTES,
               "sample descriptors exceed a queue table");
#define NVD_Q_POOL_PAIRS ((NVD_Q_RING_TOTAL_BYTES - NVD_Q_OFF_SAMPLE_POOLS) / (2 * NVD_Q_POOL_BYTES))
_Static_assert(2 * NVD_Q_POOL_PAIRS + NVD_RMAPI_MAX_DISPATCHES <= NVD_Q_CB0_SLOTS,
               "draw and compute constants must not wrap within a submission");

_Static_assert(NVD_Q_OFF_CB0_RING + NVD_Q_CB0_SLOTS * NVD_Q_CB0_SLOT_BYTES <= NVD_Q_OFF_SAMPLE_POOLS,
               "CB0 and descriptor pools overlap");
_Static_assert(NVD_Q_OFF_SAMPLE_POOLS + NVD_Q_POOL_PAIRS * 2 * NVD_Q_POOL_BYTES <= NVD_Q_RING_TOTAL_BYTES,
               "descriptor pools exceed the queue ring");

typedef struct nvd_rmapi_va_entry {
    uint64_t gpu_va;
    void *cpu_ptr;
    size_t size;
    bool active;
} nvd_rmapi_va_entry_t;

typedef struct nvd_rmapi_gpu_alloc {
    uint32_t h_mem;
    uint64_t gpu_va;
    uint64_t alloc_size;
    void *cpu_ptr;
    uint64_t cpu_addr_key;
    bool cpu_mapped;
    bool dma_mapped;
} nvd_rmapi_gpu_alloc_t;

struct nvd_buffer {
    nvd_backend_t *owner;
    nvd_rmapi_gpu_alloc_t mem;
    uint64_t length;
    nvd_storage_mode_t storage_mode;
    bool imported_source;
    bool is_view;
};

struct nvd_texture {
    nvd_texture_desc_t desc;
    nvd_nil_layout_t layout;
    nvd_rmapi_gpu_alloc_t mem;
    uint8_t *host_shadow;
    size_t host_shadow_size;
};

struct nvd_shader {
    char entry_name[128];
    nvd_shader_ir_kind_t ir_kind;
    nvd_shader_info_t info;
    uint8_t *sass_code;
    size_t sass_size;
    nvd_rmapi_gpu_alloc_t code_mem;
    uint32_t graphics_header[32];
    uint32_t required_textures, required_samplers;
    bool writes_texture;
};

struct nvd_queue {
    uint64_t id;
    uint32_t max_cmd_buffers;
    uint32_t h_tsg;
    uint32_t h_channel;
    uint32_t h_compute;
    uint32_t h_copy;
    uint32_t h_graphics;
    bool graphics_helpers_initialized;
    uint32_t cid;
    uint32_t work_submit_token;
    nvd_rmapi_gpu_alloc_t ring;
    /* TU106 USERD is a 512-byte VRAM object (ga10x_objects.rs::channel_alloc).
     * Keep the CPU-visible BAR1 alias separate from the sysmem GPFIFO ring. */
    nvd_rmapi_gpu_alloc_t userd;
    uint32_t gp_put;
    uint64_t pb_cursor;
    uint32_t qmd_slot;
    uint32_t cb0_slot;
    uint64_t bound_slm_va;
    uint64_t bound_slm_bytes_per_tpc;
    uint64_t next_fence;
    bool failed;
};

typedef struct nvd_rmapi_backend {
    nvd_backend_t base;
    pthread_mutex_t lock;
    NvdRmHandle *rm;
    bool live_mode;
    uint32_t next_handle;
    uint32_t h_client;
    uint32_t h_device;
    uint32_t h_subdevice;
    uint32_t h_vaspace;
    uint32_t h_usermode;
    void *usermode_cpu;
    uint64_t usermode_addr_key;
    nvd_rmapi_gpu_alloc_t slm_mem;
    uint64_t slm_bytes_per_warp;
    uint64_t slm_bytes_per_tpc;
    nvd_device_info_t dev_info;
    uint64_t next_queue_id;
    nvd_rmapi_stats_t stats;
    nvd_rmapi_va_entry_t va_map[NVD_RMAPI_MAX_VA_ENTRIES];
    nvd_rmapi_submission_record_t *submissions;
    size_t submission_count;
    bool mock_stall_next_submission;
    bool quarantined;
} nvd_rmapi_backend_t;

static _Thread_local char g_backend_error[384];

const char *
nvd_rmapi_backend_last_error(void)
{
    return g_backend_error;
}

static void
creation_error(const char *step, uint32_t status)
{
    snprintf(g_backend_error, sizeof(g_backend_error), "%s failed: status=0x%08x%s",
             step, status, status == 0x56 ? " (NV_ERR_NOT_SUPPORTED)" : "");
}

static bool
alloc_checked(nvd_rmapi_backend_t *b, nvd_rm_alloc_t *req, void *params, const char *step)
{
    uint32_t status = nvd_rm_alloc(b->rm, req, params);
    if (status != NVD_RM_OK)
        creation_error(step, status);
    return status == NVD_RM_OK;
}

/* All submission waits use elapsed monotonic time, not a sleep-count estimate. */
static uint64_t
monotonic_ns(void)
{
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000000000ULL + (uint64_t)now.tv_nsec;
}

static bool
wait_fence(volatile uint64_t *semaphore, uint64_t fence)
{
    const uint64_t start = monotonic_ns();
    do {
        if (__atomic_load_n(semaphore, __ATOMIC_ACQUIRE) >= fence)
            return true;
        usleep(10);
    } while (monotonic_ns() - start < 2000000000ULL);
    return false;
}

/* Caller holds the backend lock. Token 0 is a valid RM reply. */
static void
ring_doorbell(nvd_rmapi_backend_t *b, nvd_queue_t *q)
{
    // Publish cached USERD/ring writes and WC shader uploads before MMIO.
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    volatile uint32_t *doorbell =
        (volatile uint32_t *)((uint8_t *)b->usermode_cpu + NVD_USERMODE_DOORBELL_OFFSET);
    *doorbell = q->work_submit_token;
    b->stats.doorbell_writes++;
    b->stats.last_work_submit_token = q->work_submit_token;
}

/* Known shader IR magic words (little-endian). */
#define NVD_MAGIC_LLVM_BC      0xDEC04342U
#define NVD_MAGIC_LLVM_WRAPPER 0x0B17C0DEU
#define NVD_MAGIC_SPIRV        0x07230203U

static uint64_t
align_up_u64(uint64_t val, uint64_t align)
{
    return (val + align - 1ULL) & ~(align - 1ULL);
}

static uint32_t
rmapi_next_handle(nvd_rmapi_backend_t *b)
{
    uint32_t h = b->next_handle++;
    if (b->next_handle == 0)
        b->next_handle = 0x20000001U;
    return h;
}

static void
va_map_register(nvd_rmapi_backend_t *b, uint64_t gpu_va, void *cpu_ptr, size_t size)
{
    if (!gpu_va || !cpu_ptr || size == 0)
        return;
    for (size_t i = 0; i < NVD_RMAPI_MAX_VA_ENTRIES; i++) {
        if (!b->va_map[i].active) {
            b->va_map[i].gpu_va = gpu_va;
            b->va_map[i].cpu_ptr = cpu_ptr;
            b->va_map[i].size = size;
            b->va_map[i].active = true;
            return;
        }
    }
}

static void
va_map_unregister(nvd_rmapi_backend_t *b, uint64_t gpu_va)
{
    if (!gpu_va)
        return;
    for (size_t i = 0; i < NVD_RMAPI_MAX_VA_ENTRIES; i++) {
        if (b->va_map[i].active && b->va_map[i].gpu_va == gpu_va) {
            b->va_map[i].active = false;
            return;
        }
    }
}

static void rmapi_gpu_free(nvd_rmapi_backend_t *b, nvd_rmapi_gpu_alloc_t *mem);

/* Caller holds b->lock. Consume the RM handle even on mapping failure.
 * A borrowed IOSurface pointer is never an RM-owned CPU mapping. */
static bool
rmapi_map_dma(nvd_rmapi_backend_t *b, nvd_rmapi_gpu_alloc_t *mem)
{
    nvd_rm_map_memory_dma_t req = {
        .h_client = b->h_client, .h_device = b->h_device,
        .h_dma = b->h_vaspace, .h_memory = mem->h_mem, .length = mem->alloc_size,
    };
    uint32_t status = nvd_rm_map_memory_dma(b->rm, &req);
    if (status != NVD_RM_OK || !req.dma_offset) {
        creation_error("GPU DMA mapping", status);
        rmapi_gpu_free(b, mem);
        return false;
    }
    mem->gpu_va = req.dma_offset;
    mem->dma_mapped = true;
    if (mem->cpu_ptr)
        va_map_register(b, mem->gpu_va, mem->cpu_ptr, (size_t)mem->alloc_size);
    return true;
}

/* Allocate RM memory (sysmem or VRAM), optionally map CPU VA, and DMA-map GPU VA.
 * Caller holds b->lock. */
static bool
rmapi_gpu_alloc(nvd_rmapi_backend_t *b,
                uint64_t size_bytes,
                bool sysmem,
                bool map_cpu,
                nvd_rmapi_gpu_alloc_t *out)
{
    memset(out, 0, sizeof(*out));
    if (b->quarantined) {
        snprintf(g_backend_error, sizeof(g_backend_error), "RM session quarantined");
        return false;
    }
    uint64_t alloc_sz = align_up_u64(size_bytes ? size_bytes : 4096ULL, 4096ULL);

    nvd_nv_memory_alloc_params_t mp;
    memset(&mp, 0, sizeof(mp));
    mp.owner = b->h_client;
    mp.size = alloc_sz;
    mp.alignment = 4096ULL;
    mp.attr = sysmem
                  ? (NVD_RM_ATTR_LOCATION_PCI | NVD_RM_ATTR_PHYS_NONCONTIGUOUS | NVD_RM_ATTR_COHERENCY_CACHED)
                  : (NVD_RM_ATTR_LOCATION_VIDMEM | NVD_RM_ATTR_PHYS_CONTIGUOUS | NVD_RM_ATTR_COHERENCY_WC);

    nvd_rm_alloc_t req;
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = b->h_device;
    req.h_new = rmapi_next_handle(b);
    req.class_id = sysmem ? NVD_RM_CLASS_MEMORY_SYSTEM : NVD_RM_CLASS_MEMORY_LOCAL_USER;
    req.params_size = (uint32_t)sizeof(mp);

    if (!alloc_checked(b, &req, &mp, sysmem ? "system memory allocation" : "VRAM allocation"))
        return false;

    out->h_mem = req.h_new;
    out->alloc_size = alloc_sz;

    if (map_cpu) {
        nvd_rm_map_memory_t mreq;
        memset(&mreq, 0, sizeof(mreq));
        mreq.h_client = b->h_client;
        mreq.h_device = b->h_device;
        mreq.h_memory = out->h_mem;
        mreq.offset = 0;
        mreq.length = alloc_sz;

        uint64_t va = 0, mapped_sz = 0;
        uint32_t status = nvd_rm_map_memory(b->rm, &mreq, &va, &mapped_sz);
        if (status != NVD_RM_OK || !va) {
            creation_error("CPU mapping", status);
            nvd_rm_free_t freq = { b->h_client, b->h_device, out->h_mem, 0 };
            (void)nvd_rm_free(b->rm, &freq);
            memset(out, 0, sizeof(*out));
            return false;
        }
        out->cpu_ptr = (void *)(uintptr_t)va;
        out->cpu_addr_key = mreq.p_linear_address ? mreq.p_linear_address : va;
        out->cpu_mapped = true;
    }

    return rmapi_map_dma(b, out);
}

/* Caller holds b->lock. */
static void
rmapi_gpu_free(nvd_rmapi_backend_t *b, nvd_rmapi_gpu_alloc_t *mem)
{
    if (!mem || mem->h_mem == 0)
        return;
    // A channel that RM could not release may still reference these mappings.
    if (b->quarantined)
        return;

    if (mem->cpu_ptr && mem->gpu_va)
        va_map_unregister(b, mem->gpu_va);

    if (mem->dma_mapped) {
        nvd_rm_unmap_memory_dma_t ud;
        memset(&ud, 0, sizeof(ud));
        ud.h_client = b->h_client;
        ud.h_device = b->h_device;
        ud.h_dma = b->h_vaspace;
        ud.h_memory = mem->h_mem;
        ud.dma_offset = mem->gpu_va;
        ud.size = mem->alloc_size;
        (void)nvd_rm_unmap_memory_dma(b->rm, &ud);
    }

    if (mem->cpu_mapped) {
        nvd_rm_unmap_memory_t um;
        memset(&um, 0, sizeof(um));
        um.h_client = b->h_client;
        um.h_device = b->h_device;
        um.h_memory = mem->h_mem;
        um.p_linear_address = mem->cpu_addr_key;
        (void)nvd_rm_unmap_memory(b->rm, &um);
    }

    nvd_rm_free_t fr = { b->h_client, b->h_device, mem->h_mem, 0 };
    (void)nvd_rm_free(b->rm, &fr);
    memset(mem, 0, sizeof(*mem));
}

/* --------------------------------------------------------------------------
 * nvd_backend_ops_t implementation
 * -------------------------------------------------------------------------- */

static void
rmapi_destroy(nvd_backend_t *base)
{
    if (!base)
        return;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;

    if (b->quarantined) {
        // Retain the connection and all RM mappings for process lifetime when
        // RM cannot confirm channel teardown. Closing it could revoke live DMA.
        fprintf(stderr, "NVDMetal: retaining unquiesced RM session\n");
        return;
    }

    if (b->rm) {
        rmapi_gpu_free(b, &b->slm_mem);
        if (b->usermode_cpu && b->h_usermode) {
            nvd_rm_unmap_memory_t um;
            memset(&um, 0, sizeof(um));
            um.h_client = b->h_client;
            um.h_device = b->h_subdevice;
            um.h_memory = b->h_usermode;
            um.p_linear_address = b->usermode_addr_key;
            (void)nvd_rm_unmap_memory(b->rm, &um);
        }
        if (b->h_client) {
            nvd_rm_free_t fr = { b->h_client, 0, b->h_client, 0 };
            (void)nvd_rm_free(b->rm, &fr);
        }
        nvd_rm_close(b->rm);
        b->rm = NULL;
    }

    free(b->submissions);
    pthread_mutex_destroy(&b->lock);
    free(b);
}

static void
rmapi_get_device_info(nvd_backend_t *base, nvd_device_info_t *out)
{
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    if (!b || !out)
        return;
    *out = b->dev_info;
}

static nvd_buffer_t *
rmapi_buffer_alloc(nvd_backend_t *base,
                   uint64_t length,
                   nvd_storage_mode_t storage_mode,
                   const void *initial_bytes)
{
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    nvd_buffer_t *buf = calloc(1, sizeof(*buf));
    g_backend_error[0] = 0;
    if (!buf) {
        snprintf(g_backend_error, sizeof(g_backend_error), "buffer metadata allocation failed");
        return NULL;
    }

    bool sysmem = (storage_mode != NVD_STORAGE_PRIVATE);
    bool map_cpu = !b->live_mode || sysmem || (initial_bytes != NULL);

    pthread_mutex_lock(&b->lock);
    bool ok = rmapi_gpu_alloc(b, length, sysmem, map_cpu, &buf->mem);
    if (ok) {
        b->stats.buffers_allocated++;
    }
    pthread_mutex_unlock(&b->lock);

    if (!ok) {
        free(buf);
        return NULL;
    }

    if (initial_bytes && length > 0 && buf->mem.cpu_ptr)
        memcpy(buf->mem.cpu_ptr, initial_bytes, (size_t)length);

    buf->owner = base;
    buf->length = length;
    buf->storage_mode = storage_mode;
    return buf;
}

static nvd_buffer_t *
rmapi_buffer_import_iosurface(nvd_backend_t *base, uint32_t surface_id, uint64_t length, void *address)
{
    // Match QueueSurfaceImport in userspace/rmapi/librmapi/src/transport.rs.
    uint64_t va = (uintptr_t)address;
    if (!surface_id || !va || !length || length > (64ULL << 20) ||
        ((va | length) & 4095) || va > UINT64_MAX - length)
        return NULL;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    nvd_buffer_t *buf = calloc(1, sizeof(*buf));
    if (!buf)
        return NULL;

    pthread_mutex_lock(&b->lock);
    bool ok = false;
    if (!b->quarantined && b->live_mode) {
        uint32_t handle = rmapi_next_handle(b);
        if (nvd_rm_import_iosurface(b->rm, b->h_client, b->h_device, handle,
                                    surface_id, length, va) == NVD_RM_OK) {
            buf->mem.h_mem = handle;
            buf->mem.alloc_size = length;
            buf->mem.cpu_ptr = address;
            ok = rmapi_map_dma(b, &buf->mem);
        }
    } else if (!b->live_mode) {
        // MockTransport does not import kernel objects. Reserve a mock GPU VA
        // with no CPU map, then associate that VA with the producer's memory.
        ok = rmapi_gpu_alloc(b, length, true, false, &buf->mem);
        if (ok) {
            buf->mem.cpu_ptr = address;
            va_map_register(b, buf->mem.gpu_va, address, (size_t)length);
        }
    }
    if (ok)
        b->stats.buffers_allocated++;
    pthread_mutex_unlock(&b->lock);
    if (!ok) {
        free(buf);
        return NULL;
    }
    buf->owner = base;
    buf->length = length;
    buf->storage_mode = NVD_STORAGE_SHARED;
    buf->imported_source = true;
    return buf;
}

static nvd_buffer_t *
rmapi_buffer_view(nvd_backend_t *base, nvd_buffer_t *parent,
                  uint64_t offset, uint64_t length)
{
    if (!base || !parent || parent->owner != base || parent->is_view ||
        parent->imported_source || !length || offset > parent->length ||
        length > parent->length - offset ||
        parent->mem.gpu_va > UINT64_MAX - (offset + length))
        return NULL;

    nvd_buffer_t *view = calloc(1, sizeof(*view));
    if (!view)
        return NULL;
    view->owner = base;
    view->is_view = true;
    /* The parent owns the RM handle, DMA and CPU mappings, and VA record. */
    view->mem.gpu_va = parent->mem.gpu_va + offset;
    if (parent->mem.cpu_ptr)
        view->mem.cpu_ptr = (uint8_t *)parent->mem.cpu_ptr + offset;
    view->length = length;
    view->storage_mode = parent->storage_mode;
    return view;
}

static void
rmapi_buffer_free(nvd_backend_t *base, nvd_buffer_t *buf)
{
    if (!buf)
        return;
    if (buf->is_view) {
        free(buf);
        return;
    }
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    rmapi_gpu_free(b, &buf->mem);
    b->stats.buffers_freed++;
    pthread_mutex_unlock(&b->lock);
    free(buf);
}

static void *
rmapi_buffer_cpu_ptr(nvd_backend_t *base, nvd_buffer_t *buf)
{
    (void)base;
    if (!buf || buf->storage_mode == NVD_STORAGE_PRIVATE)
        return NULL;
    return buf->mem.cpu_ptr;
}

static uint64_t
rmapi_buffer_gpu_va(nvd_backend_t *base, nvd_buffer_t *buf)
{
    (void)base;
    return buf ? buf->mem.gpu_va : 0;
}

static uint64_t
rmapi_buffer_length(nvd_backend_t *base, nvd_buffer_t *buf)
{
    (void)base;
    return buf ? buf->length : 0;
}

static void
rmapi_buffer_did_modify(nvd_backend_t *base,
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
rmapi_texture_alloc(nvd_backend_t *base, const nvd_texture_desc_t *desc)
{
    if (!desc || desc->width == 0 || desc->height == 0 || desc->depth == 0)
        return NULL;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    nvd_texture_t *tex = calloc(1, sizeof(*tex));
    if (!tex)
        return NULL;

    tex->desc = *desc;
    tex->host_shadow_size = nvd_shadow_size(desc);
    if (tex->host_shadow_size) tex->host_shadow = calloc(1, tex->host_shadow_size);
    if (!tex->host_shadow) {
        free(tex);
        return NULL;
    }

    (void)nvd_nil_compute_layout(&tex->desc, false, &tex->layout);
    uint64_t vram_bytes = tex->layout.valid ? tex->layout.size_B : (uint64_t)tex->host_shadow_size;

    pthread_mutex_lock(&b->lock);
    bool ok = rmapi_gpu_alloc(b, vram_bytes, false /* VRAM */, !b->live_mode, &tex->mem);
    if (ok)
        b->stats.textures_allocated++;
    pthread_mutex_unlock(&b->lock);

    if (!ok) {
        free(tex->host_shadow);
        free(tex);
        return NULL;
    }
    return tex;
}

static void
rmapi_texture_free(nvd_backend_t *base, nvd_texture_t *tex)
{
    if (!tex)
        return;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    rmapi_gpu_free(b, &tex->mem);
    b->stats.textures_freed++;
    pthread_mutex_unlock(&b->lock);
    free(tex->host_shadow);
    free(tex);
}

static bool
rmapi_texture_get_layout(nvd_backend_t *base,
                         nvd_texture_t *tex,
                         nvd_nil_layout_t *out_layout)
{
    (void)base;
    if (!tex || !out_layout || !tex->layout.valid)
        return false;
    *out_layout = tex->layout;
    return true;
}

static int
rmapi_texture_upload(nvd_backend_t *base,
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
    if (!tex) return -1;
    return nvd_shadow_transfer(&tex->desc, tex->host_shadow, tex->host_shadow_size, mip_level, slice,
        x, y, z, w, h, d, (void *)src_bytes, bytes_per_row, bytes_per_image, true);
}

static int
rmapi_texture_download(nvd_backend_t *base,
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
    if (!tex) return -1;
    return nvd_shadow_transfer(&tex->desc, tex->host_shadow, tex->host_shadow_size, mip_level, slice,
        x, y, z, w, h, d, dst_bytes, bytes_per_row, bytes_per_image, false);
}

_Static_assert(NVD_MAX_TEXTURE_BINDINGS == NVD_AIR_TEXTURE_SLOTS &&
               NVD_MAX_SAMPLER_BINDINGS == NVD_AIR_SAMPLER_SLOTS, "Metal and AIR slot counts differ");

// AIR metadata.rs records the independent argument locations in buffer_index
// for all resource kinds. A texture fetch needs no explicit sampler, and
// texture(0) can be sampled with any sampler. Never expose an imported
// read-only IOSurface to a shader that declares a writable image.
static bool
reflect_samples(const nvd_shader_compile_req_t *req, nvd_shader_t *shader)
{
    nvd_air_module_t *module = nvd_air_parse(req->ir_bytes, req->ir_size, NULL, 0);
    if (!module) return false;
    int entry = nvd_air_find_kernel(module, req->entry_name);
    if (entry < 0 && nvd_air_kernel_count(module) == 1)
        entry = 0;
    bool ok = entry >= 0;
    uint32_t count = ok ? nvd_air_kernel_arg_count(module, entry) : 0;
    for (uint32_t i = 0; ok && i < count; i++) {
        nvd_air_arg_info_t arg;
        ok = nvd_air_kernel_arg_info(module, entry, i, &arg);
        if (!ok) break;
        if (arg.kind == NVD_AIR_ARG_TEXTURE) {
            ok = req->stage != 1 && arg.buffer_index < NVD_MAX_TEXTURE_BINDINGS;
            // MPS precompiles kernels with image outputs during initialization.
            // Preserve successful compilation, but reject execution before
            // descriptor encoding until writable image bindings are supported.
            if (arg.access == NVD_AIR_ACCESS_WRITE || arg.access == NVD_AIR_ACCESS_READ_WRITE)
                shader->writes_texture = true;
            if (ok) shader->required_textures |= 1U << arg.buffer_index;
        } else if (arg.kind == NVD_AIR_ARG_SAMPLER) {
            ok = req->stage != 1 && arg.buffer_index < NVD_MAX_SAMPLER_BINDINGS;
            if (ok) shader->required_samplers |= 1U << arg.buffer_index;
        }
    }
    nvd_air_free(module);
    return ok;
}

/* Allocate or grow per-backend Turing Shader Local Memory (SLM) backing VRAM.
 * Sizing and alignment match Mesa NVK nvk_slm_area_ensure (nvk_device.c:60-126).
 * Caller holds b->lock. */
static bool
rmapi_ensure_slm(nvd_rmapi_backend_t *b,
                 uint32_t slm_bytes_per_lane,
                 uint32_t crs_bytes_per_warp)
{
    if (slm_bytes_per_lane == 0 && crs_bytes_per_warp == 0)
        return true;
    if (slm_bytes_per_lane >= (1U << 24) || crs_bytes_per_warp > (1U << 20))
        return false;

    uint64_t lane_aligned = align_up_u64(slm_bytes_per_lane, 16ULL);
    uint64_t crs_aligned = align_up_u64(crs_bytes_per_warp, 0x200ULL);
    uint64_t bytes_per_warp = align_up_u64(lane_aligned * 32ULL + crs_aligned, 0x200ULL);
    uint64_t bytes_per_mp = bytes_per_warp * NVD_TU106_MAX_WARPS_PER_MP;
    uint64_t bytes_per_tpc = align_up_u64(bytes_per_mp * NVD_TU106_MP_PER_TPC, 0x8000ULL);

    if (b->slm_mem.gpu_va != 0 && bytes_per_tpc <= b->slm_bytes_per_tpc)
        return true;

    uint64_t total_size = align_up_u64(bytes_per_tpc * NVD_TU106_MAX_TPC_COUNT, 0x20000ULL);
    nvd_rmapi_gpu_alloc_t new_mem;
    if (!rmapi_gpu_alloc(b, total_size, false /* VRAM */, false /* GPU-only */, &new_mem))
        return false;

    rmapi_gpu_free(b, &b->slm_mem);
    b->slm_mem = new_mem;
    b->slm_bytes_per_warp = bytes_per_warp;
    b->slm_bytes_per_tpc = bytes_per_tpc;
    return true;
}

static nvd_shader_t *
rmapi_shader_compile(nvd_backend_t *base,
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
    if (req->stage > 2 || (req->stage && req->ir_kind != NVD_SHADER_IR_AIR && !req->precompiled)) {
        if (err_buf && err_buf_size) snprintf(err_buf, err_buf_size, "graphics requires a valid vertex/fragment AIR stage");
        return NULL;
    }

    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    bool from_archive = (req->precompiled != NULL);
    uint32_t magic = 0;
    if (req->ir_bytes && req->ir_size >= sizeof(uint32_t))
        memcpy(&magic, req->ir_bytes, sizeof(uint32_t));
    if (b->live_mode && !from_archive && req->ir_kind != NVD_SHADER_IR_AIR) {
        if (err_buf && err_buf_size)
            snprintf(err_buf, err_buf_size, "live compute requires compiled AIR; placeholder shader IR is unsupported");
        return NULL;
    }

    nvd_shader_t *shader = calloc(1, sizeof(*shader));
    if (!shader) {
        if (err_buf && err_buf_size)
            snprintf(err_buf, err_buf_size, "out of memory allocating RMAPI shader");
        return NULL;
    }

    snprintf(shader->entry_name, sizeof(shader->entry_name), "%s", req->entry_name);
    shader->ir_kind = req->ir_kind;
    shader->info.max_total_threads_per_threadgroup = 1024;
    shader->info.thread_execution_width = 32;
    shader->info.sm_version = 75;
    shader->info.stage = req->stage;

    if (from_archive) {
        const nvd_shader_precompiled_t *pc = req->precompiled;
        if (!pc->sass_bytes || pc->sass_size == 0 || (pc->sass_size % 16) != 0 ||
            (req->stage && !pc->has_graphics_header)) {
            if (err_buf && err_buf_size)
                snprintf(err_buf, err_buf_size, "invalid precompiled binary archive shader payload");
            free(shader);
            return NULL;
        }
        shader->sass_code = malloc(pc->sass_size);
        if (!shader->sass_code) {
            if (err_buf && err_buf_size)
                snprintf(err_buf, err_buf_size, "out of memory copying cached SASS");
            free(shader);
            return NULL;
        }
        memcpy(shader->sass_code, pc->sass_bytes, pc->sass_size);
        shader->sass_size = pc->sass_size;
        shader->info = pc->info;
        shader->info.stage = req->stage;
        if (!shader->info.max_total_threads_per_threadgroup)
            shader->info.max_total_threads_per_threadgroup = 1024;
        if (!shader->info.thread_execution_width)
            shader->info.thread_execution_width = 32;
        if (!shader->info.sm_version)
            shader->info.sm_version = 75;
        shader->info.sass_size = (uint32_t)pc->sass_size;
        if (pc->has_graphics_header)
            memcpy(shader->graphics_header, pc->graphics_header, sizeof(shader->graphics_header));
        shader->required_textures = pc->required_textures;
        shader->required_samplers = pc->required_samplers;
        shader->writes_texture = pc->writes_texture;
    } else if (req->ir_kind == NVD_SHADER_IR_AIR) {
        if (!req->ir_bytes || req->ir_size < sizeof(uint32_t) ||
            (magic != NVD_MAGIC_LLVM_BC && magic != NVD_MAGIC_LLVM_WRAPPER)) {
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
        uint32_t scratch_bytes = 0;

        bool compiled = false;
        if (req->stage) {
            nvd_air_graphics_result_t graphics = {0};
            if (req->stage == 1) {
                uint32_t attributes[2];
                compiled = nvd_air_compile_vertex_sm75(req->ir_bytes, req->ir_size, req->entry_name,
                    &graphics, attributes, err_buf, err_buf_size);
                shader->info.vertex_attributes = attributes[0];
                shader->info.float_attributes = attributes[1];
            } else {
                compiled = nvd_air_compile_graphics_sm75(req->ir_bytes, req->ir_size, req->entry_name,
                    req->stage, &graphics, err_buf, err_buf_size);
            }
            comp = graphics.code;
            memcpy(shader->graphics_header, graphics.header, sizeof(graphics.header));
        } else {
            nvd_air_threadgroup_memory_t tg = {
                .lengths = req->threadgroup_mem_lengths,
                .count = req->threadgroup_mem_count,
            };
            const nvd_air_threadgroup_memory_t *tg_ptr =
                (req->threadgroup_mem_lengths && req->threadgroup_mem_count > 0) ? &tg : NULL;

            nvd_air_function_constant_t *root_fcs = NULL;
            nvd_air_linked_function_t *linked_arr = NULL;
            nvd_air_function_constant_t **linked_fcs = NULL;
            bool alloc_ok = true;

            if (req->function_constant_count > 0 && req->function_constants) {
                root_fcs = calloc(req->function_constant_count, sizeof(*root_fcs));
                if (!root_fcs) {
                    alloc_ok = false;
                } else {
                    for (size_t i = 0; i < req->function_constant_count; i++) {
                        root_fcs[i].index = req->function_constants[i].index;
                        root_fcs[i].data = req->function_constants[i].data;
                        root_fcs[i].byte_size = req->function_constants[i].byte_size;
                    }
                }
            }
            if (alloc_ok && req->linked_function_count > 0 && req->linked_functions) {
                linked_arr = calloc(req->linked_function_count, sizeof(*linked_arr));
                linked_fcs = calloc(req->linked_function_count, sizeof(*linked_fcs));
                if (!linked_arr || !linked_fcs) {
                    alloc_ok = false;
                } else {
                    for (size_t i = 0; i < req->linked_function_count; i++) {
                        const nvd_shader_linked_function_t *src = &req->linked_functions[i];
                        linked_arr[i].name = src->name;
                        linked_arr[i].symbol = src->symbol;
                        linked_arr[i].bitcode = src->bitcode;
                        linked_arr[i].bitcode_len = src->bitcode_len;
                        if (src->function_constant_count > 0 && src->function_constants) {
                            linked_fcs[i] = calloc(src->function_constant_count, sizeof(*linked_fcs[i]));
                            if (!linked_fcs[i]) {
                                alloc_ok = false;
                                break;
                            }
                            for (size_t j = 0; j < src->function_constant_count; j++) {
                                linked_fcs[i][j].index = src->function_constants[j].index;
                                linked_fcs[i][j].data = src->function_constants[j].data;
                                linked_fcs[i][j].byte_size = src->function_constants[j].byte_size;
                            }
                            linked_arr[i].function_constants = linked_fcs[i];
                            linked_arr[i].function_constant_count = src->function_constant_count;
                        }
                    }
                }
            }

            if (!alloc_ok) {
                if (err_buf && err_buf_size)
                    snprintf(err_buf, err_buf_size, "out of memory preparing shader specialization");
            } else {
                nvd_air_specialize_opts_t spec = {
                    .function_constants = root_fcs,
                    .function_constant_count = root_fcs ? req->function_constant_count : 0,
                    .linked_functions = linked_arr,
                    .linked_function_count = linked_arr ? req->linked_function_count : 0,
                };
                const nvd_air_specialize_opts_t *spec_ptr =
                    (spec.function_constant_count || spec.linked_function_count) ? &spec : NULL;
                compiled = nvd_air_compile_compute_sm75_specialized(
                    (const uint8_t *)req->ir_bytes,
                    req->ir_size,
                    req->entry_name,
                    &opts,
                    tg_ptr,
                    spec_ptr,
                    &comp,
                    &scratch_bytes,
                    err_buf,
                    err_buf_size);
            }

            if (linked_fcs) {
                for (size_t i = 0; i < req->linked_function_count; i++)
                    free(linked_fcs[i]);
                free(linked_fcs);
            }
            free(linked_arr);
            free(root_fcs);
        }
        if (!compiled) {
            free(shader);
            return NULL;
        }

        if (!reflect_samples(req, shader)) {
            if (err_buf && err_buf_size)
                snprintf(err_buf, err_buf_size, "Unsupported texture or sampler arguments in %s", req->entry_name);
            nvd_air_compile_result_free(&comp);
            free(shader);
            return NULL;
        }
        shader->sass_code = comp.sass_code;
        shader->sass_size = comp.sass_size;
        comp.sass_code = NULL;

        shader->info.sm_version = comp.sm_version;
        shader->info.sass_size = comp.sass_size;
        shader->info.num_instrs = comp.num_instrs;
        shader->info.num_gprs = comp.num_gprs;
        shader->info.num_barriers = comp.num_barriers;
        shader->info.static_threadgroup_memory_length = comp.smem_bytes;
        shader->info.scratch_bytes = scratch_bytes;
        shader->info.buffer_binding_mask = comp.buffer_binding_mask;
        shader->info.workgroup_size[0] = comp.workgroup_size[0];
        shader->info.workgroup_size[1] = comp.workgroup_size[1];
        shader->info.workgroup_size[2] = comp.workgroup_size[2];

        nvd_air_compile_result_free(&comp);
    } else {
        /* Stub / non-AIR placeholder: minimal 16-byte zeroed code slot. */
        shader->sass_size = 16;
        shader->sass_code = calloc(1, shader->sass_size);
        shader->info.sass_size = (uint32_t)shader->sass_size;
        shader->info.num_gprs = 8;
        shader->info.num_instrs = 1;
    }

    /* Upload compiled SM 75 SASS to a 256-byte-aligned GPU VA via librmapi. */
    pthread_mutex_lock(&b->lock);
    size_t header_bytes = req->stage ? sizeof(shader->graphics_header) : 0;
    bool uploaded = rmapi_gpu_alloc(b, header_bytes + shader->sass_size, false /* VRAM */, true /* CPU map */,
                                    &shader->code_mem);
    if (uploaded) {
        if (shader->sass_code && shader->sass_size > 0 && shader->code_mem.cpu_ptr) {
            if (header_bytes) memcpy(shader->code_mem.cpu_ptr, shader->graphics_header, header_bytes);
            memcpy((uint8_t *)shader->code_mem.cpu_ptr + header_bytes, shader->sass_code, shader->sass_size);
        }
        if (!from_archive)
            b->stats.shaders_compiled++;
    }
    pthread_mutex_unlock(&b->lock);

    if (!uploaded) {
        if (err_buf && err_buf_size)
            snprintf(err_buf, err_buf_size, "failed to allocate GPU memory for SM 75 SASS");
        free(shader->sass_code);
        free(shader);
        return NULL;
    }

    if (out_info)
        *out_info = shader->info;
    return shader;
}

static const void *
rmapi_shader_sass_bytes(nvd_backend_t *base, nvd_shader_t *shader, size_t *out_size)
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

static bool
rmapi_shader_get_precompiled(nvd_backend_t *base,
                             nvd_shader_t *shader,
                             nvd_shader_precompiled_t *out)
{
    (void)base;
    if (!shader || !out || !shader->sass_code || shader->sass_size == 0)
        return false;
    memset(out, 0, sizeof(*out));
    out->sass_bytes = shader->sass_code;
    out->sass_size = shader->sass_size;
    out->info = shader->info;
    memcpy(out->graphics_header, shader->graphics_header, sizeof(out->graphics_header));
    out->required_textures = shader->required_textures;
    out->required_samplers = shader->required_samplers;
    out->writes_texture = shader->writes_texture;
    out->has_graphics_header = (shader->info.stage != 0);
    return true;
}

static void
rmapi_shader_destroy(nvd_backend_t *base, nvd_shader_t *shader)
{
    if (!shader)
        return;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    rmapi_gpu_free(b, &shader->code_mem);
    pthread_mutex_unlock(&b->lock);
    free(shader->sass_code);
    free(shader);
}

static nvd_queue_t *
rmapi_queue_create(nvd_backend_t *base, uint32_t max_cmd_buffers)
{
    g_backend_error[0] = '\0';
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    nvd_queue_t *q = calloc(1, sizeof(*q));
    if (!q)
        return NULL;
    q->max_cmd_buffers = max_cmd_buffers ? max_cmd_buffers : 64U;

    pthread_mutex_lock(&b->lock);

    /* Allocate 1 MiB sysmem ring for GPFIFO + semaphores + pushbuf + QMD + CB0. */
    if (!rmapi_gpu_alloc(b, NVD_Q_RING_TOTAL_BYTES, true /* sysmem */, true /* CPU map */,
                         &q->ring)) {
        snprintf(g_backend_error, sizeof(g_backend_error), "allocate/map queue sysmem ring failed");
        pthread_mutex_unlock(&b->lock);
        free(q);
        return NULL;
    }

    memset((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_ZERO_PAGE, 0, 4096);

    /* USERD must be video memory on TU106.  Its first 512 bytes contain the
     * C46F control area and are mapped through the verified BAR1 aperture. */
    if (!rmapi_gpu_alloc(b, 0x1000, false /* VRAM */, true /* CPU map */, &q->userd)) {
        snprintf(g_backend_error, sizeof(g_backend_error), "allocate/map queue VRAM USERD failed");
        goto fail;
    }

    /* 1. Channel Group (TSG): KEPLER_CHANNEL_GROUP_A (0xA06C). */
    nvd_nv_channel_group_alloc_params_t tsg_p;
    memset(&tsg_p, 0, sizeof(tsg_p));
    tsg_p.h_va_space = b->h_vaspace;
    tsg_p.engine_type = 1; /* NV2080_ENGINE_TYPE_GR0, core/rmapi/channel.rs. */
    nvd_rm_alloc_t req;
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = b->h_device;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_KEPLER_CHANNEL_GRP_A;
    req.params_size = (uint32_t)sizeof(tsg_p);
    if (!alloc_checked(b, &req, &tsg_p, "allocate/promote TSG method buffers (0xa06c)"))
        goto fail;
    q->h_tsg = req.h_new;

    /* 2. Turing GPFIFO Channel (0xC46F) under TSG. */
    nvd_nv_channel_alloc_params_t ch_p;
    memset(&ch_p, 0, sizeof(ch_p));
    ch_p.h_object_buffer = q->ring.h_mem;
    ch_p.gp_fifo_offset = q->ring.gpu_va + NVD_Q_OFF_GPFIFO;
    ch_p.gp_fifo_entries = NVD_Q_GPFIFO_ENTRIES;
    /* core/rmapi/channel.rs::channel_alloc: hVASpace must be zero under a
     * TSG; the channel inherits the VASpace set in tsg_p above. */
    ch_p.h_va_space = 0;
    ch_p.engine_type = 1;
    ch_p.h_userd_memory[0] = q->userd.h_mem;
    ch_p.userd_offset[0] = 0;
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = q->h_tsg;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_TURING_GPFIFO_A;
    req.params_size = (uint32_t)sizeof(ch_p);
    if (!alloc_checked(b, &req, &ch_p, "allocate Turing channel (0xc46f)"))
        goto fail;
    q->h_channel = req.h_new;
    q->cid = ch_p.cid;

    /* 3. Turing Compute A (0xC5C0) engine object on channel. */
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = q->h_channel;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_TURING_COMPUTE_A;
    if (!alloc_checked(b, &req, NULL, "initialize golden/promote GR compute context (0xc5c0)"))
        goto fail;
    q->h_compute = req.h_new;

    /* 4. Turing DMA Copy A (0xC5B5) engine object on channel. */
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = q->h_channel;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_TURING_DMA_COPY_A;
    if (!alloc_checked(b, &req, NULL, "allocate copy engine (0xc5b5)"))
        goto fail;
    q->h_copy = req.h_new;
    /* 5. Both transports exercise the same schedule/token handshake. Sources:
     * core/nv-core/src/rmapi/channel.rs::{schedule,work_submit_token}. */
    {
        nvd_ctrl_gpfifo_schedule_t sched = { .b_enable = 1, .b_skip_submit = 0, .b_skip_enable = 0 };
        nvd_rm_control_t ctrl;
        memset(&ctrl, 0, sizeof(ctrl));
        ctrl.h_client = b->h_client;
        ctrl.h_object = q->h_tsg;
        ctrl.cmd = NVD_RM_CMD_TSG_GPFIFO_SCHEDULE;
        ctrl.params_size = (uint32_t)sizeof(sched);
        b->stats.schedule_controls++;
        uint32_t status = nvd_rm_control(b->rm, &ctrl, &sched);
        if (status != NVD_RM_OK) {
            creation_error("schedule TSG", status);
            goto fail;
        }

        nvd_ctrl_work_submit_token_t tok = { .work_submit_token = 0 };
        memset(&ctrl, 0, sizeof(ctrl));
        ctrl.h_client = b->h_client;
        ctrl.h_object = q->h_channel;
        ctrl.cmd = NVD_RM_CMD_GPFIFO_GET_SUBMIT_TOKEN;
        ctrl.params_size = (uint32_t)sizeof(tok);
        b->stats.token_controls++;
        status = nvd_rm_control(b->rm, &ctrl, &tok);
        if (status != NVD_RM_OK) {
            creation_error("query work submit token", status);
            goto fail;
        }
        q->work_submit_token = tok.work_submit_token;
    }

    /* Emit initial subchannel binding pushbuffer into init slot & GP entry 0. */
    uint32_t *init_pb_cpu = (uint32_t *)((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_INIT_PB);
    nvd_pushbuf_t pb;
    nvd_pushbuf_init(&pb, init_pb_cpu, 1024U);
    if (!nvd_pushbuf_emit_init_subchannels(&pb,
                                           NVD_SHADER_SHARED_WINDOW_VA,
                                           NVD_SHADER_LOCAL_WINDOW_VA))
        goto fail;

    uint64_t init_gp = nvd_gpfifo_entry_encode(q->ring.gpu_va + NVD_Q_OFF_INIT_PB,
                                               (uint32_t)pb.count, false);
    uint64_t *gp_ring = (uint64_t *)((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_GPFIFO);
    gp_ring[q->gp_put] = init_gp;
    q->gp_put = (q->gp_put + 1U) % NVD_Q_GPFIFO_ENTRIES;

    volatile uint32_t *userd_gpput =
        (volatile uint32_t *)((uint8_t *)q->userd.cpu_ptr + NVD_USERD_OFFSET_GPPUT);
    volatile uint32_t *userd_gpget =
        (volatile uint32_t *)((uint8_t *)q->userd.cpu_ptr + NVD_USERD_OFFSET_GPGET);
    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    *userd_gpput = q->gp_put;
    ring_doorbell(b, q);
    if (!b->live_mode) {
        *userd_gpget = q->gp_put;
    }

    /* Init only sets channel objects/windows; wait until its methods have been
     * consumed before returning the queue. USERD layout: Mesa clc46f.h. */
    const uint64_t init_start = monotonic_ns();
    while (__atomic_load_n(userd_gpget, __ATOMIC_ACQUIRE) != q->gp_put) {
        if (monotonic_ns() - init_start >= 2000000000ULL) {
            creation_error("queue init USERD GP_GET timeout", 0x65);
            goto fail;
        }
        usleep(10);
    }

    q->id = ++b->next_queue_id;
    b->stats.queues_created++;
    pthread_mutex_unlock(&b->lock);
    return q;

fail:
    if (q->h_tsg) {
        nvd_rm_free_t fr = { b->h_client, b->h_device, q->h_tsg, 0 };
        if (nvd_rm_free(b->rm, &fr) != NVD_RM_OK)
            b->quarantined = true;
    }
    rmapi_gpu_free(b, &q->userd);
    rmapi_gpu_free(b, &q->ring);
    pthread_mutex_unlock(&b->lock);
    free(q);
    return NULL;
}

static void
rmapi_queue_destroy(nvd_backend_t *base, nvd_queue_t *q)
{
    if (!q)
        return;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    if (q->h_tsg) {
        nvd_rm_free_t fr = { b->h_client, b->h_device, q->h_tsg, 0 };
        if (!b->quarantined && nvd_rm_free(b->rm, &fr) != NVD_RM_OK)
            b->quarantined = true;
    }
    rmapi_gpu_free(b, &q->userd);
    rmapi_gpu_free(b, &q->ring);
    pthread_mutex_unlock(&b->lock);
    free(q);
}

static uint32_t
div_ceil_u32(uint32_t num, uint32_t den)
{
    if (den == 0)
        return 1U;
    uint32_t q = num / den + (num % den != 0);
    return q ? q : 1U;
}

static bool
validate_samples(nvd_backend_t *base, const nvd_sample_bindings_t *samples,
                 const nvd_shader_t *shader, const nvd_cmd_clear_color_t *target,
                 size_t *pairs)
{
    if (shader->writes_texture || (samples->texture_mask >> NVD_MAX_TEXTURE_BINDINGS) ||
        (samples->sampler_mask >> NVD_MAX_SAMPLER_BINDINGS))
        return false;
    if ((samples->texture_mask & shader->required_textures) != shader->required_textures ||
        (samples->sampler_mask & shader->required_samplers) != shader->required_samplers)
        return false;
    if (!(samples->texture_mask | samples->sampler_mask)) return true;
    if (++*pairs > NVD_Q_POOL_PAIRS) return false;
    for (uint32_t mask = samples->texture_mask; mask; mask &= mask - 1) {
        const nvd_texture_binding_t *t = &samples->textures[__builtin_ctz(mask)];
        uint64_t span = (uint64_t)t->row_pitch * t->height;
        if (!t->buffer || t->buffer->owner != base || !t->width || !t->height ||
            t->width > 16384 || t->height > 16384 || !nvd_linear_texel_bytes(t->pixel_format) ||
            t->row_pitch < t->width * nvd_linear_texel_bytes(t->pixel_format) ||
            t->row_pitch >= (1U << 22) || (t->row_pitch & 31) ||
            t->offset > t->buffer->length || span > t->buffer->length - t->offset)
            return false;
        uint64_t src = t->buffer->mem.gpu_va + t->offset;
        if (!src || (src & 31) || src >= (1ULL << 40) || span > (1ULL << 40) - src)
            return false;
        if (target) {
            // Compare GPU ranges so overlapping heap views are caught too.
            uint64_t dst = target->buffer->mem.gpu_va + target->offset;
            if (src < dst + (uint64_t)target->row_pitch * target->height && dst < src + span)
                return false;
        }
    }
    return true;
}

static bool
encode_sample_pools(nvd_queue_t *q, const nvd_sample_bindings_t *samples,
                    unsigned *next_pair, nvd_sample_pools_t *pools)
{
    if (!(samples->texture_mask | samples->sampler_mask)) return true;
    if (*next_pair >= NVD_Q_POOL_PAIRS) return false;
    uint64_t offset = NVD_Q_OFF_SAMPLE_POOLS + (*next_pair)++ * 2 * NVD_Q_POOL_BYTES;
    uint32_t *tic = (uint32_t *)((uint8_t *)q->ring.cpu_ptr + offset);
    uint32_t *tsc = (uint32_t *)((uint8_t *)tic + NVD_Q_POOL_BYTES);
    memset(tic, 0, 2 * NVD_Q_POOL_BYTES);
    pools->tic = q->ring.gpu_va + offset;
    pools->tsc = pools->tic + NVD_Q_POOL_BYTES;
    // Use nvd_air_compiler.h's independent slot + 1 mapping without compacting holes.
    // Walk in ascending order so each final index is the inclusive pool limit.
    for (uint32_t mask = samples->texture_mask; mask; mask &= mask - 1) {
        unsigned slot = __builtin_ctz(mask);
        const nvd_texture_binding_t *t = &samples->textures[slot];
        pools->tic_max = NVD_AIR_SAMPLE_POOL_INDEX + slot;
        if (!nvd_nil_linear_view_descriptor(t->buffer->mem.gpu_va + t->offset,
                t->width, t->height, t->row_pitch, t->pixel_format, t->swizzle,
                tic + NVD_DESCRIPTOR_WORDS * pools->tic_max))
            return false;
    }
    for (uint32_t mask = samples->sampler_mask; mask; mask &= mask - 1) {
        unsigned slot = __builtin_ctz(mask);
        pools->tsc_max = NVD_AIR_SAMPLE_POOL_INDEX + slot;
        if (!nvd_encode_sampler(&samples->samplers[slot], tsc + NVD_DESCRIPTOR_WORDS * pools->tsc_max))
            return false;
    }
    return true;
}

static bool
fetch_range(const nvd_buffer_binding_t *binding, nvd_fetch_range_t *range)
{
    const nvd_buffer_t *buffer = binding->buffer;
    if (!binding->bound || !buffer || buffer->imported_source || binding->offset >= buffer->length)
        return false;
    range->address = buffer->mem.gpu_va + binding->offset;
    range->size = buffer->length - binding->offset;
    return buffer->mem.gpu_va && range->address >= buffer->mem.gpu_va &&
           range->address < (1ULL << 40) && range->size <= (1ULL << 40) - range->address;
}

static bool
resolve_vertex_fetch(const nvd_cmd_draw_triangles_t *d, nvd_vertex_fetch_t *fetch)
{
    const nvd_draw_params_t *p = &d->params;
    fetch->layout = &d->layout;
    if (!p->instances || p->base_instance > UINT32_MAX - (p->instances - 1) ||
        d->layout.attribute_mask != d->vertex->info.vertex_attributes ||
        d->indices.bound != (p->index_bytes != 0)) return false;
    if (p->index_bytes) {
        if ((p->index_bytes != 2 && p->index_bytes != 4) || p->first ||
            !fetch_range(&d->indices, &fetch->indices) || fetch->indices.address % p->index_bytes ||
            p->count > fetch->indices.size / p->index_bytes) return false;
    }
    for (unsigned i = 0; i < NVD_MAX_BUFFER_BINDINGS; i++) {
        if (!(d->layout.stream_mask & (1u << i))) continue;
        const nvd_vertex_stream_t *s = &d->layout.streams[i];
        if (!s->divisor || !fetch_range(&d->vertex_buffers[i], &fetch->streams[i])) return false;
        // Indices may be written by an earlier GPU command. Bound these
        // fetches with C597 stream size and substitute, without CPU readback.
        uint64_t last = s->per_instance ? p->base_instance + (p->instances - 1) / s->divisor :
                        p->index_bytes ? 0 : p->first + p->count - 1;
        if (last * s->stride + s->extent > fetch->streams[i].size) return false;
    }
    return true;
}

static int
rmapi_submit(nvd_backend_t *base,
             nvd_queue_t *q,
             const nvd_cmd_t *cmds,
             size_t cmd_count)
{
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    if (!b || !q || !q->ring.cpu_ptr)
        return -1;

    g_backend_error[0] = '\0';
    pthread_mutex_lock(&b->lock);

    if (q->failed || b->quarantined) {
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_QUEUE_FAILED;
    }
    if ((!cmds && cmd_count) || q->next_fence == UINT64_MAX) {
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_INVALID_COMMAND;
    }

    // Validate the entire batch before touching ring state or mock buffers.
    size_t dispatches = 0;
    size_t draws = 0, pairs = 0, clears = 0;
    uint32_t max_scratch_bytes = 0;
    if (max_scratch_bytes > 0 && !rmapi_ensure_slm(b, max_scratch_bytes, 0)) {
        snprintf(g_backend_error, sizeof(g_backend_error),
                 "failed to allocate Turing SLM scratch buffer (%u B/thread)", max_scratch_bytes);
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_INVALID_COMMAND;
    }

    for (size_t i = 0; i < cmd_count; i++) {
        const nvd_cmd_t *cmd = &cmds[i];
        bool valid = true;
        switch (cmd->type) {
        case NVD_CMD_BLIT_COPY_BUFFER: {
            const nvd_cmd_blit_copy_buffer_t *c = &cmd->u.blit_copy;
            valid = c->src && c->dst && !c->dst->imported_source && !c->src->imported_source && c->src_offset <= c->src->length &&
                c->dst_offset <= c->dst->length && c->size <= c->src->length - c->src_offset &&
                c->size <= c->dst->length - c->dst_offset;
            break;
        }
        case NVD_CMD_BLIT_FILL_BUFFER: {
            const nvd_cmd_blit_fill_buffer_t *f = &cmd->u.blit_fill;
            valid = f->dst && !f->dst->imported_source && f->offset <= f->dst->length && f->size <= f->dst->length - f->offset;
            break;
        }
        case NVD_CMD_COMPUTE_DISPATCH: {
            const nvd_cmd_compute_dispatch_t *d = &cmd->u.compute;
            valid = d->shader && d->shader->code_mem.gpu_va && ++dispatches <= NVD_RMAPI_MAX_DISPATCHES &&
                validate_samples(base, &d->samples, d->shader, NULL, &pairs);
            uint64_t threads = 1, smem = d->shader ? d->shader->info.static_threadgroup_memory_length : 0;
            uint32_t mask = 0;
            for (unsigned axis = 0; axis < 3; axis++) {
                uint32_t block = d->threadgroup_size[axis];
                if (!block || block > 1024 || !d->grid_size[axis])
                    valid = false;
                // Partial threadgroups need edge-thread masking that this QMD
                // path does not yet implement. Never round up into buffer overruns.
                if (d->dispatch_threads && block && d->grid_size[axis] % block != 0)
                    valid = false;
                threads *= block;
            }
            valid = valid && threads <= 1024;
            for (unsigned slot = 0; slot < NVD_MAX_BUFFER_BINDINGS; slot++) {
                if (d->buffers[slot].bound) {
                    nvd_buffer_t *buf = d->buffers[slot].buffer;
                    valid = valid && buf && !buf->imported_source && d->buffers[slot].offset < buf->length;
                    mask |= 1U << slot;
                }
            }
            for (unsigned slot = 0; slot < NVD_MAX_THREADGROUP_MEM_BINDINGS; slot++)
                smem += d->threadgroup_mem_lengths[slot];
            valid = valid && smem <= NVD_TURING_MAX_SMEM_BYTES &&
                (mask & d->shader->info.buffer_binding_mask) == d->shader->info.buffer_binding_mask;
            if (valid && d->shader->info.scratch_bytes > max_scratch_bytes)
                max_scratch_bytes = d->shader->info.scratch_bytes;
            break;
        }
        case NVD_CMD_CLEAR_COLOR: {
            clears++;
            const nvd_cmd_clear_color_t *c = &cmd->u.clear_color;
            uint64_t span = (uint64_t)c->row_pitch * c->height;
            valid = c->buffer && !c->buffer->imported_source && c->width && c->height && c->width <= 16384 && c->height <= 16384 &&
                nvd_nil_color_target(c->pixel_format) &&
                c->row_pitch >= c->width * nvd_linear_texel_bytes(c->pixel_format) &&
                c->row_pitch < (1U << 28) && !(c->row_pitch & 127) &&
                c->offset <= c->buffer->length && span <= c->buffer->length - c->offset &&
                !((c->buffer->mem.gpu_va + c->offset) & 127);
            for (unsigned i = 0; i < 4; i++) valid = valid && isfinite(c->color[i]);
            break;
        }
        case NVD_CMD_DRAW_TRIANGLES: {
            const nvd_cmd_draw_triangles_t *d = &cmd->u.draw;
            const nvd_cmd_clear_color_t *c = &d->target;
            uint64_t span = (uint64_t)c->row_pitch * c->height;
            valid = ++draws <= NVD_Q_POOL_PAIRS && d->vertex && d->fragment && d->vertex->info.stage == 1 && d->fragment->info.stage == 2 &&
                d->params.count >= 3 && (d->triangle_strip || d->params.count % 3 == 0) &&
                d->params.first <= UINT32_MAX - d->params.count &&
                resolve_vertex_fetch(d, &(nvd_vertex_fetch_t){0}) &&
                c->buffer && !c->buffer->imported_source && c->width && c->height && c->width <= 16384 && c->height <= 16384 &&
                nvd_nil_color_target(c->pixel_format) &&
                c->row_pitch >= c->width * nvd_linear_texel_bytes(c->pixel_format) &&
                c->row_pitch < (1U << 28) && !(c->row_pitch & 127) &&
                c->offset <= c->buffer->length && span <= c->buffer->length - c->offset &&
                !((c->buffer->mem.gpu_va + c->offset) & 127);
            valid = valid && d->state.scissor_count <= NVD_MAX_VIEWPORTS;
            for (unsigned j = 0; valid && j < d->state.scissor_count; j++) {
                const nvd_scissor_rect_t *r = &d->state.scissors[j];
                valid = r->x <= c->width && r->y <= c->height &&
                    r->width <= c->width - r->x && r->height <= c->height - r->y;
            }
            valid = valid && validate_samples(base, &d->samples, d->fragment, c, &pairs);
            for (unsigned stage = 0; stage < 2; stage++) {
                const nvd_buffer_binding_t *bindings = stage ? d->fragment_buffers : d->vertex_buffers;
                uint32_t mask = 0;
                for (unsigned slot = 0; slot < NVD_MAX_BUFFER_BINDINGS; slot++) {
                    if (bindings[slot].bound) {
                        mask |= 1U << slot;
                        valid = valid && bindings[slot].buffer && !bindings[slot].buffer->imported_source &&
                            bindings[slot].offset < bindings[slot].buffer->length;
                    }
                }
                const nvd_shader_t *shader = stage ? d->fragment : d->vertex;
                if (shader) valid = valid && (mask & shader->info.buffer_binding_mask) == shader->info.buffer_binding_mask;
            }
            break;
        }
        case NVD_CMD_MEMORY_BARRIER:
        case NVD_CMD_NOP:
            break;
        default:
            valid = false;
        }
        if (!valid) {
            snprintf(g_backend_error, sizeof(g_backend_error),
                "Invalid command %zu (type %u)", i, (unsigned)cmd->type);
            pthread_mutex_unlock(&b->lock);
            return NVD_RMAPI_ERROR_INVALID_COMMAND;
        }
    }

    if (max_scratch_bytes > 0 && !rmapi_ensure_slm(b, max_scratch_bytes, 0)) {
        snprintf(g_backend_error, sizeof(g_backend_error),
                 "failed to allocate Turing SLM scratch buffer (%u B/thread)", max_scratch_bytes);
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_INVALID_COMMAND;
    }

    for (size_t i = 0; i < cmd_count; i++) {
        if ((cmds[i].type == NVD_CMD_CLEAR_COLOR || cmds[i].type == NVD_CMD_DRAW_TRIANGLES ||
             (cmds[i].type == NVD_CMD_MEMORY_BARRIER && cmds[i].u.barrier.render)) && !q->h_graphics) {
            nvd_rm_alloc_t req = {0};
            req.h_root = b->h_client;
            req.h_parent = q->h_channel;
            req.h_new = rmapi_next_handle(b);
            req.class_id = NVD_RM_CLASS_TURING_3D_A;
            if (!alloc_checked(b, &req, NULL, "allocate graphics object (0xc597)")) {
                pthread_mutex_unlock(&b->lock);
                return NVD_RMAPI_ERROR_INVALID_COMMAND;
            }
            q->h_graphics = req.h_new;
        }
    }

    /* Allocate a 256-byte-aligned pushbuffer slice from the queue's ring. */
    // The submit lock and synchronous fence make the full ring reusable.
    // Keep short slices for small submissions and the existing wrap tests.
    const uint64_t pb_slice_bytes = draws > 2 || clears > 1 || pairs > 2 ? NVD_Q_PB_RING_BYTES :
        (uint64_t)NVD_RMAPI_MAX_PB_DWORDS * sizeof(uint32_t);
    if (q->pb_cursor + pb_slice_bytes > NVD_Q_PB_RING_BYTES)
        q->pb_cursor = 0;

    uint64_t pb_off = NVD_Q_OFF_PB_RING + q->pb_cursor;
    uint64_t pb_gpu_va = q->ring.gpu_va + pb_off;
    uint32_t *pb_cpu = (uint32_t *)((uint8_t *)q->ring.cpu_ptr + pb_off);

    nvd_pushbuf_t pb;
    nvd_pushbuf_init(&pb, pb_cpu, pb_slice_bytes / sizeof(uint32_t));

    uint64_t fence = q->next_fence + 1;
    uint32_t next_cb0_slot = q->cb0_slot;
    uint32_t next_qmd_slot = q->qmd_slot;
    uint64_t next_slm_va = q->bound_slm_va;
    uint64_t next_slm_bytes_per_tpc = q->bound_slm_bytes_per_tpc;
    uint64_t sem_gpu_va = q->ring.gpu_va + NVD_Q_OFF_SEM_MAIN;
    uint64_t qmd_sem_gpu_va = q->ring.gpu_va + NVD_Q_OFF_SEM_QMD;
    uint64_t draw_sem_gpu_va = q->ring.gpu_va + NVD_Q_OFF_SEM_DRAW;
    volatile uint64_t *draw_sem_cpu = (volatile uint64_t *)((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_SEM_DRAW);
    *draw_sem_cpu = 0;
    const bool init_graphics_helpers = draws && !q->graphics_helpers_initialized;
    if (init_graphics_helpers && !nvd_pushbuf_emit_3d_helper_init(&pb)) {
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_INVALID_COMMAND;
    }

    nvd_rmapi_submission_record_t rec;
    memset(&rec, 0, sizeof(rec));
    rec.queue_id = q->id;
    rec.fence_value = fence;
    rec.pb_gpu_va = pb_gpu_va;
    rec.sem_gpu_va = sem_gpu_va;
    rec.qmd_sem_gpu_va = qmd_sem_gpu_va;

    unsigned next_pair = 0;
    if (max_scratch_bytes > 0 && !rmapi_ensure_slm(b, max_scratch_bytes, 0)) {
        snprintf(g_backend_error, sizeof(g_backend_error),
                 "failed to allocate Turing SLM scratch buffer (%u B/thread)", max_scratch_bytes);
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_INVALID_COMMAND;
    }

    for (size_t i = 0; i < cmd_count; i++) {
        const nvd_cmd_t *cmd = &cmds[i];
        nvd_sample_pools_t pools = {0};
        const nvd_sample_bindings_t *samples = cmd->type == NVD_CMD_DRAW_TRIANGLES ? &cmd->u.draw.samples :
            cmd->type == NVD_CMD_COMPUTE_DISPATCH ? &cmd->u.compute.samples : NULL;
        if (samples && !encode_sample_pools(q, samples, &next_pair, &pools)) {
            snprintf(g_backend_error, sizeof(g_backend_error), "Invalid sample descriptor in command %zu", i);
            pthread_mutex_unlock(&b->lock);
            return NVD_RMAPI_ERROR_INVALID_COMMAND;
        }
        switch (cmd->type) {
        case NVD_CMD_BLIT_COPY_BUFFER: {
            const nvd_cmd_blit_copy_buffer_t *c = &cmd->u.blit_copy;
            if (!c->src || !c->dst ||
                c->src_offset + c->size > c->src->length ||
                c->dst_offset + c->size > c->dst->length) {
                pthread_mutex_unlock(&b->lock);
                return -2;
            }
            uint64_t src_va = c->src->mem.gpu_va + c->src_offset;
            uint64_t dst_va = c->dst->mem.gpu_va + c->dst_offset;
            if (!nvd_pushbuf_emit_copy_buffer(&pb, src_va, dst_va, c->size)) {
                pthread_mutex_unlock(&b->lock);
                return -3;
            }
            break;
        }
        case NVD_CMD_BLIT_FILL_BUFFER: {
            const nvd_cmd_blit_fill_buffer_t *f = &cmd->u.blit_fill;
            if (!f->dst || f->offset + f->size > f->dst->length) {
                pthread_mutex_unlock(&b->lock);
                return -4;
            }
            uint64_t dst_va = f->dst->mem.gpu_va + f->offset;
            if (!nvd_pushbuf_emit_fill_buffer(&pb, dst_va, f->size, f->value)) {
                pthread_mutex_unlock(&b->lock);
                return -5;
            }
            break;
        }
        case NVD_CMD_COMPUTE_DISPATCH: {
            const nvd_cmd_compute_dispatch_t *d = &cmd->u.compute;
            if (!d->shader || d->shader->code_mem.gpu_va == 0) {
                pthread_mutex_unlock(&b->lock);
                return -6;
            }

            uint16_t block_dim[3] = {
                (uint16_t)(d->threadgroup_size[0] ? d->threadgroup_size[0] : 1U),
                (uint16_t)(d->threadgroup_size[1] ? d->threadgroup_size[1] : 1U),
                (uint16_t)(d->threadgroup_size[2] ? d->threadgroup_size[2] : 1U),
            };
            uint32_t grid_dim[3];
            if (d->dispatch_threads) {
                grid_dim[0] = div_ceil_u32(d->grid_size[0], block_dim[0]);
                grid_dim[1] = div_ceil_u32(d->grid_size[1], block_dim[1]);
                grid_dim[2] = div_ceil_u32(d->grid_size[2], block_dim[2]);
            } else {
                grid_dim[0] = d->grid_size[0] ? d->grid_size[0] : 1U;
                grid_dim[1] = d->grid_size[1] ? d->grid_size[1] : 1U;
                grid_dim[2] = d->grid_size[2] ? d->grid_size[2] : 1U;
            }

            /* Populate 256-byte-aligned CB0 slot: [[buffer(b)]] GPU VA at byte 8*b. */
            uint32_t cb0_idx = next_cb0_slot;
            next_cb0_slot = (next_cb0_slot + 1U) % NVD_Q_CB0_SLOTS;
            uint64_t cb0_off = NVD_Q_OFF_CB0_RING + (uint64_t)cb0_idx * NVD_Q_CB0_SLOT_BYTES;
            uint64_t cb0_gpu_va = q->ring.gpu_va + cb0_off;
            uint64_t *cb0_cpu = (uint64_t *)((uint8_t *)q->ring.cpu_ptr + cb0_off);
            memset(cb0_cpu, 0, NVD_Q_CB0_SLOT_BYTES);

            uint32_t bound_mask = 0;
            for (unsigned slot = 0; slot < NVD_MAX_BUFFER_BINDINGS; slot++) {
                if (d->buffers[slot].bound && d->buffers[slot].buffer) {
                    cb0_cpu[slot] = d->buffers[slot].buffer->mem.gpu_va + d->buffers[slot].offset;
                    bound_mask |= (1U << slot);
                }
            }

            uint32_t smem_bytes = d->shader->info.static_threadgroup_memory_length;
            for (unsigned s = 0; s < NVD_MAX_THREADGROUP_MEM_BINDINGS; s++)
                smem_bytes += d->threadgroup_mem_lengths[s];

            /* Bind Turing Compute A Shader Local Memory backing VA and per-TPC
             * stride when the kernel requires per-thread scratch (Mesa
             * nvk_queue.c:224-233 & clc5c0.h:376-383,494-498). */
            if (d->shader->info.scratch_bytes > 0 &&
                (next_slm_va != b->slm_mem.gpu_va ||
                 next_slm_bytes_per_tpc != b->slm_bytes_per_tpc)) {
                uint32_t slm_addr_words[2] = {
                    (uint32_t)(b->slm_mem.gpu_va >> 32),
                    (uint32_t)(b->slm_mem.gpu_va & 0xFFFFFFFFULL),
                };
                uint32_t slm_nt_words[3] = {
                    (uint32_t)(b->slm_bytes_per_tpc >> 32),
                    (uint32_t)(b->slm_bytes_per_tpc & 0xFFFFFFFFULL),
                    0xFFU,
                };
                if (!nvd_pushbuf_inc(&pb, NVD_SUBCH_COMPUTE,
                                     NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_A,
                                     slm_addr_words, 2) ||
                    !nvd_pushbuf_inc(&pb, NVD_SUBCH_COMPUTE,
                                     NVD_MTHD_C5C0_SET_SHADER_LOCAL_MEM_NON_THROTTLED_A,
                                     slm_nt_words, 3)) {
                    pthread_mutex_unlock(&b->lock);
                    return -8;
                }
                next_slm_va = b->slm_mem.gpu_va;
                next_slm_bytes_per_tpc = b->slm_bytes_per_tpc;
            }

            /* Build 256-byte Turing QMD v2.2 directly in GPU-mapped QMD ring slot. */
            uint32_t qmd_idx = next_qmd_slot;
            next_qmd_slot = (next_qmd_slot + 1U) % NVD_Q_QMD_SLOTS;
            uint64_t qmd_off = NVD_Q_OFF_QMD_RING + (uint64_t)qmd_idx * NVD_TURING_QMD_BYTES;
            uint64_t qmd_gpu_va = q->ring.gpu_va + qmd_off;
            nvd_turing_qmd_t *qmd_cpu = (nvd_turing_qmd_t *)((uint8_t *)q->ring.cpu_ptr + qmd_off);

            nvd_turing_qmd_desc_t qdesc;
            memset(&qdesc, 0, sizeof(qdesc));
            qdesc.program_va = d->shader->code_mem.gpu_va;
            qdesc.cb0_va = cb0_gpu_va;
            qdesc.cb0_size = NVD_Q_CB0_SLOT_BYTES;
            qdesc.grid_dim[0] = grid_dim[0];
            qdesc.grid_dim[1] = grid_dim[1];
            qdesc.grid_dim[2] = grid_dim[2];
            qdesc.block_dim[0] = block_dim[0];
            qdesc.block_dim[1] = block_dim[1];
            qdesc.block_dim[2] = block_dim[2];
            qdesc.register_count = d->shader->info.num_gprs;
            qdesc.shared_mem_bytes = smem_bytes;
            qdesc.local_mem_low_bytes = d->shader->info.scratch_bytes;
            qdesc.local_mem_high_bytes = 0;
            qdesc.local_mem_crs_bytes = 0;
            qdesc.barrier_count = d->shader->info.num_barriers;
            qdesc.release0_va = qmd_sem_gpu_va;
            qdesc.release0_payload = (uint32_t)fence;
            qdesc.invalidate_caches = true;

            if (!nvd_turing_qmd_build(&qdesc, qmd_cpu, NULL, 0)) {
                pthread_mutex_unlock(&b->lock);
                return -7;
            }

            if ((pools.tic && !nvd_pushbuf_emit_compute_pools(&pb, &pools)) ||
                !nvd_pushbuf_emit_compute_dispatch(&pb, qmd_gpu_va, true)) {
                pthread_mutex_unlock(&b->lock);
                return -8;
            }

            if (rec.dispatch_count < NVD_RMAPI_MAX_DISPATCHES) {
                nvd_rmapi_dispatch_record_t *dr = &rec.dispatches[rec.dispatch_count++];
                snprintf(dr->entry_name, sizeof(dr->entry_name), "%s", d->shader->entry_name);
                dr->program_gpu_va = qdesc.program_va;
                dr->qmd_gpu_va = qmd_gpu_va;
                dr->cb0_gpu_va = cb0_gpu_va;
                dr->cb0_size = qdesc.cb0_size;
                memcpy(dr->cb0_entries, cb0_cpu, sizeof(dr->cb0_entries));
                dr->bound_buffer_mask = bound_mask;
                dr->register_count = qdesc.register_count;
                dr->shared_mem_bytes = qdesc.shared_mem_bytes;
                dr->barrier_count = qdesc.barrier_count;
                dr->qmd = *qmd_cpu;
            }
            break;
        }
        case NVD_CMD_MEMORY_BARRIER:
            if (cmd->u.barrier.render) {
                if (nvd_pushbuf_emit_3d_barrier(&pb)) break;
                pthread_mutex_unlock(&b->lock);
                return NVD_RMAPI_ERROR_INVALID_COMMAND;
            }
            if (!nvd_pushbuf_emit_compute_wfi(&pb) ||
                !nvd_pushbuf_emit_invalidate_shader_caches(&pb, false, true, true, true)) {
                pthread_mutex_unlock(&b->lock);
                return -9;
            }
            break;
        case NVD_CMD_CLEAR_COLOR: {
            const nvd_cmd_clear_color_t *c = &cmd->u.clear_color;
            if (!nvd_pushbuf_emit_3d_clear(&pb, c->buffer->mem.gpu_va + c->offset,
                    c->width, c->height, c->row_pitch, c->pixel_format, c->color)) {
                pthread_mutex_unlock(&b->lock);
                return NVD_RMAPI_ERROR_INVALID_COMMAND;
            }
            break;
        }
        case NVD_CMD_DRAW_TRIANGLES: {
            const nvd_cmd_draw_triangles_t *d = &cmd->u.draw;
            uint64_t cbva[2];
            for (unsigned stage = 0; stage < 2; stage++) {
                uint32_t slot = next_cb0_slot;
                next_cb0_slot = (next_cb0_slot + 1U) % NVD_Q_CB0_SLOTS;
                uint64_t off = NVD_Q_OFF_CB0_RING + slot * NVD_Q_CB0_SLOT_BYTES;
                uint64_t *cpu = (uint64_t *)((uint8_t *)q->ring.cpu_ptr + off);
                memset(cpu, 0, NVD_Q_CB0_SLOT_BYTES);
                const nvd_buffer_binding_t *bindings = stage ? d->fragment_buffers : d->vertex_buffers;
                for (unsigned bslot = 0; bslot < NVD_MAX_BUFFER_BINDINGS; bslot++)
                    if (bindings[bslot].bound)
                        cpu[bslot] = bindings[bslot].buffer->mem.gpu_va + bindings[bslot].offset;
                cbva[stage] = q->ring.gpu_va + off;
            }
            const nvd_cmd_clear_color_t *c = &d->target;
            nvd_vertex_fetch_t fetch = {.zero_page = q->ring.gpu_va + NVD_Q_OFF_ZERO_PAGE};
            if (!resolve_vertex_fetch(d, &fetch) || !nvd_pushbuf_emit_3d_draw(&pb, c->buffer->mem.gpu_va + c->offset,
                    c->width, c->height, c->row_pitch, c->pixel_format,
                    d->vertex->code_mem.gpu_va, d->fragment->code_mem.gpu_va,
                    d->vertex->info.num_gprs, d->fragment->info.num_gprs,
                    cbva[0], cbva[1], &d->params, &fetch,
                    d->triangle_strip, d->premultiplied_alpha, draw_sem_gpu_va,
                    &pools, &d->state)) {
                snprintf(g_backend_error, sizeof(g_backend_error),
                    "Could not encode draw (%zu of %zu pushbuffer dwords used)", pb.count, pb.capacity);
                pthread_mutex_unlock(&b->lock);
                return NVD_RMAPI_ERROR_INVALID_COMMAND;
            }
            break;
        }
        case NVD_CMD_NOP:
        default:
            break;
        }
    }

    /* Emit GPFIFO host semaphore release (NVC46F/NVC56F) with monotonic 64-bit fence. */
    if (!nvd_pushbuf_emit_gpfifo_sem_release(&pb, sem_gpu_va, fence, true, true)) {
        pthread_mutex_unlock(&b->lock);
        return -10;
    }

    uint64_t gp_entry = nvd_gpfifo_entry_encode(pb_gpu_va, (uint32_t)pb.count, false);
    uint64_t *gp_ring = (uint64_t *)((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_GPFIFO);
    gp_ring[q->gp_put] = gp_entry;
    q->gp_put = (q->gp_put + 1U) % NVD_Q_GPFIFO_ENTRIES;
    q->pb_cursor += align_up_u64((uint64_t)pb.count * sizeof(uint32_t), 256ULL);
    q->next_fence = fence;
    if (init_graphics_helpers) q->graphics_helpers_initialized = true;
    q->cb0_slot = next_cb0_slot;
    q->qmd_slot = next_qmd_slot;
    q->bound_slm_va = next_slm_va;
    q->bound_slm_bytes_per_tpc = next_slm_bytes_per_tpc;

    volatile uint32_t *userd_gpput =
        (volatile uint32_t *)((uint8_t *)q->userd.cpu_ptr + NVD_USERD_OFFSET_GPPUT);
    volatile uint32_t *userd_gpget =
        (volatile uint32_t *)((uint8_t *)q->userd.cpu_ptr + NVD_USERD_OFFSET_GPGET);
    volatile uint64_t *sem_cpu = (volatile uint64_t *)((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_SEM_MAIN);
    volatile uint32_t *qmd_sem_cpu = (volatile uint32_t *)((uint8_t *)q->ring.cpu_ptr + NVD_Q_OFF_SEM_QMD);

    __atomic_thread_fence(__ATOMIC_SEQ_CST);
    *userd_gpput = q->gp_put;

    ring_doorbell(b, q);
    if (!b->live_mode && !b->mock_stall_next_submission) {
        if (max_scratch_bytes > 0 && !rmapi_ensure_slm(b, max_scratch_bytes, 0)) {
        snprintf(g_backend_error, sizeof(g_backend_error),
                 "failed to allocate Turing SLM scratch buffer (%u B/thread)", max_scratch_bytes);
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_INVALID_COMMAND;
    }

    for (size_t i = 0; i < cmd_count; i++) {
            if (cmds[i].type == NVD_CMD_BLIT_COPY_BUFFER) {
                const nvd_cmd_blit_copy_buffer_t *c = &cmds[i].u.blit_copy;
                if (c->size && c->src->mem.cpu_ptr && c->dst->mem.cpu_ptr)
                    memmove((uint8_t *)c->dst->mem.cpu_ptr + c->dst_offset,
                            (uint8_t *)c->src->mem.cpu_ptr + c->src_offset, (size_t)c->size);
            } else if (cmds[i].type == NVD_CMD_BLIT_FILL_BUFFER) {
                const nvd_cmd_blit_fill_buffer_t *f = &cmds[i].u.blit_fill;
                if (f->size && f->dst->mem.cpu_ptr)
                    memset((uint8_t *)f->dst->mem.cpu_ptr + f->offset, f->value, (size_t)f->size);
            } else if (cmds[i].type == NVD_CMD_CLEAR_COLOR) {
                const nvd_cmd_clear_color_t *c = &cmds[i].u.clear_color;
                uint8_t pixel[8];
                uint32_t bytes = nvd_linear_texel_bytes(c->pixel_format);
                nvd_pack_clear_color(c->pixel_format, c->color, pixel);
                for (unsigned y = 0; y < c->height; y++)
                    for (unsigned x = 0; x < c->width; x++)
                        memcpy((uint8_t *)c->buffer->mem.cpu_ptr + c->offset + (uint64_t)y * c->row_pitch +
                               x * bytes, pixel, bytes);
            }
        }
        /* Offline RMAPI-mock mode: simulate immediate fence completion. */
        *userd_gpget = q->gp_put;
        *sem_cpu = fence;
        *qmd_sem_cpu = (uint32_t)fence;
    }

    rec.gp_entry = gp_entry;
    // Keep diagnostics bounded independently of the hardware submission.
    // gp_entry retains the complete length for larger command streams.
    rec.pb_dword_count = pb.count < NVD_RMAPI_MAX_PB_DWORDS ? pb.count : NVD_RMAPI_MAX_PB_DWORDS;
    memcpy(rec.pb_dwords, pb_cpu, rec.pb_dword_count * sizeof(uint32_t));

    if (b->submissions && b->submission_count < NVD_RMAPI_MAX_SUBMISSIONS)
        b->submissions[b->submission_count++] = rec;
    b->stats.submissions++;
    b->mock_stall_next_submission = false;

    if (!wait_fence(sem_cpu, fence)) {
        snprintf(g_backend_error, sizeof(g_backend_error),
            "GPU completion timeout: GP_GET=%u GP_PUT=%u fence=%llu expected=%llu draw_checkpoint=%llu PB=%zu dwords",
            __atomic_load_n(userd_gpget, __ATOMIC_ACQUIRE), q->gp_put,
            (unsigned long long)__atomic_load_n(sem_cpu, __ATOMIC_ACQUIRE),
            (unsigned long long)fence,
            (unsigned long long)__atomic_load_n(draw_sem_cpu, __ATOMIC_ACQUIRE), pb.count);
        q->failed = true;
        b->stats.completion_timeouts++;
        // Retire the TSG before callers may release command-buffer resources.
        // RM hierarchy/teardown: reference/nvdriver/tools/check_rmapi_channel_binary.py.
        nvd_rm_free_t fr = { b->h_client, b->h_device, q->h_tsg, 0 };
        if (nvd_rm_free(b->rm, &fr) == NVD_RM_OK)
            q->h_tsg = 0;
        else
            b->quarantined = true;
        pthread_mutex_unlock(&b->lock);
        return NVD_RMAPI_ERROR_TIMEOUT;
    }
    b->stats.completed_submissions++;
    b->stats.last_fence = fence;

    pthread_mutex_unlock(&b->lock);
    return 0;
}

static const nvd_backend_ops_t g_rmapi_ops = {
    .destroy = rmapi_destroy,
    .get_device_info = rmapi_get_device_info,
    .buffer_alloc = rmapi_buffer_alloc,
    .buffer_import_iosurface = rmapi_buffer_import_iosurface,
    .buffer_view = rmapi_buffer_view,
    .buffer_free = rmapi_buffer_free,
    .buffer_cpu_ptr = rmapi_buffer_cpu_ptr,
    .buffer_gpu_va = rmapi_buffer_gpu_va,
    .buffer_length = rmapi_buffer_length,
    .buffer_did_modify = rmapi_buffer_did_modify,
    .texture_alloc = rmapi_texture_alloc,
    .texture_free = rmapi_texture_free,
    .texture_get_layout = rmapi_texture_get_layout,
    .texture_upload = rmapi_texture_upload,
    .texture_download = rmapi_texture_download,
    .shader_compile = rmapi_shader_compile,
    .shader_sass_bytes = rmapi_shader_sass_bytes,
    .shader_get_precompiled = rmapi_shader_get_precompiled,
    .shader_destroy = rmapi_shader_destroy,
    .queue_create = rmapi_queue_create,
    .queue_destroy = rmapi_queue_destroy,
    .submit = rmapi_submit,
    .linear_color_sampling = true,
};

static nvd_backend_t *
rmapi_backend_create_internal(NvdRmHandle *rm, bool live, uint32_t rejected_mock_class)
{
    g_backend_error[0] = '\0';
    if (!rm) {
        snprintf(g_backend_error, sizeof(g_backend_error), "open RM transport failed");
        return NULL;
    }
    if (!live && rejected_mock_class)
        (void)nvd_rm_mock_fail_next_alloc(rm, rejected_mock_class, 0x56);

    nvd_rmapi_backend_t *b = calloc(1, sizeof(*b));
    if (!b) {
        snprintf(g_backend_error, sizeof(g_backend_error), "allocate backend: out of memory");
        nvd_rm_close(rm);
        return NULL;
    }

    b->base.ops = &g_rmapi_ops;
    b->rm = rm;
    b->live_mode = live;
    b->next_handle = 0x20000001U;
    pthread_mutex_init(&b->lock, NULL);

    b->submissions = calloc(NVD_RMAPI_MAX_SUBMISSIONS, sizeof(*b->submissions));
    if (!b->submissions) {
        snprintf(g_backend_error, sizeof(g_backend_error), "allocate submission records: out of memory");
        rmapi_destroy(&b->base);
        return NULL;
    }

    /* 1. Negotiate R580 RM API version. */
    nvd_rm_api_version_t ver;
    memset(&ver, 0, sizeof(ver));
    snprintf((char *)ver.version_string, sizeof(ver.version_string), "%s", NVD_RM_DRIVER_VERSION);
    uint32_t status = nvd_rm_negotiate_version(rm, &ver);
    if (status != NVD_RM_OK) {
        creation_error("negotiate RM version", status);
        rmapi_destroy(&b->base);
        return NULL;
    }

    /* 2. Query discovered card info. */
    nvd_rm_card_info_t cards[4];
    size_t card_count = 0;
    memset(cards, 0, sizeof(cards));
    (void)nvd_rm_card_info(rm, cards, 4, &card_count);

    /* 3. Allocate root client (0x0041). */
    nvd_rm_alloc_t req;
    memset(&req, 0, sizeof(req));
    req.h_new = rmapi_next_handle(b);
    req.h_root = req.h_new;
    req.class_id = NVD_RM_CLASS_ROOT_CLIENT;
    status = nvd_rm_alloc(rm, &req, NULL);
    if (status != NVD_RM_OK) {
        creation_error("allocate root client (0x0041)", status);
        rmapi_destroy(&b->base);
        return NULL;
    }
    b->h_client = req.h_new;

    /* 4. Allocate device (0x0080). */
    nvd_nv0080_alloc_params_t dev_p;
    memset(&dev_p, 0, sizeof(dev_p));
    dev_p.device_id = 0;
    dev_p.h_client_share = b->h_client;
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = b->h_client;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_DEVICE;
    req.params_size = (uint32_t)sizeof(dev_p);
    status = nvd_rm_alloc(rm, &req, &dev_p);
    if (status != NVD_RM_OK) {
        creation_error("allocate device (0x0080)", status);
        rmapi_destroy(&b->base);
        return NULL;
    }
    b->h_device = req.h_new;

    /* 5. Allocate subdevice (0x2080). */
    nvd_nv2080_alloc_params_t sub_p = { .sub_device_id = 0 };
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = b->h_device;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_SUBDEVICE;
    req.params_size = (uint32_t)sizeof(sub_p);
    status = nvd_rm_alloc(rm, &req, &sub_p);
    if (status != NVD_RM_OK) {
        creation_error("allocate subdevice (0x2080)", status);
        rmapi_destroy(&b->base);
        return NULL;
    }
    b->h_subdevice = req.h_new;

    /* 6. Allocate 40-bit Fermi/Turing VASpace (0x90F1). */
    nvd_nv_vaspace_alloc_params_t vas_p;
    memset(&vas_p, 0, sizeof(vas_p));
    vas_p.va_size = 1ULL << 40;
    vas_p.big_page_size = 65536U;
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = b->h_device;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_VASPACE_FERMI;
    req.params_size = (uint32_t)sizeof(vas_p);
    status = nvd_rm_alloc(rm, &req, &vas_p);
    if (status != NVD_RM_OK) {
        creation_error("allocate VASpace (0x90f1): kernel GPU VM bridge required", status);
        rmapi_destroy(&b->base);
        return NULL;
    }
    b->h_vaspace = req.h_new;

    /* 7. Allocate & map Turing Usermode doorbell (0xC461). */
    memset(&req, 0, sizeof(req));
    req.h_root = b->h_client;
    req.h_parent = b->h_subdevice;
    req.h_new = rmapi_next_handle(b);
    req.class_id = NVD_RM_CLASS_TURING_USERMODE_A;
    status = nvd_rm_alloc(rm, &req, NULL);
    if (status == NVD_RM_OK) {
        b->h_usermode = req.h_new;
        nvd_rm_map_memory_t mreq;
        memset(&mreq, 0, sizeof(mreq));
        mreq.h_client = b->h_client;
        mreq.h_device = b->h_subdevice;
        mreq.h_memory = b->h_usermode;
        mreq.length = 0x10000ULL;
        uint64_t va = 0, mapped = 0;
        status = nvd_rm_map_memory(rm, &mreq, &va, &mapped);
        if (status == NVD_RM_OK && va != 0 &&
            mapped >= NVD_USERMODE_DOORBELL_OFFSET + sizeof(uint32_t)) {
            b->usermode_cpu = (void *)(uintptr_t)va;
            b->usermode_addr_key = mreq.p_linear_address ? mreq.p_linear_address : va;
        }
        if (!b->usermode_cpu)
            creation_error("map usermode doorbell (0xc461)", status ? status : 0x40);
    } else {
        creation_error("allocate usermode doorbell (0xc461)", status);
    }

    /* 8. Query device name & VRAM size via RM control. */
    if (!b->usermode_cpu) {
        rmapi_destroy(&b->base);
        return NULL;
    }
    memset(&b->dev_info, 0, sizeof(b->dev_info));
    snprintf(b->dev_info.name, sizeof(b->dev_info.name),
             live ? "NVIDIA GeForce RTX 2060 (NVDMetal RMAPI)"
                  : "NVIDIA GeForce RTX 2060 (NVDMetal RMAPI-Mock)");
    snprintf(b->dev_info.vendor, sizeof(b->dev_info.vendor), "NVIDIA");
    snprintf(b->dev_info.family, sizeof(b->dev_info.family), "Turing TU106");
    b->dev_info.sm_version = 75;
    b->dev_info.warp_size = 32;
    b->dev_info.max_threads_per_threadgroup = 1024;
    b->dev_info.max_threadgroup_memory_bytes = 64 * 1024;
    b->dev_info.max_buffer_length = 256ULL * 1024 * 1024;
    b->dev_info.vram_bytes = (card_count > 0 && cards[0].fb_size)
                                 ? cards[0].fb_size
                                 : (6ULL * 1024 * 1024 * 1024);
    b->dev_info.has_unified_memory = false;

    nvd_ctrl_gpu_name_string_t name_p;
    memset(&name_p, 0, sizeof(name_p));
    nvd_rm_control_t ctrl;
    memset(&ctrl, 0, sizeof(ctrl));
    ctrl.h_client = b->h_client;
    ctrl.h_object = b->h_subdevice;
    ctrl.cmd = NVD_RM_CMD_GPU_GET_NAME_STRING;
    ctrl.params_size = (uint32_t)sizeof(name_p);
    if (nvd_rm_control(rm, &ctrl, &name_p) == NVD_RM_OK && name_p.name[0] != '\0') {
        name_p.name[sizeof(name_p.name) - 1] = '\0';
        snprintf(b->dev_info.name, sizeof(b->dev_info.name),
                 "%s (%s)", name_p.name, live ? "RMAPI" : "RMAPI-Mock");
    }

    nvd_ctrl_fb_get_info_v2_t fb_p;
    memset(&fb_p, 0, sizeof(fb_p));
    fb_p.fb_info_list_size = 1;
    fb_p.fb_info_list[0].index = NVD_RM_FB_INFO_RAM_SIZE;
    memset(&ctrl, 0, sizeof(ctrl));
    ctrl.h_client = b->h_client;
    ctrl.h_object = b->h_subdevice;
    ctrl.cmd = NVD_RM_CMD_FB_GET_INFO_V2;
    ctrl.params_size = (uint32_t)sizeof(fb_p);
    if (nvd_rm_control(rm, &ctrl, &fb_p) == NVD_RM_OK && fb_p.fb_info_list[0].data > 0) {
        b->dev_info.vram_bytes = (uint64_t)fb_p.fb_info_list[0].data * 1024ULL;
    }

    b->stats.live_mode = live;
    b->stats.h_client = b->h_client;
    b->stats.h_device = b->h_device;
    b->stats.h_subdevice = b->h_subdevice;
    b->stats.h_vaspace = b->h_vaspace;
    b->stats.h_usermode = b->h_usermode;

    return &b->base;
}

nvd_backend_t *
nvd_rmapi_backend_create_live(void)
{
    return rmapi_backend_create_internal(nvd_rm_open_live(), true, 0);
}

nvd_backend_t *
nvd_rmapi_backend_create_accelerator(uint32_t service)
{
    return rmapi_backend_create_internal(nvd_rm_open_accelerator(service), true, 0);
}

nvd_backend_t *
nvd_rmapi_backend_create_mock(void)
{
    return rmapi_backend_create_internal(nvd_rm_open_mock(), false, 0);
}

nvd_backend_t *
nvd_rmapi_backend_create_mock_rejecting_class(uint32_t class_id)
{
    return rmapi_backend_create_internal(nvd_rm_open_mock(), false, class_id);
}

bool
nvd_rmapi_backend_mock_fail_next_control(nvd_backend_t *base, uint32_t command, uint32_t status)
{
    if (!base || base->ops != &g_rmapi_ops)
        return false;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    bool ok = !b->live_mode && nvd_rm_mock_fail_next_control(b->rm, command, status);
    pthread_mutex_unlock(&b->lock);
    return ok;
}

bool
nvd_rmapi_backend_mock_stall_next_submission(nvd_backend_t *base)
{
    if (!base || base->ops != &g_rmapi_ops)
        return false;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    bool ok = !b->live_mode && !b->quarantined;
    if (ok)
        b->mock_stall_next_submission = true;
    pthread_mutex_unlock(&b->lock);
    return ok;
}

void
nvd_rmapi_backend_get_stats(const nvd_backend_t *base, nvd_rmapi_stats_t *out_stats)
{
    if (!base || !out_stats)
        return;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    *out_stats = b->stats;
    pthread_mutex_unlock(&b->lock);
}

size_t
nvd_rmapi_backend_get_submissions(const nvd_backend_t *base,
                                  nvd_rmapi_submission_record_t *out_records,
                                  size_t max_records)
{
    if (!base)
        return 0;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    pthread_mutex_lock(&b->lock);
    size_t count = b->submission_count;
    if (out_records && max_records > 0 && b->submissions) {
        size_t n = count < max_records ? count : max_records;
        memcpy(out_records, b->submissions, n * sizeof(*out_records));
    }
    pthread_mutex_unlock(&b->lock);
    return count;
}

const void *
nvd_rmapi_backend_gpu_va_to_cpu(const nvd_backend_t *base,
                                uint64_t gpu_va,
                                size_t len)
{
    if (!base || gpu_va == 0)
        return NULL;
    nvd_rmapi_backend_t *b = (nvd_rmapi_backend_t *)base;
    const void *result = NULL;
    pthread_mutex_lock(&b->lock);
    for (size_t i = 0; i < NVD_RMAPI_MAX_VA_ENTRIES; i++) {
        const nvd_rmapi_va_entry_t *e = &b->va_map[i];
        if (!e->active)
            continue;
        if (gpu_va >= e->gpu_va && len <= e->size &&
            gpu_va - e->gpu_va <= e->size - len) {
            result = (const uint8_t *)e->cpu_ptr + (size_t)(gpu_va - e->gpu_va);
            break;
        }
    }
    pthread_mutex_unlock(&b->lock);
    return result;
}

uint64_t
nvd_rmapi_backend_shader_gpu_va(const nvd_backend_t *base,
                                const nvd_shader_t *shader)
{
    (void)base;
    return shader ? shader->code_mem.gpu_va : 0;
}
