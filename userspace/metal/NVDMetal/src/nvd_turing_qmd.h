/* SPDX-License-Identifier: MIT
 *
 * Turing TU106 (NVC5C0 / SM 7.5) Queue Meta Data (QMD v2.2) builder & decoder.
 *
 * Hardware layout citations (Mesa 26.3.1 MIT Nouveau headers & NAK):
 *   - src/nouveau/headers/nvidia/classes/clc3c0qmd.h (NVC3C0_QMDV02_02_*)
 *   - src/nouveau/headers/nvidia/classes/clc5c0qmd.h (NVC5C0_QMDV02_03_*,
 *     identical bit offsets to NVC3C0_QMDV02_02 across all 2048 bits)
 *   - src/nouveau/compiler/nak/qmd.rs (Qmd2_2 selected for VOLTA_COMPUTE_A
 *     through TURING_COMPUTE_A: QMD_MAJOR_VERSION=2, QMD_VERSION=2)
 *   - src/nouveau/winsys/nouveau_device.c (TU106 SM 7.5 shared memory
 *     carveout configs: 32 KiB / 64 KiB)
 *   - core/nv-core/src/compute/gv100.rs (QMD v2.2 VA width & release0 layout)
 */

#ifndef NVD_TURING_QMD_H
#define NVD_TURING_QMD_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define NVD_TURING_QMD_DWORDS        64U
#define NVD_TURING_QMD_BYTES         256U
#define NVD_TURING_QMD_ALIGN         256U
#define NVD_TURING_CB_ALIGN          256U
#define NVD_TURING_CODE_ALIGN        256U
#define NVD_TURING_MAX_CBUFS         8U
#define NVD_TURING_MAX_SMEM_BYTES    (64U * 1024U)
#define NVD_TURING_MAX_THREADS_CTA   1024U
#define NVD_TURING_MAX_BARRIERS      31U
#define NVD_TURING_MAX_REGISTERS     255U

/* QMD cache-invalidation bitmask returned by nvd_turing_qmd_decode(). */
#define NVD_QMD_INVAL_TEX_HEADER     (1U << 0)
#define NVD_QMD_INVAL_TEX_SAMPLER    (1U << 1)
#define NVD_QMD_INVAL_TEX_DATA       (1U << 2)
#define NVD_QMD_INVAL_SHADER_DATA    (1U << 3)
#define NVD_QMD_INVAL_INSTRUCTION    (1U << 4)
#define NVD_QMD_INVAL_CONSTANT       (1U << 5)
#define NVD_QMD_INVAL_ALL            0x3FU

typedef struct nvd_turing_qmd {
    uint32_t words[NVD_TURING_QMD_DWORDS];
} nvd_turing_qmd_t;

_Static_assert(sizeof(nvd_turing_qmd_t) == NVD_TURING_QMD_BYTES,
               "Turing QMD v2.2 must be exactly 256 bytes (64 dwords)");

typedef struct nvd_turing_qmd_desc {
    uint64_t program_va;          /* 49-bit GPU VA of SM 7.5 SASS (256 B aligned) */
    uint64_t cb0_va;              /* 49-bit GPU VA of CB0 buffer table (256 B aligned) */
    uint32_t cb0_size;            /* CB0 size in bytes (rounded up to 16 B; 0 = unused) */
    uint32_t grid_dim[3];         /* CTA_RASTER_WIDTH (32b), HEIGHT (16b), DEPTH (16b) */
    uint16_t block_dim[3];        /* CTA_THREAD_DIMENSION0/1/2 (16b each) */
    uint32_t register_count;      /* REGISTER_COUNT_V (9b, from NAK num_gprs) */
    uint32_t shared_mem_bytes;    /* Total shared memory bytes per CTA (rounded up to 256 B) */
    uint32_t local_mem_low_bytes; /* Optional per-thread SLM low bytes (rounded up to 16 B) */
    uint32_t local_mem_high_bytes;/* Optional per-thread SLM high bytes (rounded up to 16 B) */
    uint32_t local_mem_crs_bytes; /* Optional per-warp CRS bytes (rounded up to 512 B) */
    uint32_t barrier_count;       /* BARRIER_COUNT (5b, 0..31) */
    uint64_t release0_va;         /* Optional 40-bit GPU VA for 1-word completion semaphore */
    uint32_t release0_payload;    /* 32-bit payload written to release0_va */
    bool invalidate_caches;       /* Invalidate instruction/constant/data/tex caches */
} nvd_turing_qmd_desc_t;

typedef struct nvd_turing_qmd_decoded {
    uint32_t qmd_major_version;
    uint32_t qmd_version;
    uint64_t program_va;
    bool cb0_valid;
    bool cb0_invalidate;
    uint64_t cb0_va;
    uint32_t cb0_size;
    uint32_t grid_dim[3];
    uint16_t block_dim[3];
    uint32_t register_count;
    uint32_t shared_mem_bytes;
    uint32_t min_sm_smem_cfg;
    uint32_t target_sm_smem_cfg;
    uint32_t max_sm_smem_cfg;
    uint32_t local_mem_low_bytes;
    uint32_t local_mem_high_bytes;
    uint32_t local_mem_crs_bytes;
    uint32_t barrier_count;
    bool sm_global_caching;
    bool api_visible_call_limit_no_check;
    uint32_t cache_inval_mask;
    bool release0_enable;
    bool release0_one_word;
    bool release_membar_sys;
    uint32_t cwd_membar_type;
    uint64_t release0_va;
    uint32_t release0_payload;
} nvd_turing_qmd_decoded_t;

/* Build a 256-byte Turing QMD v2.2 descriptor. Returns false on invalid input. */
bool nvd_turing_qmd_build(const nvd_turing_qmd_desc_t *desc,
                          nvd_turing_qmd_t *out_qmd,
                          char *err_buf,
                          size_t err_buf_len);

/* Decode a 256-byte Turing QMD v2.2 descriptor into host-readable fields. */
void nvd_turing_qmd_decode(const nvd_turing_qmd_t *qmd,
                           nvd_turing_qmd_decoded_t *out);

#ifdef __cplusplus
}
#endif

#endif /* NVD_TURING_QMD_H */
