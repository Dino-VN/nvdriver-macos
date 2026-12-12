/* SPDX-License-Identifier: MIT
 *
 * nvd-air2sass: CLI wrapper around libnvd_air_compiler.a (Apple AIR -> Mesa NIR
 * -> NAK -> Turing SM 75 SASS).
 */

#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "nvd_air.h"
#include "nvd_air_compiler.h"

static uint8_t *
read_file_all(const char *path, size_t *out_len)
{
   FILE *f = fopen(path, "rb");
   if (!f) {
      fprintf(stderr, "%s: %s\n", path, strerror(errno));
      return NULL;
   }
   if (fseek(f, 0, SEEK_END) != 0) {
      fclose(f);
      return NULL;
   }
   long sz = ftell(f);
   if (sz <= 0 || fseek(f, 0, SEEK_SET) != 0) {
      fprintf(stderr, "%s: empty or unreadable file\n", path);
      fclose(f);
      return NULL;
   }
   uint8_t *buf = malloc((size_t)sz);
   if (!buf) {
      fclose(f);
      return NULL;
   }
   if (fread(buf, 1, (size_t)sz, f) != (size_t)sz) {
      fprintf(stderr, "%s: short read\n", path);
      free(buf);
      fclose(f);
      return NULL;
   }
   fclose(f);
   *out_len = (size_t)sz;
   return buf;
}

static bool
parse_threadgroup_length(const char *arg, uint32_t *lengths, size_t count)
{
   char *end;
   errno = 0;
   unsigned long index = strtoul(arg, &end, 10);
   if (errno || end == arg || *end != ':' || index >= count || lengths[index])
      return false;

   const char *size_arg = end + 1;
   unsigned long bytes = strtoul(size_arg, &end, 10);
   if (errno || end == size_arg || *end || !bytes || bytes > UINT32_MAX)
      return false;
   lengths[index] = (uint32_t)bytes;
   return true;
}

static bool
write_sass(const char *path, const uint8_t *code, uint32_t code_size)
{
   FILE *f = fopen(path, "wb");
   if (!f) {
      fprintf(stderr, "%s: %s\n", path, strerror(errno));
      return false;
   }
   bool ok = fwrite(code, 1, code_size, f) == code_size;
   if (fclose(f) != 0 || !ok) {
      fprintf(stderr, "%s: failed to write SASS binary\n", path);
      return false;
   }
   return true;
}

int
main(int argc, char **argv)
{
   const char *in_path = NULL;
   const char *out_path = NULL;
   const char *entry_name = NULL;
   bool dump_air = false;
   bool dump_nir = false;
   uint32_t threadgroup_lengths[32] = {0};
   const nvd_air_threadgroup_memory_t threadgroup = {
      .lengths = threadgroup_lengths,
      .count = sizeof(threadgroup_lengths) / sizeof(threadgroup_lengths[0]),
   };
   const char threadgroup_opt[] = "--threadgroup-bytes=";

   for (int i = 1; i < argc; i++) {
      if (strcmp(argv[i], "--dump-air") == 0) {
         dump_air = true;
      } else if (strcmp(argv[i], "--dump-nir") == 0) {
         dump_nir = true;
      } else if (strncmp(argv[i], threadgroup_opt, sizeof(threadgroup_opt) - 1) == 0) {
         if (!parse_threadgroup_length(argv[i] + sizeof(threadgroup_opt) - 1,
                                       threadgroup_lengths, threadgroup.count)) {
            fprintf(stderr, "Invalid threadgroup allocation: %s\n", argv[i]);
            return EXIT_FAILURE;
         }
      } else if (!in_path) {
         in_path = argv[i];
      } else if (!out_path) {
         out_path = argv[i];
      } else if (!entry_name) {
         entry_name = argv[i];
      } else {
         fprintf(stderr, "Unexpected argument: %s\n", argv[i]);
         return EXIT_FAILURE;
      }
   }

   if (!in_path || !out_path) {
      fprintf(stderr,
              "Usage: %s INPUT.air OUTPUT.sass [KERNEL_NAME] [--dump-air] [--dump-nir] "
              "[--threadgroup-bytes=INDEX:SIZE ...]\n",
              argv[0]);
      return EXIT_FAILURE;
   }

   size_t air_len = 0;
   uint8_t *air_bytes = read_file_all(in_path, &air_len);
   if (!air_bytes)
      return EXIT_FAILURE;

   /* Print parsed AIR metadata (and optional IR dump) for CLI inspection. */
   char err_buf[256] = {0};
   nvd_air_module_t *mod = nvd_air_parse(air_bytes, air_len, err_buf, sizeof(err_buf));
   if (!mod) {
      fprintf(stderr, "%s: AIR parse error: %s\n", in_path, err_buf);
      free(air_bytes);
      return EXIT_FAILURE;
   }

   if (dump_air) {
      char *ir_text = nvd_air_dump_ir(mod);
      if (ir_text) {
         fprintf(stderr, "=== Parsed AIR IR ===\n%s=====================\n", ir_text);
         nvd_air_free_string(ir_text);
      }
   }

   uint32_t kcount = nvd_air_kernel_count(mod);
   if (kcount == 0) {
      fprintf(stderr, "%s: no !air.kernel entries found\n", in_path);
      nvd_air_free(mod);
      free(air_bytes);
      return EXIT_FAILURE;
   }

   int kidx = 0;
   if (entry_name) {
      kidx = nvd_air_find_kernel(mod, entry_name);
      if (kidx < 0) {
         fprintf(stderr, "%s: kernel '%s' not found\n", in_path, entry_name);
         nvd_air_free(mod);
         free(air_bytes);
         return EXIT_FAILURE;
      }
   }

   const char *kname = nvd_air_kernel_name(mod, (uint32_t)kidx);
   fprintf(stderr, "AIR kernel '%s' (triple=%s, args=%u, blocks=%u)\n",
           kname, nvd_air_target_triple(mod),
           nvd_air_kernel_arg_count(mod, (uint32_t)kidx),
           nvd_air_kernel_block_count(mod, (uint32_t)kidx));

   uint32_t n_args = nvd_air_kernel_arg_count(mod, (uint32_t)kidx);
   for (uint32_t a = 0; a < n_args; a++) {
      nvd_air_arg_info_t arg;
      if (nvd_air_kernel_arg_info(mod, (uint32_t)kidx, a, &arg)) {
         if (arg.kind == NVD_AIR_ARG_BUFFER && arg.type.addr_space == 3) {
            fprintf(stderr, "  arg[%u] '%s' (%s): [[threadgroup(%u)]] addrspace=3\n",
                    arg.arg_index, arg.name, arg.type_name, arg.buffer_index);
         } else if (arg.kind == NVD_AIR_ARG_BUFFER) {
            fprintf(stderr, "  arg[%u] '%s' (%s): [[buffer(%u)]] addrspace=%u access=%u\n",
                    arg.arg_index, arg.name, arg.type_name,
                    arg.buffer_index, arg.address_space, arg.access);
         } else if (arg.kind == NVD_AIR_ARG_TEXTURE || arg.kind == NVD_AIR_ARG_SAMPLER) {
            fprintf(stderr, "  arg[%u] '%s' (%s): [[%s(%u)]]\n",
                    arg.arg_index, arg.name, arg.type_name,
                    arg.kind == NVD_AIR_ARG_TEXTURE ? "texture" : "sampler", arg.buffer_index);
         } else {
            fprintf(stderr, "  arg[%u] '%s' (%s): sysval kind=%u\n",
                    arg.arg_index, arg.name, arg.type_name, arg.kind);
         }
      }
   }
   uint32_t stage = nvd_air_shader_stage(mod, (uint32_t)kidx);
   nvd_air_free(mod);

   nvd_air_compile_opts_t opts = {
      .workgroup_size = { 0, 0, 0 },
      .want_nak_asm = true,
      .dump_nir = dump_nir,
   };
   nvd_air_compile_result_t res;
   uint32_t scratch_bytes = 0;
   err_buf[0] = '\0';

   bool ok;
   if (stage == 0) {
      ok = nvd_air_compile_compute_sm75_with_memory(air_bytes, air_len, entry_name, &opts,
                                                    &threadgroup, &res, &scratch_bytes,
                                                    err_buf, sizeof(err_buf));
   } else {
      nvd_air_graphics_result_t graphics;
      ok = nvd_air_compile_graphics_sm75_with_options(air_bytes, air_len, entry_name,
                                                     stage, &opts, &graphics, err_buf, sizeof(err_buf));
      res = graphics.code;
      if (ok)
         fprintf(stderr, "%s, SPH[0]=0x%08x, texture(0)=%s\n",
                 stage == 1 ? "vertex" : "fragment", graphics.header[0],
                 res.samples_texture_0 ? "yes" : "no");
   }
   if (!ok) {
      fprintf(stderr, "%s: compilation failed: %s\n", in_path, err_buf);
      free(air_bytes);
      return EXIT_FAILURE;
   }
   free(air_bytes);

   int exit_code = EXIT_FAILURE;
   if (!write_sass(out_path, res.sass_code, res.sass_size))
      goto cleanup;

   if (res.nak_asm && (fputs(res.nak_asm, stdout) == EOF || fflush(stdout) == EOF)) {
      fprintf(stderr, "Failed to write NAK assembly dump\n");
      goto cleanup;
   }

   fprintf(stderr, "sm_%u, %u bytes, %u instructions, %u GPRs",
           res.sm_version, res.sass_size, res.num_instrs, res.num_gprs);
   if (stage == 0)
      fprintf(stderr, ", workgroup %ux%ux%u, %u B shared, %u control barriers, %u B scratch/thread",
              res.workgroup_size[0], res.workgroup_size[1], res.workgroup_size[2],
              res.smem_bytes, res.num_barriers, scratch_bytes);
   fputc('\n', stderr);

   exit_code = EXIT_SUCCESS;

cleanup:
   nvd_air_compile_result_free(&res);
   return exit_code;
}
