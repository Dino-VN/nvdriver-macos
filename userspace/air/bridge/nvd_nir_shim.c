/* SPDX-License-Identifier: MIT */
#include "nvd_nir_shim.h"
#include "nvd_air_compiler.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "compiler/glsl_types.h"
#include "compiler/nir/nir.h"
#include "compiler/nir/nir_builder.h"
#include "compiler/nir/nir_control_flow.h"
#include "compiler/nir/nir_builtin_builder.h"
#include "nouveau/compiler/nak.h"
#include "nouveau/headers/nv_device_info.h"
#include "util/ralloc.h"

/* Mesa src/nouveau/compiler/nak.h requires the driver to provide offsets.
 * Standalone compilation has no driver-provided tables.
 * Sample tables and printf require real bindings from the client. */
__attribute__((weak)) const struct nak_constant_offset_info nak_const_offsets_base = {0};
__attribute__((weak)) const struct nak_constant_offset_info nak_const_offsets_turing_graphics = {0};

_Static_assert(NVD_NIR_STAGE_VERTEX == MESA_SHADER_VERTEX &&
               NVD_NIR_STAGE_FRAGMENT == MESA_SHADER_FRAGMENT &&
               NVD_NIR_STAGE_COMPUTE == MESA_SHADER_COMPUTE, "shader_enums.h changed");
_Static_assert(NVD_NIR_POSITION == VARYING_SLOT_POS &&
               NVD_NIR_ATTRIBUTE0 == VERT_ATTRIB_GENERIC0 &&
               NVD_NIR_VARYING0 == VARYING_SLOT_VAR0 &&
               NVD_NIR_DEPTH == FRAG_RESULT_DEPTH &&
               NVD_NIR_SAMPLE_MASK == FRAG_RESULT_SAMPLE_MASK &&
               NVD_NIR_COLOR0 == FRAG_RESULT_DATA0, "shader_enums.h IO slots changed");
_Static_assert(sizeof(((NvdNakShaderInfo *)0)->sph) == sizeof(((struct nak_shader_info *)0)->hdr),
               "NAK SPH size changed");

struct NvdNirBuilder { nir_builder b; };
struct NvdNakCompiler { struct nak_compiler *nak; };
struct NvdNakCompiledShader { struct nak_shader_bin *bin; };

static nir_shader *
shader(NvdNirBuilder *b)
{
   return b ? b->b.shader : NULL;
}

static const glsl_type *
simple_type(uint32_t base, uint32_t components)
{
   if (components == 0 || components > 4)
      return NULL;
   return glsl_vector_type((enum glsl_base_type)base, components);
}

NvdNakCompiler *
nvd_nak_compiler_create(void)
{
   /* TU106 profile from the original bridge/nvd_air_compiler.c::compile_sm75.
    * Mesa nak/api.rs copies the shader model, warp limit and NIR options. */
   const struct nv_device_info dev = {
      .type = NV_DEVICE_TYPE_DIS,
      .device_id = 0x1f08, .chipset = 0x166, .sm = 75,
      .max_warps_per_mp = 32,
      .cls_eng3d = 0xc597, .cls_compute = 0xc5c0, .cls_copy = 0xc5b5,
   };
   struct nak_compiler *nak = nak_compiler_create(&dev);
   if (!nak)
      return NULL;
   NvdNakCompiler *out = calloc(1, sizeof(*out));
   if (!out) {
      nak_compiler_destroy(nak);
      return NULL;
   }
   out->nak = nak;
   return out;
}

void
nvd_nak_compiler_destroy(NvdNakCompiler *compiler)
{
   if (!compiler) return;
   nak_compiler_destroy(compiler->nak);
   free(compiler);
}

uint64_t
nvd_nak_debug_flags(const NvdNakCompiler *compiler)
{
   return compiler ? nak_debug_flags(compiler->nak) : 0;
}

NvdNirBuilder *
nvd_nir_builder_create(uint32_t stage, const NvdNakCompiler *compiler, const char *name)
{
   if (!compiler || (stage != MESA_SHADER_VERTEX && stage != MESA_SHADER_FRAGMENT &&
                     stage != MESA_SHADER_COMPUTE))
      return NULL;
   NvdNirBuilder *out = calloc(1, sizeof(*out));
   if (!out) return NULL;
   glsl_type_singleton_init_or_ref();
   out->b = nir_builder_init_simple_shader((mesa_shader_stage)stage,
                                            nak_nir_options(compiler->nak),
                                            "%s", name ? name : "nvd-air");
   if (!out->b.shader) {
      glsl_type_singleton_decref();
      free(out);
      return NULL;
   }
   return out;
}

void
nvd_nir_builder_destroy(NvdNirBuilder *builder)
{
   if (!builder) return;
   if (builder->b.shader)
      ralloc_free(builder->b.shader);
   glsl_type_singleton_decref();
   free(builder);
}

void nvd_nir_builder_set_workgroup_size(NvdNirBuilder *b, uint32_t x, uint32_t y,
                                        uint32_t z, bool variable)
{
   if (!shader(b)) return;
   b->b.shader->info.workgroup_size[0] = (uint16_t)x;
   b->b.shader->info.workgroup_size[1] = (uint16_t)y;
   b->b.shader->info.workgroup_size[2] = (uint16_t)z;
   b->b.shader->info.workgroup_size_variable = variable;
}

void
nvd_nir_builder_set_memory(NvdNirBuilder *b, uint32_t shared_bytes, uint32_t scratch_bytes)
{
   shader(b)->info.shared_size = shared_bytes;
   shader(b)->scratch_size = scratch_bytes;
}

/* Mesa src/compiler/shader_info.h, fragment shader execution modes. */
void nvd_nir_enable_early_fragment_tests(NvdNirBuilder *b)
{ shader(b)->info.fs.early_fragment_tests = true; }

void nvd_nir_shader_set_next_stage(NvdNirBuilder *b, uint32_t stage)
{ if (shader(b)) b->b.shader->info.next_stage = (mesa_shader_stage)stage; }

void nvd_nir_shader_set_name(NvdNirBuilder *b, const char *name)
{ if (shader(b)) b->b.shader->info.name = ralloc_strdup(b->b.shader, name ? name : "nvd-air"); }

void nvd_nir_shader_gather_info(NvdNirBuilder *b)
{ if (shader(b)) nir_shader_gather_info(shader(b), nir_shader_get_entrypoint(shader(b))); }

void nvd_nir_shader_validate(NvdNirBuilder *b, const char *when)
{ if (shader(b)) nir_validate_shader(shader(b), when ? when : "nvd-nir"); }

void nvd_nir_shader_print(const NvdNirBuilder *b)
{ if (b && b->b.shader) nir_print_shader(b->b.shader, stderr); }

#define DEF(x) ((NvdNirDef *)(x))
#define ND(x) ((nir_def *)(x))
#define VAR(x) ((NvdNirVar *)(x))
#define NV(x) ((nir_variable *)(x))

uint32_t nvd_nir_components(const NvdNirDef *v) { return ND(v)->num_components; }
uint32_t nvd_nir_bits(const NvdNirDef *v) { return ND(v)->bit_size; }

NvdNirDef *nvd_nir_undef(NvdNirBuilder *b, uint32_t c, uint32_t bits) { return DEF(nir_undef(&b->b, c, bits)); }
NvdNirDef *nvd_nir_imm_bool(NvdNirBuilder *b, bool v) { return DEF(nir_imm_bool(&b->b, v)); }
NvdNirDef *nvd_nir_imm_int(NvdNirBuilder *b, int32_t v) { return DEF(nir_imm_int(&b->b, v)); }
NvdNirDef *nvd_nir_imm_uint(NvdNirBuilder *b, uint32_t v) { return DEF(nir_imm_int(&b->b, (int32_t)v)); }
NvdNirDef *nvd_nir_imm_int64(NvdNirBuilder *b, int64_t v) { return DEF(nir_imm_int64(&b->b, v)); }
NvdNirDef *nvd_nir_imm_uint64(NvdNirBuilder *b, uint64_t v) { return DEF(nir_imm_int64(&b->b, (int64_t)v)); }
NvdNirDef *nvd_nir_imm_float(NvdNirBuilder *b, float v) { return DEF(nir_imm_float(&b->b, v)); }
NvdNirDef *nvd_nir_imm_double(NvdNirBuilder *b, double v) { return DEF(nir_imm_double(&b->b, v)); }
NvdNirDef *nvd_nir_imm_zero(NvdNirBuilder *b, uint32_t c, uint32_t bits) { return DEF(nir_imm_zero(&b->b, c, bits)); }

NvdNirDef *
nvd_nir_build_imm_raw(NvdNirBuilder *b, uint32_t c, uint32_t bits, const uint64_t *lanes)
{
   if (!lanes || !nir_num_components_valid(c)) return NULL;
   nir_const_value v[NIR_MAX_VEC_COMPONENTS];
   for (uint32_t i = 0; i < c; i++) v[i] = nir_const_value_for_raw_uint(lanes[i], bits);
   return DEF(nir_build_imm(&b->b, c, bits, v));
}

uint32_t
nvd_nir_opcode(const char *name)
{
   for (uint32_t op = 0; op < nir_num_opcodes; op++)
      if (!strcmp(nir_op_infos[op].name, name))
         return op;
   return UINT32_MAX;
}

NvdNirDef *
nvd_nir_alu(NvdNirBuilder *b, uint32_t op, NvdNirDef *a, NvdNirDef *bb,
            NvdNirDef *c, NvdNirDef *d)
{
   NvdNirDef *srcs[] = {a, bb, c, d};
   return nvd_nir_alu_array(b, op, srcs, d ? 4 : c ? 3 : bb ? 2 : 1);
}

NvdNirDef *
nvd_nir_alu_array(NvdNirBuilder *b, uint32_t op, NvdNirDef *const *srcs, uint32_t count)
{
   /* nir_builder.c reads exactly num_inputs entries, even for variable-size ops. */
   if (!srcs || op >= nir_num_opcodes || !count || count > NIR_ALU_MAX_INPUTS)
      return NULL;
   const nir_op_info *info = &nir_op_infos[op];
   if (count != info->num_inputs)
      return NULL;
   nir_def *tmp[NIR_ALU_MAX_INPUTS];
   unsigned width = 0;
   for (uint32_t i = 0; i < count; i++) {
      tmp[i] = ND(srcs[i]);
      if (!tmp[i] || tmp[i]->num_components < info->input_sizes[i])
         return NULL;
      unsigned fixed = nir_alu_type_get_type_size(info->input_types[i]);
      if (!fixed && !width)
         width = tmp[i]->bit_size;
      if (tmp[i]->bit_size != (fixed ? fixed : width))
         return NULL;
      if (nir_alu_type_get_base_type(info->input_types[i]) == nir_type_float &&
          tmp[i]->bit_size < 16)
         return NULL;
   }
   return DEF(nir_build_alu_src_arr(&b->b, (nir_op)op, tmp));
}

NvdNirDef *nvd_nir_vec(NvdNirBuilder *b, NvdNirDef *const *v, uint32_t c)
{
   if (!v || !nir_num_components_valid(c)) return NULL;
   nir_def *tmp[NIR_MAX_VEC_COMPONENTS];
   for (uint32_t i = 0; i < c; i++) tmp[i] = ND(v[i]);
   return DEF(nir_vec(&b->b, tmp, c));
}
NvdNirDef *nvd_nir_channel(NvdNirBuilder *b, NvdNirDef *v, uint32_t c) { return DEF(nir_channel(&b->b, ND(v), c)); }
NvdNirDef *nvd_nir_trim_vector(NvdNirBuilder *b, NvdNirDef *v, uint32_t c) { return DEF(nir_trim_vector(&b->b, ND(v), c)); }
NvdNirDef *nvd_nir_pad_vector_imm_int(NvdNirBuilder *b, NvdNirDef *v, uint32_t c, int32_t x) { return DEF(nir_pad_vector_imm_int(&b->b, ND(v), x, c)); }
NvdNirDef *nvd_nir_vector_extract(NvdNirBuilder *b, NvdNirDef *v, NvdNirDef *i) { return DEF(nir_vector_extract(&b->b, ND(v), ND(i))); }
NvdNirDef *nvd_nir_vector_insert(NvdNirBuilder *b, NvdNirDef *v, NvdNirDef *x, NvdNirDef *i) { return DEF(nir_vector_insert(&b->b, ND(v), ND(x), ND(i))); }
NvdNirDef *nvd_nir_convert(NvdNirBuilder *b, NvdNirDef *v, uint32_t s, uint32_t d, uint32_t r) { return DEF(nir_type_convert(&b->b, ND(v), (nir_alu_type)s, (nir_alu_type)d, (nir_rounding_mode)r)); }
NvdNirDef *nvd_nir_bitcast_vector(NvdNirBuilder *b, NvdNirDef *v, uint32_t bits) { return DEF(nir_bitcast_vector(&b->b, ND(v), bits)); }

#define SYS(name, expr) NvdNirDef *name(NvdNirBuilder *b) { return DEF(expr); }
SYS(nvd_nir_load_frag_coord, nir_load_frag_coord(&b->b))
SYS(nvd_nir_load_base_vertex, nir_load_base_vertex(&b->b))
SYS(nvd_nir_load_base_instance, nir_load_base_instance(&b->b))
SYS(nvd_nir_load_primitive_id, nir_load_primitive_id(&b->b))
SYS(nvd_nir_load_vertex_id, nir_load_vertex_id(&b->b))
SYS(nvd_nir_load_instance_id, nir_load_instance_id(&b->b))
SYS(nvd_nir_load_local_invocation_id, nir_load_local_invocation_id(&b->b))
SYS(nvd_nir_load_local_invocation_index, nir_load_local_invocation_index(&b->b))
SYS(nvd_nir_load_workgroup_id, nir_load_workgroup_id(&b->b))
SYS(nvd_nir_load_workgroup_size, nir_load_workgroup_size(&b->b))
SYS(nvd_nir_load_num_workgroups, nir_load_num_workgroups(&b->b))
SYS(nvd_nir_load_subgroup_invocation, nir_load_subgroup_invocation(&b->b))
SYS(nvd_nir_load_subgroup_id, nir_load_subgroup_id(&b->b))
SYS(nvd_nir_load_num_subgroups, nir_load_num_subgroups(&b->b))
NvdNirDef *nvd_nir_load_front_face(NvdNirBuilder *b) { return DEF(nir_load_front_face(&b->b, 1)); }
/* Match Mesa src/compiler/spirv/spirv_to_nir.c for sample system values
 * and sample-qualified inputs. nir_shader_gather_info does not set this. */
NvdNirDef *nvd_nir_load_sample_id(NvdNirBuilder *b)
{
   shader(b)->info.fs.uses_sample_shading = true;
   return DEF(nir_load_sample_id(&b->b));
}
SYS(nvd_nir_load_sample_mask_in, nir_load_sample_mask_in(&b->b))
NvdNirDef *nvd_nir_load_sample_pos(NvdNirBuilder *b)
{
   shader(b)->info.fs.uses_sample_shading = true;
   return DEF(nir_load_sample_pos(&b->b));
}
SYS(nvd_nir_load_point_coord, nir_load_point_coord(&b->b))
NvdNirDef *nvd_nir_is_helper_invocation(NvdNirBuilder *b) { return DEF(nir_is_helper_invocation(&b->b, 1)); }
NvdNirDef *nvd_nir_load_global_invocation_id(NvdNirBuilder *b, uint32_t bits) { return DEF(nir_load_global_invocation_id(&b->b, bits)); }
NvdNirDef *nvd_nir_load_base_global_invocation_id(NvdNirBuilder *b, uint32_t bits) { return DEF(nir_load_base_global_invocation_id(&b->b, bits)); }
NvdNirDef *nvd_nir_load_base_workgroup_id(NvdNirBuilder *b, uint32_t bits) { return DEF(nir_load_base_workgroup_id(&b->b, bits)); }
NvdNirDef *nvd_nir_ddx(NvdNirBuilder *b, NvdNirDef *v, uint32_t bits) { (void)bits; return DEF(nir_ddx(&b->b, ND(v))); }
NvdNirDef *nvd_nir_ddy(NvdNirBuilder *b, NvdNirDef *v, uint32_t bits) { (void)bits; return DEF(nir_ddy(&b->b, ND(v))); }

/* Mesa src/compiler/nir/nir_builtin_builder.{h,c}. */
NvdNirDef *nvd_nir_normalize(NvdNirBuilder *builder, NvdNirDef *x)
{
   return DEF(nir_normalize(&builder->b, ND(x)));
}

NvdNirDef *nvd_nir_cross3(NvdNirBuilder *builder, NvdNirDef *x, NvdNirDef *y)
{
   return DEF(nir_cross3(&builder->b, ND(x), ND(y)));
}

NvdNirDef *nvd_nir_atan2(NvdNirBuilder *builder, NvdNirDef *y, NvdNirDef *x)
{
   return DEF(nir_atan2(&builder->b, ND(y), ND(x)));
}

NvdNirDef *nvd_nir_smoothstep(NvdNirBuilder *builder, NvdNirDef *a, NvdNirDef *b, NvdNirDef *x)
{
   return DEF(nir_smoothstep(&builder->b, ND(a), ND(b), ND(x)));
}

/* air_lower_graphics.cpp::lower_graphics_call keeps helper lanes alive. */
void nvd_nir_discard_fragment(NvdNirBuilder *b) { nir_demote(&b->b); }
NvdNirDef *nvd_nir_load_system_value(NvdNirBuilder *b, uint32_t op, int32_t idx, uint32_t c, uint32_t bits) { return DEF(nir_load_system_value(&b->b, (nir_intrinsic_op)op, idx, c, bits)); }

NvdNirVar *
nvd_nir_variable_create(NvdNirBuilder *b, uint32_t mode, uint32_t base, uint32_t c, const char *name)
{ const glsl_type *t = simple_type(base, c); return t ? VAR(nir_variable_create(shader(b), (nir_variable_mode)mode, t, name ? name : "v")) : NULL; }
NvdNirVar *
nvd_nir_local_variable_create(NvdNirBuilder *b, uint32_t base, uint32_t c, const char *name)
{ const glsl_type *t = simple_type(base, c); return t ? VAR(nir_local_variable_create(b->b.impl, t, name ? name : "v")) : NULL; }
NvdNirVar *
nvd_nir_local_array_create(NvdNirBuilder *b, uint32_t base, uint32_t c, uint32_t count, const char *name)
{
   const glsl_type *elem = simple_type(base, c);
   if (!elem || !count) return NULL;
   return VAR(nir_local_variable_create(b->b.impl, glsl_array_type(elem, count, 0), name));
}

void nvd_nir_var_set_location(NvdNirVar *v, int32_t x) { if (v) NV(v)->data.location = x; }
void nvd_nir_var_set_interpolation(NvdNirVar *v, uint32_t x) { if (v) NV(v)->data.interpolation = x; }
void nvd_nir_var_set_index(NvdNirVar *v, int32_t x) { if (v) NV(v)->data.index = x; }
NvdNirDef *nvd_nir_load_var(NvdNirBuilder *b, NvdNirVar *v) { return DEF(nir_load_var(&b->b, NV(v))); }
NvdNirDef *nvd_nir_load_array_var(NvdNirBuilder *b, NvdNirVar *v, NvdNirDef *i) { return DEF(nir_load_array_var(&b->b, NV(v), ND(i))); }
void nvd_nir_store_var(NvdNirBuilder *b, NvdNirVar *v, NvdNirDef *x, uint32_t m) { nir_store_var(&b->b, NV(v), ND(x), m); }
void nvd_nir_store_array_var(NvdNirBuilder *b, NvdNirVar *v, NvdNirDef *i, NvdNirDef *x, uint32_t m) { nir_store_array_var(&b->b, NV(v), ND(i), ND(x), m); }

NvdNirIf *nvd_nir_push_if(NvdNirBuilder *b, NvdNirDef *c) { return (NvdNirIf *)nir_push_if(&b->b, ND(c)); }
NvdNirIf *nvd_nir_push_else(NvdNirBuilder *b, NvdNirIf *i) { return (NvdNirIf *)nir_push_else(&b->b, (nir_if *)i); }
void nvd_nir_pop_if(NvdNirBuilder *b, NvdNirIf *i) { nir_pop_if(&b->b, (nir_if *)i); }
NvdNirDef *nvd_nir_if_phi(NvdNirBuilder *b, NvdNirDef *x, NvdNirDef *y) { return DEF(nir_if_phi(&b->b, ND(x), ND(y))); }
NvdNirLoop *
nvd_nir_push_loop(NvdNirBuilder *b)
{
   /* nir_control_flow.c links nir_jump_continue to this list. As in
    * spirv_to_nir.c, lower it once all predecessors have been emitted. */
   nir_loop *loop = nir_push_loop(&b->b);
   nir_loop_add_continue_construct(loop);
   return (NvdNirLoop *)loop;
}
void nvd_nir_finish_control_flow(NvdNirBuilder *b)
{
   nir_lower_continue_constructs(shader(b));
}
void nvd_nir_pop_loop(NvdNirBuilder *b, NvdNirLoop *l) { nir_pop_loop(&b->b, (nir_loop *)l); }
void nvd_nir_jump(NvdNirBuilder *b, uint32_t j) { nir_jump(&b->b, (nir_jump_type)j); }

/* Generated Mesa nir_builder_opcodes.h supplies the indices and source order.
 * AIR descriptor convention from the original nvd_air_compiler.c, cbuf[0] holds 8-byte addresses. */
NvdNirDef *
nvd_nir_load_buffer_addr(NvdNirBuilder *b, uint32_t binding)
{
   nir_def *offset = nir_imm_int(&b->b, binding * 8);
   nir_def *pair = ND(nvd_nir_load_cbuf(b, 0, DEF(offset), 2, 32, 8));
   return DEF(nir_pack_64_2x32(&b->b, pair));
}

NvdNirDef *
nvd_nir_load_cbuf(NvdNirBuilder *b, uint32_t index, NvdNirDef *offset,
                  uint32_t c, uint32_t bits, uint32_t align)
{
   return DEF(nir_ldc_nv(&b->b, c, bits, nir_imm_int(&b->b, index), ND(offset),
                         .align_mul = align));
}

NvdNirDef *
nvd_nir_load_global(NvdNirBuilder *b, NvdNirDef *addr, uint32_t c, uint32_t bits,
                    uint32_t align, bool vol)
{
   return DEF(nir_build_load_global(&b->b, c, bits, ND(addr), .align_mul = align,
                                    .access = vol ? ACCESS_VOLATILE : 0));
}

NvdNirDef *
nvd_nir_load_shared(NvdNirBuilder *b, NvdNirDef *addr, uint32_t c, uint32_t bits,
                    uint32_t align, bool vol)
{
   return DEF(nir_load_shared(&b->b, c, bits, ND(addr), .align_mul = align,
                              .access = vol ? ACCESS_VOLATILE : 0));
}

NvdNirDef *
nvd_nir_load_scratch(NvdNirBuilder *b, NvdNirDef *addr, uint32_t c, uint32_t bits, uint32_t align)
{
   return DEF(nir_load_scratch(&b->b, c, bits, ND(addr), .align_mul = align));
}

void
nvd_nir_store_global(NvdNirBuilder *b, NvdNirDef *addr, NvdNirDef *v, uint32_t align, bool vol)
{
   nir_build_store_global(&b->b, ND(v), ND(addr), .align_mul = align,
                          .access = vol ? ACCESS_VOLATILE : 0);
}

void
nvd_nir_store_shared(NvdNirBuilder *b, NvdNirDef *addr, NvdNirDef *v, uint32_t align, bool vol)
{
   nir_store_shared(&b->b, ND(v), ND(addr), .align_mul = align,
                    .access = vol ? ACCESS_VOLATILE : 0);
}

void
nvd_nir_store_scratch(NvdNirBuilder *b, NvdNirDef *addr, NvdNirDef *v, uint32_t align)
{
   nir_store_scratch(&b->b, ND(v), ND(addr), .align_mul = align);
}

void
nvd_nir_barrier(NvdNirBuilder *b, bool synchronize, uint32_t scope, uint32_t semantics, uint32_t modes)
{
   nir_barrier(&b->b, .execution_scope = synchronize ? SCOPE_WORKGROUP : SCOPE_NONE,
               .memory_scope = (mesa_scope)scope, .memory_semantics = semantics,
               .memory_modes = (nir_variable_mode)modes);
}

void
nvd_nir_barrier_ex(NvdNirBuilder *b, uint32_t exec_scope, uint32_t mem_scope,
                   uint32_t semantics, uint32_t modes)
{
   nir_barrier(&b->b, .execution_scope = (mesa_scope)exec_scope,
               .memory_scope = modes ? (mesa_scope)mem_scope : SCOPE_NONE,
               .memory_semantics = modes ? semantics : 0,
               .memory_modes = (nir_variable_mode)modes);
}

/* Mesa nir_intrinsics.py and nak/from_nir.rs: SM75 SHFL operates on 32-bit
 * lanes, so narrow values are widened and 64-bit values are split into 2x32. */
static nir_def *
emit_shfl_32(nir_builder *b, nir_intrinsic_op op, nir_def *w, nir_def *idx)
{
   nir_intrinsic_instr *intrin = nir_intrinsic_instr_create(b->shader, op);
   intrin->num_components = w->num_components;
   intrin->src[0] = nir_src_for_ssa(w);
   intrin->src[1] = nir_src_for_ssa(idx);
   nir_def_init(&intrin->instr, &intrin->def, w->num_components, 32);
   nir_builder_instr_insert(b, &intrin->instr);
   return &intrin->def;
}

NvdNirDef *
nvd_nir_subgroup_shuffle(NvdNirBuilder *b, uint32_t kind, NvdNirDef *val, NvdNirDef *idx)
{
   if (!b || !val || !idx) return NULL;
   nir_intrinsic_op op;
   switch (kind) {
   case NVD_NIR_SHUFFLE: op = nir_intrinsic_shuffle; break;
   case NVD_NIR_SHUFFLE_XOR: op = nir_intrinsic_shuffle_xor; break;
   case NVD_NIR_SHUFFLE_UP: op = nir_intrinsic_shuffle_up; break;
   case NVD_NIR_SHUFFLE_DOWN: op = nir_intrinsic_shuffle_down; break;
   case NVD_NIR_QUAD_BROADCAST: op = nir_intrinsic_quad_broadcast; break;
   case NVD_NIR_READ_INVOCATION: op = nir_intrinsic_read_invocation; break;
   default: return NULL;
   }
   nir_def *v = ND(val);
   nir_def *i32 = ND(idx);
   if (i32->bit_size != 32)
      i32 = nir_u2u32(&b->b, i32);
   unsigned bits = v->bit_size;
   if (bits == 64) {
      nir_def *lo = emit_shfl_32(&b->b, op, nir_unpack_64_2x32_split_x(&b->b, v), i32);
      nir_def *hi = emit_shfl_32(&b->b, op, nir_unpack_64_2x32_split_y(&b->b, v), i32);
      return DEF(nir_pack_64_2x32_split(&b->b, lo, hi));
   }
   if (bits == 1) {
      nir_def *r = emit_shfl_32(&b->b, op, nir_b2i32(&b->b, v), i32);
      return DEF(nir_ine_imm(&b->b, r, 0));
   }
   nir_def *w = bits < 32 ? nir_u2u32(&b->b, v) : v;
   nir_def *r = emit_shfl_32(&b->b, op, w, i32);
   return DEF(bits < 32 ? nir_u2uN(&b->b, r, bits) : r);
}

NvdNirDef *
nvd_nir_subgroup_read_first(NvdNirBuilder *b, NvdNirDef *val)
{
   if (!b || !val) return NULL;
   nir_def *v = ND(val);
   unsigned bits = v->bit_size;
   if (bits == 64) {
      nir_def *lo = nir_read_first_invocation(&b->b, nir_unpack_64_2x32_split_x(&b->b, v));
      nir_def *hi = nir_read_first_invocation(&b->b, nir_unpack_64_2x32_split_y(&b->b, v));
      return DEF(nir_pack_64_2x32_split(&b->b, lo, hi));
   }
   if (bits == 1) {
      nir_def *r = nir_read_first_invocation(&b->b, nir_b2i32(&b->b, v));
      return DEF(nir_ine_imm(&b->b, r, 0));
   }
   nir_def *w = bits < 32 ? nir_u2u32(&b->b, v) : v;
   nir_def *r = nir_read_first_invocation(&b->b, w);
   return DEF(bits < 32 ? nir_u2uN(&b->b, r, bits) : r);
}

NvdNirDef *
nvd_nir_subgroup_reduce(NvdNirBuilder *b, uint32_t kind, uint32_t nir_op_u32, NvdNirDef *val)
{
   if (!b || !val || nir_op_u32 >= nir_num_opcodes) return NULL;
   nir_intrinsic_op op;
   switch (kind) {
   case NVD_NIR_REDUCE: op = nir_intrinsic_reduce; break;
   case NVD_NIR_INCLUSIVE_SCAN: op = nir_intrinsic_inclusive_scan; break;
   case NVD_NIR_EXCLUSIVE_SCAN: op = nir_intrinsic_exclusive_scan; break;
   default: return NULL;
   }
   nir_op red_op = (nir_op)nir_op_u32;
   nir_def *v = ND(val);
   unsigned orig_bits = v->bit_size;
   bool is_int_narrow = orig_bits < 32 &&
      (red_op == nir_op_iadd || red_op == nir_op_imul ||
       red_op == nir_op_imin || red_op == nir_op_imax ||
       red_op == nir_op_umin || red_op == nir_op_umax ||
       red_op == nir_op_iand || red_op == nir_op_ior || red_op == nir_op_ixor);
   nir_def *work = v;
   if (is_int_narrow) {
      bool is_signed = (red_op == nir_op_imin || red_op == nir_op_imax);
      work = is_signed ? nir_i2i32(&b->b, v) : nir_u2u32(&b->b, v);
   }
   nir_intrinsic_instr *intrin = nir_intrinsic_instr_create(b->b.shader, op);
   intrin->num_components = work->num_components;
   intrin->src[0] = nir_src_for_ssa(work);
   nir_intrinsic_set_reduction_op(intrin, red_op);
   if (op == nir_intrinsic_reduce)
      nir_intrinsic_set_cluster_size(intrin, 0);
   nir_def_init(&intrin->instr, &intrin->def, work->num_components, work->bit_size);
   nir_builder_instr_insert(&b->b, &intrin->instr);
   nir_def *res = &intrin->def;
   if (is_int_narrow)
      res = nir_u2uN(&b->b, res, orig_bits);
   return DEF(res);
}

NvdNirDef *
nvd_nir_subgroup_ballot(NvdNirBuilder *b, NvdNirDef *cond)
{
   if (!b || !cond) return NULL;
   nir_def *c = ND(cond);
   if (c->bit_size != 1)
      c = nir_ine_imm(&b->b, c, 0);
   return DEF(nir_ballot(&b->b, 1, 32, c));
}

NvdNirDef *
nvd_nir_subgroup_vote_any(NvdNirBuilder *b, NvdNirDef *cond)
{
   if (!b || !cond) return NULL;
   nir_def *c = ND(cond);
   if (c->bit_size != 1)
      c = nir_ine_imm(&b->b, c, 0);
   return DEF(nir_vote_any(&b->b, 1, c));
}

NvdNirDef *
nvd_nir_subgroup_vote_all(NvdNirBuilder *b, NvdNirDef *cond)
{
   if (!b || !cond) return NULL;
   nir_def *c = ND(cond);
   if (c->bit_size != 1)
      c = nir_ine_imm(&b->b, c, 0);
   return DEF(nir_vote_all(&b->b, 1, c));
}

NvdNirDef *
nvd_nir_subgroup_elect(NvdNirBuilder *b)
{
   if (!b) return NULL;
   return DEF(nir_elect(&b->b, 1));
}

NvdNirDef *
nvd_nir_atomic(NvdNirBuilder *b, bool shared, uint32_t op, NvdNirDef *addr,
               NvdNirDef *v, NvdNirDef *compare)
{
   unsigned bits = ND(v)->bit_size;
   if (compare) {
      if (op != nir_atomic_op_cmpxchg) return NULL;
      if (shared)
         return DEF(nir_shared_atomic_swap(&b->b, bits, ND(addr), ND(compare), ND(v), .atomic_op = op));
      return DEF(nir_global_atomic_swap(&b->b, bits, ND(addr), ND(compare), ND(v), .atomic_op = op));
   }
   if (op >= nir_atomic_op_cmpxchg) return NULL;
   if (shared)
      return DEF(nir_shared_atomic(&b->b, bits, ND(addr), ND(v), .atomic_op = op));
   return DEF(nir_global_atomic(&b->b, bits, ND(addr), ND(v), .atomic_op = op));
}

NvdNirDef *
nvd_nir_load_input(NvdNirBuilder *b, uint32_t slot, uint32_t component,
                   uint32_t count, uint32_t type)
{
   return DEF(nir_load_input(&b->b, count, nir_alu_type_get_type_size(type), nir_imm_int(&b->b, 0),
                             .component = component, .dest_type = type,
                             .io_semantics = { .location = slot, .num_slots = 1 }));
}

NvdNirDef *
nvd_nir_load_interpolated_input(NvdNirBuilder *b, uint32_t slot, uint32_t component,
                                uint32_t count, uint32_t mode, uint32_t location, NvdNirDef *arg)
{
   nir_builder *builder = &b->b;
   nir_def *bary;
   switch (location) {
   case NVD_NIR_PIXEL:
      bary = nir_load_barycentric_pixel(builder, 32, .interp_mode = mode);
      break;
   case NVD_NIR_CENTROID:
      bary = nir_load_barycentric_centroid(builder, 32, .interp_mode = mode);
      break;
   case NVD_NIR_SAMPLE:
      shader(b)->info.fs.uses_sample_shading = true;
      bary = nir_load_barycentric_sample(builder, 32, .interp_mode = mode);
      break;
   case NVD_NIR_AT_SAMPLE:
      if (!arg) return NULL;
      bary = nir_load_barycentric_at_sample(builder, 32, ND(arg), .interp_mode = mode);
      break;
   case NVD_NIR_AT_OFFSET:
      if (!arg) return NULL;
      bary = nir_load_barycentric_at_offset(builder, 32, ND(arg), .interp_mode = mode);
      break;
   default: return NULL;
   }
   return DEF(nir_load_interpolated_input(builder, count, 32, bary, nir_imm_int(builder, 0),
                                          .component = component, .dest_type = nir_type_float32,
                                          .io_semantics = { .location = slot, .num_slots = 1 }));
}

/* nir_divergence_analysis.c rejects raw load_output for vertex shaders.
 * Use one output variable per slot so nak_preprocess_nir can lower reads,
 * masked writes and control-flow merges with nir_lower_io_vars_to_temporaries.
 * For fragments these reads see the shader's own writes, never the framebuffer. */
static nir_variable *
output_var(NvdNirBuilder *b, uint32_t slot, uint32_t type)
{
   nir_shader *nir = shader(b);
   if (type != nir_type_float32 && type != nir_type_int32 && type != nir_type_uint32)
      return NULL;
   enum glsl_base_type base = nir_get_glsl_base_type_for_nir_type(type);
   nir_variable *var = nir_find_variable_with_location(nir, nir_var_shader_out, slot);
   if (var)
      return glsl_get_base_type(var->type) == base ? var : NULL;

   bool scalar = nir->info.stage == MESA_SHADER_FRAGMENT &&
                 (slot == FRAG_RESULT_DEPTH || slot == FRAG_RESULT_SAMPLE_MASK);
   return nir_create_variable_with_location(nir, nir_var_shader_out, slot,
                                            simple_type(base, scalar ? 1 : 4));
}

NvdNirDef *
nvd_nir_load_output(NvdNirBuilder *b, uint32_t slot, uint32_t component,
                    uint32_t count, uint32_t type)
{
   nir_variable *var = output_var(b, slot, type);
   if (!var || !count || count > 4 || component > 4 - count ||
       component + count > glsl_get_vector_elements(var->type))
      return NULL;
   nir_def *value = nir_load_var(&b->b, var);
   return DEF(nir_channels(&b->b, value, nir_component_mask(count) << component));
}

bool
nvd_nir_store_output(NvdNirBuilder *b, uint32_t slot, uint32_t component,
                     uint32_t type, NvdNirDef *v, uint32_t mask)
{
   nir_variable *var = output_var(b, slot, type);
   if (!var || !v || ND(v)->bit_size != 32 || !mask ||
       (mask & ~nir_component_mask(ND(v)->num_components)))
      return false;

   unsigned width = glsl_get_vector_elements(var->type);
   if (component >= width || ND(v)->num_components > width - component)
      return false;

   /* Align the value and writemask to the variable's component numbering. */
   unsigned swizzle[4] = {0};
   for (unsigned i = 0; i < ND(v)->num_components; i++)
      swizzle[component + i] = i;
   nir_def *value = nir_swizzle(&b->b, ND(v), swizzle, width);
   nir_store_var(&b->b, var, value, mask << component);
   return true;
}

/* Mesa nak_nir_lower_tex.c combines a 20-bit texture and 12-bit sampler.
 * Keep Mesa's enum values on this side of the ABI. See nir_ffi::TextureOp. */
NvdNirDef *
nvd_nir_texture_2d(NvdNirBuilder *b, uint32_t op, NvdNirDef *coord, NvdNirDef *lod)
{
   NvdNirDef *handle = nvd_nir_imm_uint(b, NVD_AIR_SAMPLE_POOL_INDEX |
                                         (NVD_AIR_SAMPLE_POOL_INDEX << 20));
   return nvd_nir_texture_2d_handle(b, op, coord, handle, op == 3 ? NULL : handle, lod);
}

NvdNirDef *
nvd_nir_texture_2d_handle(NvdNirBuilder *b, uint32_t op, NvdNirDef *coord,
                          NvdNirDef *texture, NvdNirDef *sampler, NvdNirDef *lod)
{
   static const nir_texop ops[] = { nir_texop_tex, nir_texop_txl, nir_texop_txb, nir_texop_txf };
   if (op >= 4 || !coord || !texture || (op != 0) != !!lod || (op != 3) != !!sampler)
      return NULL;
   NvdNirDef *srcs[] = {coord, texture, lod, sampler};
   uint32_t types[] = {nir_tex_src_coord, nir_tex_src_texture_handle,
                       op == 2 ? nir_tex_src_bias : nir_tex_src_lod, nir_tex_src_sampler_handle};
   if (!lod) {
      srcs[2] = sampler;
      types[2] = nir_tex_src_sampler_handle;
   }
   return nvd_nir_tex(b, ops[op], GLSL_SAMPLER_DIM_2D, false, false, nir_type_float32,
                      srcs, types, 2 + !!lod + !!sampler, 2, 0);
}

/* Mesa nak_nir_lower_tex.c::lower_txq expects the mip level and returns
 * both dimensions. Select width/height from the result in Rust. */
NvdNirDef *
nvd_nir_texture_query_2d(NvdNirBuilder *b, NvdNirDef *texture, NvdNirDef *lod)
{
   if (!texture || !lod) return NULL;
   NvdNirDef *srcs[] = {texture, lod};
   uint32_t types[] = {nir_tex_src_texture_handle, nir_tex_src_lod};
   return nvd_nir_tex(b, nir_texop_txs, GLSL_SAMPLER_DIM_2D, false, false,
                      nir_type_uint32, srcs, types, 2, 0, 0);
}

/* Mesa nir_builder_opcodes.h and nak/from_nir.rs::bindless_image_store.
 * SM75 uses the format and mip selected in the bound image descriptor. */
static bool
map_sampler_dim(uint32_t dim, enum glsl_sampler_dim *out)
{
   switch (dim) {
   case NVD_NIR_DIM_1D: *out = GLSL_SAMPLER_DIM_1D; return true;
   case NVD_NIR_DIM_2D: *out = GLSL_SAMPLER_DIM_2D; return true;
   case NVD_NIR_DIM_3D: *out = GLSL_SAMPLER_DIM_3D; return true;
   case NVD_NIR_DIM_CUBE: *out = GLSL_SAMPLER_DIM_CUBE; return true;
   case NVD_NIR_DIM_BUF: *out = GLSL_SAMPLER_DIM_BUF; return true;
   case NVD_NIR_DIM_MS: *out = GLSL_SAMPLER_DIM_MS; return true;
   default: return false;
   }
}

void
nvd_nir_image_store_2d(NvdNirBuilder *b, NvdNirDef *texture, NvdNirDef *coord,
                       NvdNirDef *value)
{
   nir_def *c = nir_pad_vector_imm_int(&b->b, ND(coord), 0, 4);
   nir_def *zero = nir_imm_int(&b->b, 0);
   nir_bindless_image_store(&b->b, ND(texture), c, zero, ND(value), zero,
                            .image_dim = GLSL_SAMPLER_DIM_2D,
                            .format = PIPE_FORMAT_NONE, .src_type = nir_type_float32);
}

void
nvd_nir_image_store(NvdNirBuilder *b, uint32_t dim, bool is_array,
                    uint32_t src_type, NvdNirDef *texture,
                    NvdNirDef *coord, NvdNirDef *value, NvdNirDef *lod)
{
   enum glsl_sampler_dim gdim;
   if (!b || !texture || !coord || !value || !map_sampler_dim(dim, &gdim))
      return;
   nir_def *c = nir_pad_vector_imm_int(&b->b, ND(coord), 0, 4);
   nir_def *zero = nir_imm_int(&b->b, 0);
   nir_def *l = lod ? ND(lod) : zero;
   nir_bindless_image_store(&b->b, ND(texture), c, zero, ND(value), l,
                            .image_dim = gdim, .image_array = is_array,
                            .format = PIPE_FORMAT_NONE,
                            .src_type = (nir_alu_type)src_type);
}

NvdNirDef *
nvd_nir_tex_ext(NvdNirBuilder *b, uint32_t op, uint32_t dim, bool is_array,
                bool is_shadow, uint32_t dest_type,
                NvdNirDef *const *srcs, const uint32_t *src_kinds,
                uint32_t src_count, uint32_t coord_components,
                uint32_t gather_component)
{
   enum glsl_sampler_dim gdim;
   if (!b || !srcs || !src_kinds || !src_count || src_count > 16 || !map_sampler_dim(dim, &gdim))
      return NULL;
   nir_texop texop;
   switch (op) {
   case NVD_NIR_TEXOP_TEX: texop = nir_texop_tex; break;
   case NVD_NIR_TEXOP_TXB: texop = nir_texop_txb; break;
   case NVD_NIR_TEXOP_TXL: texop = nir_texop_txl; break;
   case NVD_NIR_TEXOP_TXD: texop = nir_texop_txd; break;
   case NVD_NIR_TEXOP_TXF: texop = nir_texop_txf; break;
   case NVD_NIR_TEXOP_TXF_MS: texop = nir_texop_txf_ms; break;
   case NVD_NIR_TEXOP_TXS: texop = nir_texop_txs; break;
   case NVD_NIR_TEXOP_LOD: texop = nir_texop_lod; break;
   case NVD_NIR_TEXOP_TG4: texop = nir_texop_tg4; break;
   case NVD_NIR_TEXOP_QUERY_LEVELS: texop = nir_texop_query_levels; break;
   case NVD_NIR_TEXOP_TEXTURE_SAMPLES: texop = nir_texop_texture_samples; break;
   default: return NULL;
   }
   uint32_t mapped_types[16];
   for (uint32_t i = 0; i < src_count; i++) {
      switch (src_kinds[i]) {
      case NVD_NIR_TEX_SRC_COORD: mapped_types[i] = nir_tex_src_coord; break;
      case NVD_NIR_TEX_SRC_COMPARATOR: mapped_types[i] = nir_tex_src_comparator; break;
      case NVD_NIR_TEX_SRC_OFFSET: mapped_types[i] = nir_tex_src_offset; break;
      case NVD_NIR_TEX_SRC_BIAS: mapped_types[i] = nir_tex_src_bias; break;
      case NVD_NIR_TEX_SRC_LOD: mapped_types[i] = nir_tex_src_lod; break;
      case NVD_NIR_TEX_SRC_MIN_LOD: mapped_types[i] = nir_tex_src_min_lod; break;
      case NVD_NIR_TEX_SRC_MS_INDEX: mapped_types[i] = nir_tex_src_ms_index; break;
      case NVD_NIR_TEX_SRC_DDX: mapped_types[i] = nir_tex_src_ddx; break;
      case NVD_NIR_TEX_SRC_DDY: mapped_types[i] = nir_tex_src_ddy; break;
      case NVD_NIR_TEX_SRC_TEXTURE_HANDLE: mapped_types[i] = nir_tex_src_texture_handle; break;
      case NVD_NIR_TEX_SRC_SAMPLER_HANDLE: mapped_types[i] = nir_tex_src_sampler_handle; break;
      default: return NULL;
      }
   }
   return nvd_nir_tex(b, texop, gdim, is_array, is_shadow, dest_type,
                      srcs, mapped_types, src_count, coord_components, gather_component);
}

NvdNirDef *
nvd_nir_tex(NvdNirBuilder *b, uint32_t op, uint32_t dim, bool array, bool shadow,
            uint32_t type, NvdNirDef *const *srcs, const uint32_t *types, uint32_t count,
            uint32_t coord_components, uint32_t gather_component)
{
   if (!srcs || !types || !count || count > UINT8_MAX) return NULL;
   nir_tex_instr *t = nir_tex_instr_create(shader(b), count);
   if (!t) return NULL;
   t->op = (nir_texop)op;
   t->sampler_dim = (enum glsl_sampler_dim)dim;
   t->is_array = array;
   t->is_shadow = shadow;
   t->is_new_style_shadow = shadow;
   t->component = gather_component;
   t->dest_type = (nir_alu_type)type;
   t->coord_components = coord_components;
   for (uint32_t i = 0; i < count; i++)
      t->src[i] = nir_tex_src_for_ssa((nir_tex_src_type)types[i], ND(srcs[i]));
   nir_def_init(&t->instr, &t->def, nir_tex_instr_dest_size(t), nir_alu_type_get_type_size(t->dest_type));
   nir_builder_instr_insert(&b->b, &t->instr);
   return DEF(&t->def);
}

#define PASS(name, fn) bool name(NvdNirBuilder *b) { return shader(b) ? fn(shader(b)) : false; }
PASS(nvd_nir_opt_constant_folding, nir_opt_constant_folding)
PASS(nvd_nir_opt_algebraic, nir_opt_algebraic)
PASS(nvd_nir_opt_cse, nir_opt_cse)
PASS(nvd_nir_opt_copy_prop, nir_opt_copy_prop)
PASS(nvd_nir_opt_dce, nir_opt_dce)
PASS(nvd_nir_lower_vars_to_ssa, nir_lower_vars_to_ssa)
PASS(nvd_nir_lower_returns, nir_lower_returns)
bool nvd_nir_split_struct_vars(NvdNirBuilder *b, uint32_t m) { return shader(b) ? nir_split_struct_vars(shader(b), (nir_variable_mode)m) : false; }
bool nvd_nir_split_array_vars(NvdNirBuilder *b, uint32_t m) { return shader(b) ? nir_split_array_vars(shader(b), (nir_variable_mode)m) : false; }
bool nvd_nir_shrink_vec_array_vars(NvdNirBuilder *b, uint32_t m) { return shader(b) ? nir_shrink_vec_array_vars(shader(b), (nir_variable_mode)m) : false; }
bool nvd_nir_opt_sink(NvdNirBuilder *b, uint32_t x) { return shader(b) ? nir_opt_sink(shader(b), (nir_move_options)x) : false; }
bool nvd_nir_lower_indirect_derefs(NvdNirBuilder *b, uint32_t m, uint32_t n) { return shader(b) ? nir_lower_indirect_derefs_to_if_else_trees(shader(b), (nir_variable_mode)m, n) : false; }
bool
nvd_nir_lower_compute_system_values(NvdNirBuilder *b, const NvdNirLowerComputeOptions *o)
{
   /* nir.h packs its flags into bitfields. Never cast the public C ABI. */
   if (!o) return nir_lower_compute_system_values(shader(b), NULL);
   nir_lower_compute_system_values_options opts = {
      .has_base_global_invocation_id = o->has_base_global_invocation_id,
      .has_base_workgroup_id = o->has_base_workgroup_id,
      .has_global_size = o->has_global_size,
      .shuffle_local_ids_for_quad_derivatives = o->shuffle_local_ids_for_quad_derivatives,
      .lower_local_invocation_index = o->lower_local_invocation_index,
      .lower_cs_local_id_to_index = o->lower_cs_local_id_to_index,
      .lower_workgroup_id_to_index = o->lower_workgroup_id_to_index,
      .global_id_is_32bit = o->global_id_is_32bit,
      .shortcut_1d_workgroup_id = o->shortcut_1d_workgroup_id,
   };
   memcpy(opts.num_workgroups, o->num_workgroups, sizeof(opts.num_workgroups));
   return nir_lower_compute_system_values(shader(b), &opts);
}

bool nvd_nir_lower_vars_to_explicit_types(NvdNirBuilder *b, uint32_t m) { return shader(b) ? nir_lower_vars_to_explicit_types(shader(b), (nir_variable_mode)m, glsl_get_natural_size_align_bytes) : false; }
bool nvd_nir_lower_explicit_io(NvdNirBuilder *b, uint32_t m) { return shader(b) ? nir_lower_explicit_io(shader(b), (nir_variable_mode)m, nir_address_format_32bit_offset) : false; }
bool nvd_nir_remove_dead_variables(NvdNirBuilder *b, uint32_t m) { return shader(b) ? nir_remove_dead_variables(shader(b), (nir_variable_mode)m, NULL) : false; }
void nvd_nir_nak_preprocess(NvdNirBuilder *b, const NvdNakCompiler *c) { if (shader(b) && c) nak_preprocess_nir(shader(b), c->nak); }
void nvd_nir_nak_lower_before_linking(NvdNirBuilder *b, const NvdNakCompiler *c) { nak_lower_nir_before_linking(shader(b), c->nak); shader(b)->info.io_lowered = true; }

NvdNakCompiledShader *
nvd_nak_compile_shader(NvdNirBuilder *b, const NvdNakCompiler *c, bool dump, uint32_t robust)
{
   if (!shader(b) || !c) return NULL;
   bool frag = shader(b)->info.stage == MESA_SHADER_FRAGMENT;
   struct nak_fs_key key = {0};
   struct nak_shader_bin *bin = nak_compile_shader(shader(b), dump, c->nak, (nir_variable_mode)robust,
                                                   frag ? &key : NULL, false);
   if (!bin) return NULL;
   NvdNakCompiledShader *out = calloc(1, sizeof(*out));
   if (!out) { nak_shader_bin_destroy(bin); return NULL; }
   out->bin = bin;
   return out;
}
void nvd_nak_compiled_shader_destroy(NvdNakCompiledShader *s) { if (s) { nak_shader_bin_destroy(s->bin); free(s); } }
const uint8_t *nvd_nak_compiled_shader_code(const NvdNakCompiledShader *s, size_t *n) { if (!s || !s->bin) return NULL; if (n) *n = s->bin->code_size; return (const uint8_t *)s->bin->code; }
const char *nvd_nak_compiled_shader_asm(const NvdNakCompiledShader *s) { return s && s->bin ? s->bin->asm_str : NULL; }
bool
nvd_nak_compiled_shader_info(const NvdNakCompiledShader *s, NvdNakShaderInfo *o)
{
   if (!s || !s->bin || !o) return false;
   const struct nak_shader_info *i = &s->bin->info;
   memset(o, 0, sizeof(*o));
   o->stage = i->stage;
   o->sm = i->sm; o->num_gprs = i->num_gprs; o->num_control_barriers = i->num_control_barriers;
   o->max_warps_per_sm = i->max_warps_per_sm; o->num_instrs = i->num_instrs;
   o->num_static_cycles = i->num_static_cycles; o->slm_size = i->slm_size; o->crs_size = i->crs_size;
   memcpy(o->sph, i->hdr, sizeof(o->sph));
   if (i->stage == MESA_SHADER_COMPUTE) { memcpy(o->local_size, i->cs.local_size, sizeof(o->local_size)); o->smem_size = i->cs.smem_size; }
   if (i->stage == MESA_SHADER_FRAGMENT) { o->writes_depth = i->fs.writes_depth; o->early_fragment_tests = i->fs.early_fragment_tests; o->uses_sample_shading = i->fs.uses_sample_shading; }
   o->writes_layer = i->vtg.writes_layer; o->writes_point_size = i->vtg.writes_point_size;
   o->clip_enable = i->vtg.clip_enable; o->cull_enable = i->vtg.cull_enable;
   return true;
}
