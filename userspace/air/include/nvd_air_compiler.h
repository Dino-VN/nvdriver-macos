/* SPDX-License-Identifier: MIT
 *
 * Reusable C API for compiling Apple AIR bitcode shaders directly
 * through Mesa NIR + NAK into Turing SM 75 SASS.
 */

#ifndef NVD_AIR_COMPILER_H
#define NVD_AIR_COMPILER_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct nvd_air_compile_opts {
    /* Zeros use AIR requirements or 64x1x1 within the AIR thread limit. */
    uint32_t workgroup_size[3];
    /* If true, populate result->nak_asm with NAK's assembly/IR dump. */
    bool want_nak_asm;
    /* If true, print lowered Mesa NIR to stderr (for CLI debugging). */
    bool dump_nir;
} nvd_air_compile_opts_t;

/* Bind each texture and sampler independently at pool index 1 + Metal slot.
 * The bound sampler controls normalized vs pixel coordinates. */
#define NVD_AIR_TEXTURE_SLOTS 16U
#define NVD_AIR_SAMPLER_SLOTS 16U
#define NVD_AIR_SAMPLE_POOL_INDEX 1U

typedef struct nvd_air_compile_result {
    uint8_t *sass_code;            /* Heap-allocated raw SM 75 SASS bytes */
    uint32_t sass_size;            /* Byte length of sass_code (multiple of 16) */
    uint32_t sm_version;           /* Target SM (75 for Turing TU106) */
    uint32_t num_instrs;           /* Number of SASS instructions */
    uint32_t num_gprs;             /* Hardware GPR count */
    uint32_t smem_bytes;           /* Workgroup shared memory size in bytes */
    uint32_t num_barriers;         /* Number of control barriers */
    uint32_t workgroup_size[3];    /* Compiled local workgroup dimensions */
    uint32_t buffer_binding_mask;  /* Bitmask of [[buffer(b)]] indices (b < 32) */
    bool samples_texture_0;       /* Sample or fetch from texture(0), excludes stores and queries. */
    char *nak_asm;                 /* Optional heap-allocated NAK IR dump (NULL if not requested) */
} nvd_air_compile_result_t;

/* Compile an Apple AIR bitcode blob (0x0B17C0DE wrapper or raw BC\xC0\xDE)
 * for compute kernel `entry_name` (or the first kernel if entry_name is NULL)
 * into Turing SM 75 SASS.
 *
 * Thread-safe. Returns true on success and populates *out_result (free with
 * nvd_air_compile_result_free). On failure, returns false and writes a
 * human-readable message into err_buf (if non-NULL).
 */
bool nvd_air_compile_compute_sm75(const uint8_t *air_bytes,
                                  size_t air_len,
                                  const char *entry_name,
                                  const nvd_air_compile_opts_t *opts,
                                  nvd_air_compile_result_t *out_result,
                                  char *err_buf,
                                  size_t err_buf_len);

typedef struct nvd_air_threadgroup_memory {
    const uint32_t *lengths;       /* Allocation bytes indexed by [[threadgroup(N)]] */
    size_t count;
} nvd_air_threadgroup_memory_t;

typedef struct nvd_air_function_constant {
    uint32_t index;                /* Metal [[function_constant(index)]] */
    const uint8_t *data;           /* Raw little-endian constant value bytes */
    uint32_t byte_size;
} nvd_air_function_constant_t;

typedef struct nvd_air_linked_function {
    const char *name;              /* Visible name referenced by caller (without .MTL_VISIBLE_FN_REF) */
    const char *symbol;            /* Optional symbol name in bitcode (NULL => match name) */
    const uint8_t *bitcode;        /* AIR bitcode buffer (0x0B17C0DE wrapper or raw BC\xC0\xDE) */
    size_t bitcode_len;
    const nvd_air_function_constant_t *function_constants;
    size_t function_constant_count;
} nvd_air_linked_function_t;

typedef struct nvd_air_specialize_opts {
    const nvd_air_function_constant_t *function_constants;
    size_t function_constant_count;
    const nvd_air_linked_function_t *linked_functions;
    size_t linked_function_count;
} nvd_air_specialize_opts_t;

/* Compile with caller-supplied lengths for dynamic threadgroup pointers.
 * Pass NULL for threadgroup if the shader has no dynamic allocations.
 * out_scratch_bytes receives the private memory requirement per thread.
 * A shader that requires private memory needs this output to be provided.
 */
bool nvd_air_compile_compute_sm75_with_memory(
    const uint8_t *air_bytes, size_t air_len, const char *entry_name,
    const nvd_air_compile_opts_t *opts, const nvd_air_threadgroup_memory_t *threadgroup,
    nvd_air_compile_result_t *out_result, uint32_t *out_scratch_bytes,
    char *err_buf, size_t err_buf_len);

/* Compile a compute kernel with optional function-constant specialization,
 * linked visible functions (MTLComputePipelineDescriptor.linkedFunctions),
 * and dynamic threadgroup memory lengths. */
bool nvd_air_compile_compute_sm75_specialized(
    const uint8_t *air_bytes, size_t air_len, const char *entry_name,
    const nvd_air_compile_opts_t *opts, const nvd_air_threadgroup_memory_t *threadgroup,
    const nvd_air_specialize_opts_t *specialize,
    nvd_air_compile_result_t *out_result, uint32_t *out_scratch_bytes,
    char *err_buf, size_t err_buf_len);

/* Free heap-allocated fields inside a compile result and zero the struct. */
void nvd_air_compile_result_free(nvd_air_compile_result_t *res);

/* Stage is 1=vertex or 2=fragment. The header is Mesa nak_shader_info::hdr
 * (SPHv4 on SM75). Free the embedded code with nvd_air_compile_result_free. */
typedef struct nvd_air_graphics_result {
    nvd_air_compile_result_t code;
    uint32_t header[32];
} nvd_air_graphics_result_t;
bool nvd_air_compile_graphics_sm75(const uint8_t *air_bytes, size_t air_len,
    const char *entry_name, uint32_t stage, nvd_air_graphics_result_t *out_result,
    char *err_buf, size_t err_buf_len);

/* Vertex reflection indexed by [[attribute(i)]], independent of [[buffer(b)]].
 * attributes[0] is the required mask, attributes[1] its float/half subset. */
bool nvd_air_compile_vertex_sm75(const uint8_t *bytes, size_t len, const char *entry,
    nvd_air_graphics_result_t *out, uint32_t attributes[2], char *err, size_t err_len);

/* Optional NIR and NAK diagnostics. Workgroup dimensions are ignored. */
bool nvd_air_compile_graphics_sm75_with_options(const uint8_t *air_bytes,
    size_t air_len, const char *entry_name, uint32_t stage,
    const nvd_air_compile_opts_t *opts, nvd_air_graphics_result_t *out_result,
    char *err_buf, size_t err_buf_len);

#ifdef __cplusplus
}
#endif

#endif /* NVD_AIR_COMPILER_H */
