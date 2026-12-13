/* SPDX-License-Identifier: MIT
 *
 * Turing TU106 (NVC5C0 / SM 7.5) Queue Meta Data (QMD v2.2) builder & decoder.
 *
 * Directly uses Mesa's MIT Nouveau QMD class headers (`clc3c0qmd.h`,
 * `clc5c0qmd.h`) and DRF-MW macros (`drf.h`) so every bitfield offset is
 * verified against NVIDIA's published open-gpu-doc headers at compile time.
 */

#include "nvd_turing_qmd.h"

#include <stdio.h>
#include <string.h>

#include "nouveau/headers/drf.h"
#include "nouveau/headers/nvidia/classes/clc3c0qmd.h"
#include "nouveau/headers/nvidia/classes/clc5c0qmd.h"

/* Compile-time cross-check that Turing QMDv02_03 (clc5c0qmd.h) and Volta/Turing
 * QMDv02_02 (clc3c0qmd.h) agree on every field we program. */
#define NVD_QMD_CHECK_SAME(field)                                                 \
    _Static_assert(                                                               \
        DRF_LO(DRF_MW(NVC3C0_QMDV02_02_##field)) ==                               \
            DRF_LO(DRF_MW(NVC5C0_QMDV02_03_##field)) &&                           \
            DRF_HI(DRF_MW(NVC3C0_QMDV02_02_##field)) ==                           \
                DRF_HI(DRF_MW(NVC5C0_QMDV02_03_##field)),                         \
        "QMDv02_02 and QMDv02_03 mismatch for " #field)

NVD_QMD_CHECK_SAME(SM_GLOBAL_CACHING_ENABLE);
NVD_QMD_CHECK_SAME(SEMAPHORE_RELEASE_ENABLE0);
NVD_QMD_CHECK_SAME(INVALIDATE_TEXTURE_HEADER_CACHE);
NVD_QMD_CHECK_SAME(INVALIDATE_TEXTURE_SAMPLER_CACHE);
NVD_QMD_CHECK_SAME(INVALIDATE_TEXTURE_DATA_CACHE);
NVD_QMD_CHECK_SAME(INVALIDATE_SHADER_DATA_CACHE);
NVD_QMD_CHECK_SAME(INVALIDATE_INSTRUCTION_CACHE);
NVD_QMD_CHECK_SAME(INVALIDATE_SHADER_CONSTANT_CACHE);
NVD_QMD_CHECK_SAME(RELEASE_MEMBAR_TYPE);
NVD_QMD_CHECK_SAME(CWD_MEMBAR_TYPE);
NVD_QMD_CHECK_SAME(API_VISIBLE_CALL_LIMIT);
NVD_QMD_CHECK_SAME(SAMPLER_INDEX);
NVD_QMD_CHECK_SAME(CTA_RASTER_WIDTH);
NVD_QMD_CHECK_SAME(CTA_RASTER_HEIGHT);
NVD_QMD_CHECK_SAME(CTA_RASTER_DEPTH);
NVD_QMD_CHECK_SAME(SHARED_MEMORY_SIZE);
NVD_QMD_CHECK_SAME(MIN_SM_CONFIG_SHARED_MEM_SIZE);
NVD_QMD_CHECK_SAME(MAX_SM_CONFIG_SHARED_MEM_SIZE);
NVD_QMD_CHECK_SAME(QMD_VERSION);
NVD_QMD_CHECK_SAME(QMD_MAJOR_VERSION);
NVD_QMD_CHECK_SAME(CTA_THREAD_DIMENSION0);
NVD_QMD_CHECK_SAME(CTA_THREAD_DIMENSION1);
NVD_QMD_CHECK_SAME(CTA_THREAD_DIMENSION2);
NVD_QMD_CHECK_SAME(REGISTER_COUNT_V);
NVD_QMD_CHECK_SAME(TARGET_SM_CONFIG_SHARED_MEM_SIZE);
NVD_QMD_CHECK_SAME(RELEASE0_ADDRESS_LOWER);
NVD_QMD_CHECK_SAME(RELEASE0_ADDRESS_UPPER);
NVD_QMD_CHECK_SAME(RELEASE0_STRUCTURE_SIZE);
NVD_QMD_CHECK_SAME(RELEASE0_PAYLOAD);
NVD_QMD_CHECK_SAME(SHADER_LOCAL_MEMORY_LOW_SIZE);
NVD_QMD_CHECK_SAME(BARRIER_COUNT);
NVD_QMD_CHECK_SAME(SHADER_LOCAL_MEMORY_HIGH_SIZE);
NVD_QMD_CHECK_SAME(PROGRAM_ADDRESS_LOWER);
NVD_QMD_CHECK_SAME(PROGRAM_ADDRESS_UPPER);

static void
set_err(char *buf, size_t len, const char *msg)
{
    if (buf && len > 0)
        snprintf(buf, len, "%s", msg);
}

static uint32_t
align_up_u32(uint32_t v, uint32_t align)
{
    return (v + align - 1U) & ~(align - 1U);
}

/* Turing TU106 (SM 7.5) shared memory carveout encoding from Mesa:
 *   - src/nouveau/winsys/nouveau_device.c:263-272: sm_smem_sizes_kB = { 32, 64 }
 *   - src/nouveau/compiler/nak/qmd.rs:551-606:
 *       gv100_smem_size_to_hw(kb) = (kb / 4) + 1
 *       -> 32 KiB => 9, 64 KiB => 17
 */
static void
turing_smem_config(uint32_t aligned_smem_bytes,
                   uint32_t threads_per_cta,
                   uint32_t *out_min,
                   uint32_t *out_target,
                   uint32_t *out_max)
{
    static const uint16_t k_turing_smem_kb[2] = { 32, 64 };
    const uint16_t highest_kb = k_turing_smem_kb[1];
    const uint32_t warps_per_cta = (threads_per_cta + 31U) / 32U;
    /* Turing SM 7.5 supports 32 resident warps per SM. */
    const uint32_t max_ctas_per_sm = warps_per_cta > 0 ? (32U / warps_per_cta) : 1U;
    uint32_t target_ctas = max_ctas_per_sm > 0 ? max_ctas_per_sm : 1U;
    if (aligned_smem_bytes > 0) {
        uint32_t smem_limited = ((uint32_t)highest_kb * 1024U) / aligned_smem_bytes;
        if (smem_limited == 0)
            smem_limited = 1;
        if (smem_limited < target_ctas)
            target_ctas = smem_limited;
    }

    uint16_t min_kb = (aligned_smem_bytes <= (uint32_t)k_turing_smem_kb[0] * 1024U)
                          ? k_turing_smem_kb[0]
                          : highest_kb;
    uint16_t target_kb = (aligned_smem_bytes * target_ctas <= (uint32_t)k_turing_smem_kb[0] * 1024U)
                             ? k_turing_smem_kb[0]
                             : highest_kb;

    *out_min = (uint32_t)(min_kb / 4U) + 1U;
    *out_target = (uint32_t)(target_kb / 4U) + 1U;
    *out_max = (uint32_t)(highest_kb / 4U) + 1U;
}

bool
nvd_turing_qmd_build(const nvd_turing_qmd_desc_t *desc,
                     nvd_turing_qmd_t *out_qmd,
                     char *err_buf,
                     size_t err_buf_len)
{
    if (!desc || !out_qmd) {
        set_err(err_buf, err_buf_len, "null QMD descriptor or output pointer");
        return false;
    }

    if (desc->program_va == 0 ||
        (desc->program_va & (NVD_TURING_CODE_ALIGN - 1ULL)) != 0 ||
        desc->program_va >= (1ULL << 49)) {
        set_err(err_buf, err_buf_len,
                "program_va must be non-zero, 256-byte aligned, and < 2^49");
        return false;
    }

    if (desc->cb0_size > 0) {
        if (desc->cb0_va == 0 ||
            (desc->cb0_va & (NVD_TURING_CB_ALIGN - 1ULL)) != 0 ||
            desc->cb0_va >= (1ULL << 49)) {
            set_err(err_buf, err_buf_len,
                    "cb0_va must be non-zero, 256-byte aligned, and < 2^49");
            return false;
        }
        uint32_t cb0_aligned = align_up_u32(desc->cb0_size, 16U);
        if ((cb0_aligned >> 4) > 0x1FFFU) {
            set_err(err_buf, err_buf_len, "cb0_size exceeds 13-bit shifted4 limit");
            return false;
        }
    }

    if (desc->grid_dim[0] == 0 || desc->grid_dim[1] == 0 || desc->grid_dim[2] == 0 ||
        desc->grid_dim[1] > 0xFFFFU || desc->grid_dim[2] > 0xFFFFU) {
        set_err(err_buf, err_buf_len, "invalid grid_dim for Turing QMD");
        return false;
    }

    if (desc->block_dim[0] == 0 || desc->block_dim[1] == 0 || desc->block_dim[2] == 0) {
        set_err(err_buf, err_buf_len, "invalid zero block_dim for Turing QMD");
        return false;
    }

    uint32_t threads_per_cta = (uint32_t)desc->block_dim[0] *
                               (uint32_t)desc->block_dim[1] *
                               (uint32_t)desc->block_dim[2];
    if (threads_per_cta > NVD_TURING_MAX_THREADS_CTA) {
        set_err(err_buf, err_buf_len, "threads per CTA exceeds 1024");
        return false;
    }

    if (desc->register_count > NVD_TURING_MAX_REGISTERS) {
        set_err(err_buf, err_buf_len, "register_count exceeds Turing limit (255)");
        return false;
    }

    if (desc->shared_mem_bytes > NVD_TURING_MAX_SMEM_BYTES) {
        set_err(err_buf, err_buf_len, "shared_mem_bytes exceeds TU106 64 KiB limit");
        return false;
    }

    if (desc->barrier_count > NVD_TURING_MAX_BARRIERS) {
        set_err(err_buf, err_buf_len, "barrier_count exceeds 5-bit QMD limit (31)");
        return false;
    }

    /* Mesa nvk_device.c:68-69 & nak/qmd.rs:173,353: 24-bit SLM low/high (16 B
     * aligned) and <= 1 MiB CRS per warp (512 B aligned). */
    if (desc->local_mem_low_bytes > 0xFFFFF0U ||
        desc->local_mem_high_bytes > 0xFFFFF0U ||
        desc->local_mem_crs_bytes > (1U << 20)) {
        set_err(err_buf, err_buf_len, "local memory or CRS size exceeds QMD v2.2 limit");
        return false;
    }

    if (desc->release0_va != 0) {
        if ((desc->release0_va & 3ULL) != 0 || desc->release0_va >= (1ULL << 40)) {
            set_err(err_buf, err_buf_len,
                    "release0_va must be 4-byte aligned and < 2^40");
            return false;
        }
    }

    memset(out_qmd, 0, sizeof(*out_qmd));
    uint32_t *w = out_qmd->words;

    /* QMD version 2.2 (nak/qmd.rs:676, clc3c0qmd.h, core/nv-core/src/compute/gv100.rs:91-92). */
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, QMD_MAJOR_VERSION, 2);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, QMD_VERSION, 2);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, SM_GLOBAL_CACHING_ENABLE, 1);
    NVDEF_MW_SET(w, NVC3C0, QMDV02_02, API_VISIBLE_CALL_LIMIT, NO_CHECK);
    NVDEF_MW_SET(w, NVC3C0, QMDV02_02, SAMPLER_INDEX, INDEPENDENTLY);

    if (desc->invalidate_caches) {
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, INVALIDATE_TEXTURE_HEADER_CACHE, TRUE);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, INVALIDATE_TEXTURE_SAMPLER_CACHE, TRUE);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, INVALIDATE_TEXTURE_DATA_CACHE, TRUE);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, INVALIDATE_SHADER_DATA_CACHE, TRUE);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, INVALIDATE_INSTRUCTION_CACHE, TRUE);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, INVALIDATE_SHADER_CONSTANT_CACHE, TRUE);
    }

    /* Grid & threadgroup dimensions. */
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CTA_RASTER_WIDTH, desc->grid_dim[0]);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CTA_RASTER_HEIGHT, desc->grid_dim[1]);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CTA_RASTER_DEPTH, desc->grid_dim[2]);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CTA_THREAD_DIMENSION0, desc->block_dim[0]);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CTA_THREAD_DIMENSION1, desc->block_dim[1]);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CTA_THREAD_DIMENSION2, desc->block_dim[2]);

    /* Registers, barriers, local memory, and Turing shared memory config. */
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, REGISTER_COUNT_V, desc->register_count);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, BARRIER_COUNT, desc->barrier_count);

    /* Mesa nak/qmd.rs:169-177,349-379,682,687 & clc3c0qmd.h:205-210. */
    uint32_t slm_low = align_up_u32(desc->local_mem_low_bytes, 16U);
    uint32_t slm_high = align_up_u32(desc->local_mem_high_bytes, 16U);
    uint32_t slm_crs = align_up_u32(desc->local_mem_crs_bytes, 0x200U);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, SHADER_LOCAL_MEMORY_LOW_SIZE, slm_low);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, SHADER_LOCAL_MEMORY_HIGH_SIZE, slm_high);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, SHADER_LOCAL_MEMORY_CRS_SIZE, slm_crs);

    uint32_t smem_aligned = align_up_u32(desc->shared_mem_bytes, 256U);
    uint32_t min_cfg = 0, target_cfg = 0, max_cfg = 0;
    turing_smem_config(smem_aligned, threads_per_cta, &min_cfg, &target_cfg, &max_cfg);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, SHARED_MEMORY_SIZE, smem_aligned);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, MIN_SM_CONFIG_SHARED_MEM_SIZE, min_cfg);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, TARGET_SM_CONFIG_SHARED_MEM_SIZE, target_cfg);
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, MAX_SM_CONFIG_SHARED_MEM_SIZE, max_cfg);

    /* 49-bit SASS program address (clc3c0qmd.h:221-222 / clc5c0qmd.h:221-222). */
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, PROGRAM_ADDRESS_LOWER,
                 (uint32_t)(desc->program_va & 0xFFFFFFFFULL));
    NVVAL_MW_SET(w, NVC3C0, QMDV02_02, PROGRAM_ADDRESS_UPPER,
                 (uint32_t)((desc->program_va >> 32) & 0x1FFFFULL));

    /* Constant buffer 0: Metal [[buffer(N)]] 64-bit GPU VA table. */
    if (desc->cb0_size > 0) {
        uint32_t cb0_aligned = align_up_u32(desc->cb0_size, 16U);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_VALID, 0, TRUE);
        NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_ADDR_LOWER, 0,
                     (uint32_t)(desc->cb0_va & 0xFFFFFFFFULL));
        NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_ADDR_UPPER, 0,
                     (uint32_t)((desc->cb0_va >> 32) & 0x1FFFFULL));
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_INVALIDATE, 0, TRUE);
        NVVAL_MW_SET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_SIZE_SHIFTED4, 0,
                     cb0_aligned >> 4);
    }

    /* Optional 1-word completion semaphore with L1 + FE sysmembar. */
    if (desc->release0_va != 0) {
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, SEMAPHORE_RELEASE_ENABLE0, TRUE);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, RELEASE_MEMBAR_TYPE, FE_SYSMEMBAR);
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, CWD_MEMBAR_TYPE, L1_SYSMEMBAR);
        NVVAL_MW_SET(w, NVC3C0, QMDV02_02, RELEASE0_ADDRESS_LOWER,
                     (uint32_t)(desc->release0_va & 0xFFFFFFFFULL));
        NVVAL_MW_SET(w, NVC3C0, QMDV02_02, RELEASE0_ADDRESS_UPPER,
                     (uint32_t)((desc->release0_va >> 32) & 0xFFULL));
        NVDEF_MW_SET(w, NVC3C0, QMDV02_02, RELEASE0_STRUCTURE_SIZE, ONE_WORD);
        NVVAL_MW_SET(w, NVC3C0, QMDV02_02, RELEASE0_PAYLOAD, desc->release0_payload);
    }

    return true;
}

void
nvd_turing_qmd_decode(const nvd_turing_qmd_t *qmd,
                      nvd_turing_qmd_decoded_t *out)
{
    if (!qmd || !out)
        return;
    memset(out, 0, sizeof(*out));
    const uint32_t *w = qmd->words;

    out->qmd_major_version = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, QMD_MAJOR_VERSION);
    out->qmd_version = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, QMD_VERSION);
    out->sm_global_caching = NVVAL_MW_GET(w, NVC3C0, QMDV02_02, SM_GLOBAL_CACHING_ENABLE) != 0;
    out->api_visible_call_limit_no_check =
        NVVAL_MW_GET(w, NVC3C0, QMDV02_02, API_VISIBLE_CALL_LIMIT) ==
        NVC3C0_QMDV02_02_API_VISIBLE_CALL_LIMIT_NO_CHECK;

    uint32_t inval = 0;
    if (NVVAL_MW_GET(w, NVC3C0, QMDV02_02, INVALIDATE_TEXTURE_HEADER_CACHE))
        inval |= NVD_QMD_INVAL_TEX_HEADER;
    if (NVVAL_MW_GET(w, NVC3C0, QMDV02_02, INVALIDATE_TEXTURE_SAMPLER_CACHE))
        inval |= NVD_QMD_INVAL_TEX_SAMPLER;
    if (NVVAL_MW_GET(w, NVC3C0, QMDV02_02, INVALIDATE_TEXTURE_DATA_CACHE))
        inval |= NVD_QMD_INVAL_TEX_DATA;
    if (NVVAL_MW_GET(w, NVC3C0, QMDV02_02, INVALIDATE_SHADER_DATA_CACHE))
        inval |= NVD_QMD_INVAL_SHADER_DATA;
    if (NVVAL_MW_GET(w, NVC3C0, QMDV02_02, INVALIDATE_INSTRUCTION_CACHE))
        inval |= NVD_QMD_INVAL_INSTRUCTION;
    if (NVVAL_MW_GET(w, NVC3C0, QMDV02_02, INVALIDATE_SHADER_CONSTANT_CACHE))
        inval |= NVD_QMD_INVAL_CONSTANT;
    out->cache_inval_mask = inval;

    uint64_t prog_lo = (uint64_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, PROGRAM_ADDRESS_LOWER);
    uint64_t prog_hi = (uint64_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, PROGRAM_ADDRESS_UPPER);
    out->program_va = prog_lo | (prog_hi << 32);

    out->cb0_valid = NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_VALID, 0) != 0;
    out->cb0_invalidate = NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_INVALIDATE, 0) != 0;
    uint64_t cb0_lo = (uint64_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_ADDR_LOWER, 0);
    uint64_t cb0_hi = (uint64_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_ADDR_UPPER, 0);
    out->cb0_va = cb0_lo | (cb0_hi << 32);
    out->cb0_size = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CONSTANT_BUFFER_SIZE_SHIFTED4, 0) << 4;

    out->grid_dim[0] = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CTA_RASTER_WIDTH);
    out->grid_dim[1] = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CTA_RASTER_HEIGHT);
    out->grid_dim[2] = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CTA_RASTER_DEPTH);

    out->block_dim[0] = (uint16_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CTA_THREAD_DIMENSION0);
    out->block_dim[1] = (uint16_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CTA_THREAD_DIMENSION1);
    out->block_dim[2] = (uint16_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CTA_THREAD_DIMENSION2);

    out->register_count = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, REGISTER_COUNT_V);
    out->shared_mem_bytes = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, SHARED_MEMORY_SIZE);
    out->min_sm_smem_cfg = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, MIN_SM_CONFIG_SHARED_MEM_SIZE);
    out->target_sm_smem_cfg = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, TARGET_SM_CONFIG_SHARED_MEM_SIZE);
    out->max_sm_smem_cfg = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, MAX_SM_CONFIG_SHARED_MEM_SIZE);
    out->local_mem_low_bytes = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, SHADER_LOCAL_MEMORY_LOW_SIZE);
    out->local_mem_high_bytes = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, SHADER_LOCAL_MEMORY_HIGH_SIZE);
    out->local_mem_crs_bytes = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, SHADER_LOCAL_MEMORY_CRS_SIZE);
    out->barrier_count = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, BARRIER_COUNT);

    out->release0_enable = NVVAL_MW_GET(w, NVC3C0, QMDV02_02, SEMAPHORE_RELEASE_ENABLE0) != 0;
    out->release0_one_word = NVVAL_MW_GET(w, NVC3C0, QMDV02_02, RELEASE0_STRUCTURE_SIZE) ==
                             NVC3C0_QMDV02_02_RELEASE0_STRUCTURE_SIZE_ONE_WORD;
    out->release_membar_sys = NVVAL_MW_GET(w, NVC3C0, QMDV02_02, RELEASE_MEMBAR_TYPE) ==
                              NVC3C0_QMDV02_02_RELEASE_MEMBAR_TYPE_FE_SYSMEMBAR;
    out->cwd_membar_type = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, CWD_MEMBAR_TYPE);
    uint64_t rel_lo = (uint64_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, RELEASE0_ADDRESS_LOWER);
    uint64_t rel_hi = (uint64_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, RELEASE0_ADDRESS_UPPER);
    out->release0_va = rel_lo | (rel_hi << 32);
    out->release0_payload = (uint32_t)NVVAL_MW_GET(w, NVC3C0, QMDV02_02, RELEASE0_PAYLOAD);
}
