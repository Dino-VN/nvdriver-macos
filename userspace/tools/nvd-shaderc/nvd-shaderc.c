/* SPDX-License-Identifier: MIT */

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "compiler/glsl_types.h"
#include "compiler/nir/nir_builder.h"
#include "compiler/spirv/nir_spirv.h"
#include "compiler/spirv/spirv.h"
#include "nouveau/compiler/nak.h"
#include "nouveau/headers/nv_device_info.h"
#include "util/ralloc.h"

/* NAK's sample and printf constant offsets are unused by this compute tool. */
const struct nak_constant_offset_info nak_const_offsets_base = {0};
const struct nak_constant_offset_info nak_const_offsets_turing_graphics = {0};

enum {
   DESCRIPTOR_CBUF = 0,
   DESCRIPTOR_BYTES = 8,
   /* Turing's cbuf range matches maxUniformBufferRange in nvk_physical_device.c. */
   DESCRIPTOR_BINDINGS = 65536 / DESCRIPTOR_BYTES,
};

static uint32_t *
read_spirv(const char *path, size_t *word_count)
{
   FILE *file = fopen(path, "rb");
   if (!file) {
      fprintf(stderr, "%s: %s\n", path, strerror(errno));
      return NULL;
   }

   long size;
   if (fseek(file, 0, SEEK_END) ||
       (size = ftell(file)) < 5 * (long)sizeof(uint32_t) ||
       size % sizeof(uint32_t) || fseek(file, 0, SEEK_SET)) {
      fprintf(stderr, "%s: expected a SPIR-V file with whole 32-bit words\n", path);
      fclose(file);
      return NULL;
   }

   *word_count = size / sizeof(uint32_t);
   uint32_t *words = malloc(size);
   bool read_ok = words && fread(words, sizeof(*words), *word_count, file) == *word_count;
   fclose(file);
   if (!read_ok || words[0] != SpvMagicNumber) {
      fprintf(stderr, "%s: could not read little-endian SPIR-V\n", path);
      free(words);
      return NULL;
   }
   return words;
}

static nir_def *
load_binding(nir_builder *b, uint32_t binding, unsigned words)
{
   return nir_ldc_nv(b, words, 32, nir_imm_int(b, DESCRIPTOR_CBUF),
                     nir_imm_int(b, binding * DESCRIPTOR_BYTES),
                     .align_mul = DESCRIPTOR_BYTES);
}

static bool
lower_bindings(nir_builder *b, nir_instr *instr, void *data)
{
   const char **error = data;
   if (*error)
      return false;
   if (instr->type == nir_instr_type_tex) {
      *error = "sampled textures are unsupported";
      return false;
   }
   if (instr->type != nir_instr_type_intrinsic)
      return false;

   nir_intrinsic_instr *intrin = nir_instr_as_intrinsic(instr);
   b->cursor = nir_before_instr(instr);
   switch (intrin->intrinsic) {
   case nir_intrinsic_load_vulkan_descriptor: {
      /* vtn_variables.c emits a descriptor load from a resource index. */
      const nir_intrinsic_instr *index = nir_src_as_intrinsic(intrin->src[0]);
      if (nir_intrinsic_desc_type(intrin) != nir_descriptor_type_storage_buffer ||
          !index || index->intrinsic != nir_intrinsic_vulkan_resource_index ||
          nir_intrinsic_desc_set(index) != 0 ||
          nir_intrinsic_binding(index) >= DESCRIPTOR_BINDINGS ||
          !nir_src_is_const(index->src[0]) || nir_src_as_uint(index->src[0]) != 0) {
         *error = "expected a directly bound set-0 storage buffer";
         return false;
      }

      nir_def *address = load_binding(b, nir_intrinsic_binding(index), 2);
      nir_def_replace(&intrin->def, nir_pack_64_2x32(b, address));
      return true;
   }
   case nir_intrinsic_image_deref_load:
   case nir_intrinsic_image_deref_store: {
      nir_deref_instr *deref = nir_src_as_deref(intrin->src[0]);
      if (!deref || deref->deref_type != nir_deref_type_var ||
          deref->var->data.descriptor_set != 0 ||
          deref->var->data.binding >= DESCRIPTOR_BINDINGS ||
          nir_intrinsic_image_dim(intrin) != GLSL_SAMPLER_DIM_2D ||
          nir_intrinsic_image_array(intrin) ||
          nir_intrinsic_format(intrin) == PIPE_FORMAT_NONE) {
         *error = "expected a directly bound set-0 formatted 2D storage image";
         return false;
      }

      /* nvk_nir_lower_descriptors.c also feeds a 32-bit image handle to NAK. */
      nir_def *handle = load_binding(b, deref->var->data.binding, 1);
      nir_rewrite_image_intrinsic(intrin, handle, nir_image_intrinsic_type_bindless);
      return true;
   }
   case nir_intrinsic_load_push_constant:
   case nir_intrinsic_load_num_workgroups:
      *error = "push constants and gl_NumWorkGroups are unsupported";
      return false;
   case nir_intrinsic_deref_buffer_array_length:
      *error = "storage buffer array length queries require a buffer size";
      return false;
   default:
      if (nir_intrinsic_has_image_dim(intrin))
         *error = "expected imageLoad or imageStore";
      return false;
   }
}

static const char *
prepare_nir(nir_shader *nir, const struct nak_compiler *nak)
{
   /* Follow the compute path in vk_nir.c and nvk_shader.c through inlining
    * and NAK preprocessing, then lower the offline tool's bindings.
    */
   NIR_PASS(_, nir, nir_lower_variable_initializers, nir_var_function_temp);
   NIR_PASS(_, nir, nir_lower_returns);
   NIR_PASS(_, nir, nir_inline_functions);
   NIR_PASS(_, nir, nir_opt_copy_prop);
   NIR_PASS(_, nir, nir_opt_deref);
   nir_remove_non_cmat_call_entrypoints(nir);
   NIR_PASS(_, nir, nir_lower_variable_initializers, ~0);
   nak_preprocess_nir(nir, nak);

   const nir_lower_compute_system_values_options system_values = {
      .lower_local_invocation_index = true,
   };
   NIR_PASS(_, nir, nir_lower_compute_system_values, &system_values);
   NIR_PASS(_, nir, nir_opt_constant_folding);
   NIR_PASS(_, nir, nir_lower_explicit_io, nir_var_mem_push_const,
            nir_address_format_32bit_offset);

   const char *error = NULL;
   NIR_PASS(_, nir, nir_shader_instructions_pass, lower_bindings,
            nir_metadata_control_flow, &error);
   if (error)
      return error;
   NIR_PASS(_, nir, nir_opt_dce);

   NIR_PASS(_, nir, nir_lower_explicit_io, nir_var_mem_global | nir_var_mem_ssbo,
            nir_address_format_64bit_global);
   NIR_PASS(_, nir, nir_lower_vars_to_explicit_types, nir_var_mem_shared,
            glsl_get_natural_size_align_bytes);
   NIR_PASS(_, nir, nir_lower_explicit_io, nir_var_mem_shared,
            nir_address_format_32bit_offset);
   nak_lower_nir_before_linking(nir, nak);
   nir->info.io_lowered = true;
   nir_validate_shader(nir, "before NAK");
   return NULL;
}

static bool
write_code(const char *path, const struct nak_shader_bin *bin)
{
   FILE *file = fopen(path, "wb");
   if (!file) {
      fprintf(stderr, "%s: %s\n", path, strerror(errno));
      return false;
   }

   bool wrote_code = fwrite(bin->code, 1, bin->code_size, file) == bin->code_size;
   if (fclose(file) || !wrote_code) {
      fprintf(stderr, "%s: could not write the SASS binary\n", path);
      return false;
   }
   return true;
}

int
main(int argc, char **argv)
{
   if (argc != 3 && argc != 4) {
      fprintf(stderr, "Usage: %s INPUT.spv OUTPUT.sass [ENTRY_POINT]\n", argv[0]);
      return EXIT_FAILURE;
   }

   size_t word_count;
   uint32_t *words = read_spirv(argv[1], &word_count);
   if (!words)
      return EXIT_FAILURE;

   const char *entry_point = argc == 4 ? argv[3] : "main";
   /* SM and warp limit from sm_for_chipset and max_warps_per_mp_for_sm
    * in Mesa's src/nouveau/winsys/nouveau_device.c.
    */
   const struct nv_device_info turing = {
      .sm = 75,
      .max_warps_per_mp = 32,
   };
   struct nak_compiler *nak = nak_compiler_create(&turing);
   const struct spirv_to_nir_options spirv_options = {
      .environment = NIR_SPIRV_VULKAN,
      .ssbo_addr_format = nir_address_format_64bit_global,
      .phys_ssbo_addr_format = nir_address_format_64bit_global,
      .ubo_addr_format = nir_address_format_32bit_index_offset,
      .push_const_addr_format = nir_address_format_32bit_offset,
      .shared_addr_format = nir_address_format_32bit_offset,
      .min_ssbo_alignment = 4,
      .min_ubo_alignment = 16,
      .group_non_uniform_subgroup_size = NAK_SUBGROUP_SIZE,
      .skip_os_break_in_debug_build = true,
      .ignore_replacement = true,
   };

   glsl_type_singleton_init_or_ref();
   nir_shader *nir = spirv_to_nir(words, word_count, NULL, MESA_SHADER_COMPUTE,
                                  entry_point, &spirv_options, nak_nir_options(nak));
   free(words);

   struct nak_shader_bin *bin = NULL;
   int result = EXIT_FAILURE;
   if (!nir) {
      fprintf(stderr, "SPIR-V translation failed for compute entry point '%s'\n",
              entry_point);
      goto done;
   }

   const char *error = prepare_nir(nir, nak);
   if (error) {
      fprintf(stderr, "%s: %s\n", argv[1], error);
      goto done;
   }
   bin = nak_compile_shader(nir, true, nak, 0, NULL, false);
   if (!bin) {
      fprintf(stderr, "NAK compilation failed for '%s'\n", entry_point);
      goto done;
   }
   if (!write_code(argv[2], bin))
      goto done;
   if (fputs(bin->asm_str, stdout) == EOF || fflush(stdout) == EOF) {
      fprintf(stderr, "Could not write the NAK dump\n");
      goto done;
   }

   const struct nak_shader_info *info = &bin->info;
   fprintf(stderr, "sm_%u, %u bytes, %u instructions, %u GPRs, "
           "workgroup %ux%ux%u, %u B shared, %u control barriers\n",
           info->sm, bin->code_size, info->num_instrs, info->num_gprs,
           info->cs.local_size[0], info->cs.local_size[1], info->cs.local_size[2],
           info->cs.smem_size, info->num_control_barriers);
   result = EXIT_SUCCESS;

done:
   if (bin)
      nak_shader_bin_destroy(bin);
   ralloc_free(nir);
   glsl_type_singleton_decref();
   nak_compiler_destroy(nak);
   return result;
}
