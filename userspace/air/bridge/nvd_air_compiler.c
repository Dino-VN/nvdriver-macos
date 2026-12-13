/* SPDX-License-Identifier: MIT
 * Public C entry points. The Rust compiler owns all AIR, Mesa and result
 * allocations. Keep these wrappers in libnvd_air_compiler.a for existing clients.
 */
#include "nvd_air_compiler.h"
#include <stdio.h>
#include <string.h>

/* src/ffi.rs, stage numbers from nvd_air_shader_stage. */
extern bool nvd_air_rust_compile(const uint8_t *, size_t, const char *, uint32_t,
    const nvd_air_compile_opts_t *, const nvd_air_threadgroup_memory_t *,
    const nvd_air_specialize_opts_t *,
    nvd_air_compile_result_t *, uint32_t *, uint32_t *, uint32_t *, char *, size_t);

bool
nvd_air_compile_compute_sm75_specialized(
    const uint8_t *bytes, size_t len, const char *entry,
    const nvd_air_compile_opts_t *opts, const nvd_air_threadgroup_memory_t *threadgroup,
    const nvd_air_specialize_opts_t *specialize,
    nvd_air_compile_result_t *out, uint32_t *scratch, char *err, size_t err_len)
{
    return nvd_air_rust_compile(bytes, len, entry, 0, opts, threadgroup, specialize,
                                out, scratch, NULL, NULL, err, err_len);
}

bool
nvd_air_compile_compute_sm75_with_memory(
    const uint8_t *bytes, size_t len, const char *entry,
    const nvd_air_compile_opts_t *opts, const nvd_air_threadgroup_memory_t *threadgroup,
    nvd_air_compile_result_t *out, uint32_t *scratch, char *err, size_t err_len)
{
    return nvd_air_rust_compile(bytes, len, entry, 0, opts, threadgroup, NULL,
                                out, scratch, NULL, NULL, err, err_len);
}

bool
nvd_air_compile_compute_sm75(const uint8_t *bytes, size_t len, const char *entry,
    const nvd_air_compile_opts_t *opts, nvd_air_compile_result_t *out,
    char *err, size_t err_len)
{
    return nvd_air_compile_compute_sm75_with_memory(bytes, len, entry, opts,
                                                   NULL, out, NULL, err, err_len);
}

bool
nvd_air_compile_graphics_sm75_with_options(const uint8_t *bytes, size_t len,
    const char *entry, uint32_t stage, const nvd_air_compile_opts_t *opts,
    nvd_air_graphics_result_t *out, char *err, size_t err_len)
{
    if (out)
        memset(out, 0, sizeof(*out));
    if (!out || (stage != 1 && stage != 2)) {
        if (err && err_len)
            snprintf(err, err_len, "%s", out ? "graphics stage must be vertex (1) or fragment (2)"
                                              : "out_result is NULL");
        return false;
    }
    return nvd_air_rust_compile(bytes, len, entry, stage, opts, NULL, NULL,
                                &out->code, NULL, out->header, NULL, err, err_len);
}

bool
nvd_air_compile_vertex_sm75(const uint8_t *bytes, size_t len, const char *entry,
    nvd_air_graphics_result_t *out, uint32_t attributes[2], char *err, size_t err_len)
{
    if (!out || !attributes) return false;
    memset(out, 0, sizeof(*out));
    attributes[0] = attributes[1] = 0;
    return nvd_air_rust_compile(bytes, len, entry, 1, NULL, NULL, NULL,
                                &out->code, NULL, out->header, attributes, err, err_len);
}

bool
nvd_air_compile_graphics_sm75(const uint8_t *bytes, size_t len, const char *entry,
    uint32_t stage, nvd_air_graphics_result_t *out, char *err, size_t err_len)
{
    return nvd_air_compile_graphics_sm75_with_options(bytes, len, entry, stage,
                                                      NULL, out, err, err_len);
}
