/* SPDX-License-Identifier: MIT
 * Offline C ABI regressions using captured bitcode. Run bridge/build.sh --test-air.
 */
#include "nvd_air_compiler.h"
#include "nvd_air.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint8_t *
capture(const char *root, const char *file, size_t *len)
{
    char path[4096];
    int n = snprintf(path, sizeof(path), "%s/%s.air", root, file);
    assert(n > 0 && (size_t)n < sizeof(path));
    FILE *f = fopen(path, "rb");
    if (!f) {
        perror(path);
        exit(EXIT_FAILURE);
    }
    assert(fseek(f, 0, SEEK_END) == 0);
    long size = ftell(f);
    assert(size > 0);
    rewind(f);
    *len = (size_t)size;
    uint8_t *bytes = malloc(*len);
    assert(bytes && fread(bytes, 1, *len, f) == *len);
    fclose(f);
    return bytes;
}

static void
check_and_free(nvd_air_compile_result_t *out, uint32_t mask)
{
    assert(out->sm_version == 75 && out->sass_code && out->sass_size);
    assert(out->num_instrs && out->sass_size % 16 == 0 && out->num_gprs);
    assert(out->buffer_binding_mask == mask);
    nvd_air_compile_result_free(out);
    assert(!out->sass_code && !out->nak_asm && !out->sass_size);
    nvd_air_compile_result_free(out);
}

int
main(int argc, char **argv)
{
    assert(argc == 2 || argc == 3);
    char air_dir_buf[4096];
    const char *air_dir;
    if (argc == 3) {
        air_dir = argv[2];
    } else {
        int n = snprintf(air_dir_buf, sizeof(air_dir_buf), "%s/air", argv[1]);
        assert(n > 0 && (size_t)n < sizeof(air_dir_buf));
        air_dir = air_dir_buf;
    }
    char err[512] = {0};
    size_t len;
    uint8_t *air = capture(argv[1], "air-tests/vec_add", &len);
    nvd_air_compile_result_t out;
    nvd_air_compile_opts_t opts = {.workgroup_size = {8, 4, 0}, .want_nak_asm = true};
    assert(nvd_air_compile_compute_sm75(air, len, "vec_add", &opts, &out, err, sizeof(err)));
    assert(out.workgroup_size[0] == 8 && out.workgroup_size[1] == 4 && out.workgroup_size[2] == 1);
    assert(out.nak_asm && strstr(out.nak_asm, "fadd") && !out.samples_texture_0);
    check_and_free(&out, 7);
    opts.workgroup_size[0] = 1025;
    assert(!nvd_air_compile_compute_sm75(air, len, NULL, &opts, &out, err, sizeof(err)));
    assert(!out.sass_code && strstr(err, "workgroup"));
    assert(!nvd_air_compile_compute_sm75(air, len, "missing", NULL, &out, err, sizeof(err)));
    assert(strstr(err, "not found"));
    free(air);

    air = capture(argv[1], "air-tests/threadgroup_args", &len);
    uint32_t lengths[] = {260, 0, 1024}, scratch;
    nvd_air_threadgroup_memory_t tg = {lengths, 1};
    assert(!nvd_air_compile_compute_sm75_with_memory(air, len, NULL, NULL, &tg,
                                                    &out, &scratch, err, sizeof(err)));
    assert(!scratch && !out.sass_code && strstr(err, "[[threadgroup(2)]]"));
    tg.count = 3;
    assert(nvd_air_compile_compute_sm75_with_memory(air, len, NULL, NULL, &tg,
                                                   &out, &scratch, err, sizeof(err)));
    assert(!scratch && out.smem_bytes == 1296 && out.num_barriers);
    check_and_free(&out, 3);
    free(air);

    air = capture(argv[1], "air-tests/local_array", &len);
    assert(!nvd_air_compile_compute_sm75(air, len, NULL, NULL, &out, err, sizeof(err)));
    assert(strstr(err, "scratch") && !out.sass_code);
    assert(nvd_air_compile_compute_sm75_with_memory(air, len, NULL, NULL, NULL,
                                                   &out, &scratch, err, sizeof(err)));
    assert(scratch == 32);
    check_and_free(&out, 3);
    free(air);

    const char *graphics[] = {"vs_main", "vs_user", "vs_vid", "fs_main", "fs_user", "fs_mrt_depth"};
    for (unsigned i = 0; i < sizeof(graphics) / sizeof(*graphics); i++) {
        char file[64];
        snprintf(file, sizeof(file), "air-3d-probe/%s", graphics[i]);
        air = capture(argv[1], file, &len);
        uint32_t stage = graphics[i][0] == 'v' ? 1 : 2;
        nvd_air_graphics_result_t g;
        assert(!nvd_air_compile_graphics_sm75(air, len, NULL, 3 - stage, &g, err, sizeof(err)));
        assert(!g.code.sass_code && !g.header[0] && strstr(err, "stage"));
        assert(nvd_air_compile_graphics_sm75(air, len, graphics[i], stage, &g, err, sizeof(err)));
        assert(g.header[0] && !g.code.nak_asm && g.code.samples_texture_0 == (stage == 2));
        check_and_free(&g.code, strstr(graphics[i], "_main") ? 1 : 0);
        free(air);
    }
    opts = (nvd_air_compile_opts_t){.want_nak_asm = true};
    air = capture(air_dir, "texture_compute", &len);
    assert(nvd_air_compile_compute_sm75(air, len, NULL, &opts, &out, err, sizeof(err)));
    assert(!out.samples_texture_0 && out.nak_asm);
    assert(strstr(out.nak_asm, "txq.rg") && strstr(out.nak_asm, "tld.2d"));
    assert(strstr(out.nak_asm, "tex.2d.lz") && strstr(out.nak_asm, "tex.2d.ll"));
    assert(strstr(out.nak_asm, "sust.") && strstr(out.nak_asm, "0x1000002") &&
           strstr(out.nak_asm, "0x400010"));
    check_and_free(&out, 0);
    free(air);

    air = capture(air_dir, "vertex_fetch", &len);
    nvd_air_graphics_result_t g;
    uint32_t attrs[2];
    assert(nvd_air_compile_vertex_sm75(air, len, "vertex_fetch", &g, attrs, err, sizeof(err)));
    assert(attrs[0] == ((1u << 3) | (1u << 7)) && attrs[1] == attrs[0]);
    assert(g.header[0]);
    check_and_free(&g.code, 0);
    assert(nvd_air_compile_graphics_sm75_with_options(air, len, NULL, 1, &opts, &g, err, sizeof(err)));
    // Mesa nak_private.h maps generic slots 3 and 7 to 0x80 + 16 * slot.
    assert(g.code.nak_asm && strstr(g.code.nak_asm, "ald a[0xb0]") && strstr(g.code.nak_asm, "ald a[0xf0]"));
    check_and_free(&g.code, 0);
    free(air);
    puts("PASS: SM75 stage_in float4 and half2 at attributes 3 and 7");

    air = capture(air_dir, "texture_fragment", &len);
    assert(nvd_air_compile_graphics_sm75_with_options(air, len, NULL, 2, &opts,
                                                       &g, err, sizeof(err)));
    assert(!g.code.samples_texture_0 && g.code.nak_asm && g.header[0]);
    assert(strstr(g.code.nak_asm, "txq.rg") && strstr(g.code.nak_asm, "tex.2d."));
    assert(strstr(g.code.nak_asm, "0x300008") && strstr(g.code.nak_asm, "0xd00004"));
    check_and_free(&g.code, 0);
    free(air);
    air = capture(air_dir, "switch_fragment", &len);
    nvd_air_module_t *mod = nvd_air_parse(air, len, err, sizeof(err));
    assert(mod);
    uint32_t last = nvd_air_block_instr_count(mod, 0, 0) - 1;
    nvd_air_instr_t term;
    assert(nvd_air_block_instr(mod, 0, 0, last, &term));
    assert(term.opcode == NVD_AIR_OP_SWITCH && term.num_operands == 1 && term.subop == 5);
    uint64_t key;
    const uint64_t keys[] = {0, 2, 7, 42, 255};
    uint32_t dest, seen = 0;
    for (uint32_t i = 0; i < term.subop; i++) {
        assert(nvd_air_switch_case(mod, 0, 0, last, i, &key, &dest));
        assert(dest < nvd_air_kernel_block_count(mod, 0) && dest != term.true_bb);
        for (unsigned j = 0; j < sizeof(keys) / sizeof(*keys); j++)
            if (key == keys[j])
                seen |= 1u << j;
    }
    assert(seen == 31 && !nvd_air_switch_case(mod, 0, 0, last, term.subop, &key, &dest));
    nvd_air_free(mod);
    assert(nvd_air_compile_graphics_sm75_with_options(air, len, "switch_fragment", 2, &opts,
                                                       &g, err, sizeof(err)));
    assert(g.header[0] && g.code.nak_asm && strstr(g.code.nak_asm, "isetp"));
    printf("PASS: switch_fragment (%zu bytes, %u instructions)\n",
           (size_t)g.code.sass_size, g.code.num_instrs);
    check_and_free(&g.code, 1);
    free(air);

    const char *builtins[] = {"builtin_fragment", "builtin_math", "builtin_pack", "builtin_half"};
    for (unsigned i = 0; i < sizeof(builtins) / sizeof(*builtins); i++) {
        air = capture(air_dir, builtins[i], &len);
        if (!nvd_air_compile_graphics_sm75_with_options(air, len, builtins[i], 2, &opts,
                                                        &g, err, sizeof(err))) {
            fprintf(stderr, "%s failed: %s\n", builtins[i], err);
            return EXIT_FAILURE;
        }
        assert(g.header[0] && g.code.nak_asm);
        if (!strcmp(builtins[i], "builtin_fragment")) {
            assert(strstr(g.code.nak_asm, "kill"));
            assert(strstr(g.code.nak_asm, "shfl.bfly"));
        }
        printf("PASS: %s (%zu bytes)\n", builtins[i], (size_t)g.code.sass_size);
        check_and_free(&g.code, 0);
        free(air);
    }

    /* MSL 3.2 compute, fragment, bindless, and mesh/object regression suite. */
    air = capture(air_dir, "msl32_simd_quad", &len);
    assert(nvd_air_compile_compute_sm75(air, len, "msl32_simd_quad", &opts, &out, err, sizeof(err)));
    assert(out.nak_asm && strstr(out.nak_asm, "shfl.idx") && strstr(out.nak_asm, "shfl.bfly"));
    assert(strstr(out.nak_asm, "shfl.down") && strstr(out.nak_asm, "shfl.up"));
    assert(strstr(out.nak_asm, "vote."));
    printf("PASS: msl32_simd_quad (%zu bytes, %u instructions)\n",
           (size_t)out.sass_size, out.num_instrs);
    check_and_free(&out, 3);
    free(air);

    air = capture(air_dir, "msl32_atomics", &len);
    assert(nvd_air_compile_compute_sm75_with_memory(air, len, "msl32_atomics", &opts, NULL,
                                                    &out, &scratch, err, sizeof(err)));
    assert(out.nak_asm && strstr(out.nak_asm, "atom.add.u32.global"));
    assert(strstr(out.nak_asm, "atom.add.f32.global") && strstr(out.nak_asm, "atom.cmpexch.u32.global"));
    assert(strstr(out.nak_asm, "atom.min.u64.global") && strstr(out.nak_asm, "atom.add.u32.shared"));
    assert(strstr(out.nak_asm, "bar.sync") && out.smem_bytes >= 4);
    printf("PASS: msl32_atomics (%zu bytes, %u instructions, %u B shared)\n",
           (size_t)out.sass_size, out.num_instrs, out.smem_bytes);
    check_and_free(&out, 31);
    free(air);

    air = capture(air_dir, "msl32_bf16_math", &len);
    assert(nvd_air_compile_compute_sm75(air, len, "msl32_bf16_math", &opts, &out, err, sizeof(err)));
    assert(out.nak_asm && strstr(out.nak_asm, "mufu.sin.f16") && strstr(out.nak_asm, "hfma2"));
    assert(strstr(out.nak_asm, "popc") && strstr(out.nak_asm, "brev") && strstr(out.nak_asm, "flo."));
    printf("PASS: msl32_bf16_math (%zu bytes, %u instructions)\n",
           (size_t)out.sass_size, out.num_instrs);
    check_and_free(&out, 63);
    free(air);

    air = capture(air_dir, "msl32_textures_bindless", &len);
    assert(nvd_air_compile_compute_sm75(air, len, "msl32_textures_bindless", &opts, &out, err, sizeof(err)));
    assert(out.nak_asm && strstr(out.nak_asm, "tex.a2d.lz") && strstr(out.nak_asm, "tex.3d.lz"));
    assert(strstr(out.nak_asm, "tex.cube.lz") && strstr(out.nak_asm, "tex.2d.lz.dc"));
    assert(strstr(out.nak_asm, "tld4.") && strstr(out.nak_asm, "tld.2d.lz.ms"));
    assert(strstr(out.nak_asm, "sust.") && strstr(out.nak_asm, "txq."));
    printf("PASS: msl32_textures_bindless (%zu bytes, %u instructions)\n",
           (size_t)out.sass_size, out.num_instrs);
    check_and_free(&out, 3);
    free(air);

    air = capture(air_dir, "msl32_frag_lod", &len);
    assert(nvd_air_compile_graphics_sm75_with_options(air, len, "msl32_frag_lod", 2, &opts,
                                                       &g, err, sizeof(err)));
    assert(g.header[0] && g.code.nak_asm && strstr(g.code.nak_asm, "tmml.lod.2d"));
    assert(strstr(g.code.nak_asm, "tld4.") && strstr(g.code.nak_asm, "tex.2d.dc"));
    printf("PASS: msl32_frag_lod (%zu bytes, %u instructions)\n",
           (size_t)g.code.sass_size, g.code.num_instrs);
    check_and_free(&g.code, 0);
    free(air);

    air = capture(air_dir, "msl32_object", &len);
    mod = nvd_air_parse(air, len, err, sizeof(err));
    assert(mod && nvd_air_kernel_count(mod) == 1);
    assert(nvd_air_shader_stage(mod, 0) == NVD_AIR_STAGE_OBJECT);
    nvd_air_arg_info_t obj_arg0, obj_arg1;
    assert(nvd_air_kernel_arg_info(mod, 0, 0, &obj_arg0) && obj_arg0.kind == NVD_AIR_ARG_OBJECT_PAYLOAD);
    assert(nvd_air_kernel_arg_info(mod, 0, 1, &obj_arg1) && obj_arg1.kind == NVD_AIR_ARG_MESH_GRID_PROPERTIES);
    nvd_air_free(mod);
    free(air);
    puts("PASS: msl32_object AIR entry & payload/mesh_grid_properties metadata");

    air = capture(air_dir, "msl32_mesh", &len);
    mod = nvd_air_parse(air, len, err, sizeof(err));
    assert(mod && nvd_air_kernel_count(mod) == 1);
    assert(nvd_air_shader_stage(mod, 0) == NVD_AIR_STAGE_MESH);
    nvd_air_arg_info_t mesh_arg0, mesh_arg1;
    assert(nvd_air_kernel_arg_info(mod, 0, 0, &mesh_arg0) && mesh_arg0.kind == NVD_AIR_ARG_MESH);
    assert(nvd_air_kernel_arg_info(mod, 0, 1, &mesh_arg1) && mesh_arg1.kind == NVD_AIR_ARG_OBJECT_PAYLOAD);
    nvd_air_free(mod);
    free(air);
    puts("PASS: msl32_mesh AIR entry & meshlet/payload metadata");

    puts("PASS: compute, memory, graphics, multi-texture bindings, MSL 3.2, errors and result ownership");
    return 0;
}
