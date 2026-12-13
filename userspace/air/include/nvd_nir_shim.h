/* SPDX-License-Identifier: MIT
 *
 * A deliberately small C ABI for the Mesa NIR builder and Nouveau NAK.
 * The implementation is the only place where Mesa's inline builder API is
 * included. Rust owns the opaque objects and supplies all lowering policy.
 */
#ifndef NVD_NIR_SHIM_H
#define NVD_NIR_SHIM_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct NvdNirBuilder NvdNirBuilder;
typedef struct NvdNirDef NvdNirDef;
typedef struct NvdNirVar NvdNirVar;
typedef struct NvdNirIf NvdNirIf;
typedef struct NvdNirLoop NvdNirLoop;
typedef struct NvdNakCompiler NvdNakCompiler;
typedef struct NvdNakCompiledShader NvdNakCompiledShader;

/* Values are Mesa enum values. They are passed through the ABI instead of
 * duplicating Mesa's generated enum headers in Rust. */
enum {
   NVD_NIR_STAGE_VERTEX = 0,
   NVD_NIR_STAGE_FRAGMENT = 4,
   NVD_NIR_STAGE_COMPUTE = 5,
   NVD_NIR_POSITION = 0,
   NVD_NIR_ATTRIBUTE0 = 15,
   NVD_NIR_VARYING0 = 32,
   NVD_NIR_DEPTH = 0,
   NVD_NIR_SAMPLE_MASK = 3,
   NVD_NIR_COLOR0 = 4,
};

/* Location argument for nvd_nir_load_interpolated_input. Only the last two
 * require a source (a scalar sample index or a float32x2 offset). */
enum {
   NVD_NIR_PIXEL,
   NVD_NIR_CENTROID,
   NVD_NIR_SAMPLE,
   NVD_NIR_AT_SAMPLE,
   NVD_NIR_AT_OFFSET,
};

/* Subgroup and quad shuffle / scan / reduce kinds for nvd_nir_subgroup_*. */
enum {
   NVD_NIR_SHUFFLE = 0,
   NVD_NIR_SHUFFLE_XOR = 1,
   NVD_NIR_SHUFFLE_UP = 2,
   NVD_NIR_SHUFFLE_DOWN = 3,
   NVD_NIR_QUAD_BROADCAST = 4,
   NVD_NIR_READ_INVOCATION = 5,
};

enum {
   NVD_NIR_REDUCE = 0,
   NVD_NIR_INCLUSIVE_SCAN = 1,
   NVD_NIR_EXCLUSIVE_SCAN = 2,
};

/* Stable ABI enums for extended texture / image helpers, mapped to Mesa enums
 * inside nvd_nir_shim.c. */
enum {
   NVD_NIR_DIM_1D = 0,
   NVD_NIR_DIM_2D = 1,
   NVD_NIR_DIM_3D = 2,
   NVD_NIR_DIM_CUBE = 3,
   NVD_NIR_DIM_BUF = 4,
   NVD_NIR_DIM_MS = 5,
};

enum {
   NVD_NIR_TEXOP_TEX = 0,
   NVD_NIR_TEXOP_TXB = 1,
   NVD_NIR_TEXOP_TXL = 2,
   NVD_NIR_TEXOP_TXD = 3,
   NVD_NIR_TEXOP_TXF = 4,
   NVD_NIR_TEXOP_TXF_MS = 5,
   NVD_NIR_TEXOP_TXS = 6,
   NVD_NIR_TEXOP_LOD = 7,
   NVD_NIR_TEXOP_TG4 = 8,
   NVD_NIR_TEXOP_QUERY_LEVELS = 9,
   NVD_NIR_TEXOP_TEXTURE_SAMPLES = 10,
};

enum {
   NVD_NIR_TEX_SRC_COORD = 0,
   NVD_NIR_TEX_SRC_COMPARATOR = 1,
   NVD_NIR_TEX_SRC_OFFSET = 2,
   NVD_NIR_TEX_SRC_BIAS = 3,
   NVD_NIR_TEX_SRC_LOD = 4,
   NVD_NIR_TEX_SRC_MIN_LOD = 5,
   NVD_NIR_TEX_SRC_MS_INDEX = 6,
   NVD_NIR_TEX_SRC_DDX = 7,
   NVD_NIR_TEX_SRC_DDY = 8,
   NVD_NIR_TEX_SRC_TEXTURE_HANDLE = 9,
   NVD_NIR_TEX_SRC_SAMPLER_HANDLE = 10,
};

typedef struct NvdNirLowerComputeOptions {
   bool has_base_global_invocation_id;
   bool has_base_workgroup_id;
   bool has_global_size;
   bool shuffle_local_ids_for_quad_derivatives;
   bool lower_local_invocation_index;
   bool lower_cs_local_id_to_index;
   bool lower_workgroup_id_to_index;
   bool global_id_is_32bit;
   bool shortcut_1d_workgroup_id;
   uint32_t num_workgroups[3];
} NvdNirLowerComputeOptions;

typedef struct NvdNakShaderInfo {
   uint32_t stage;
   uint8_t sm;
   uint8_t num_gprs;
   uint8_t num_control_barriers;
   uint32_t max_warps_per_sm;
   uint32_t num_instrs;
   uint64_t num_static_cycles;
   uint32_t slm_size;
   uint32_t crs_size;
   uint16_t local_size[3];
   uint16_t smem_size;
   uint32_t sph[32];             /* SPHv4/header words */
   bool writes_depth;
   bool early_fragment_tests;
   bool uses_sample_shading;
   bool writes_layer;
   bool writes_point_size;
   uint8_t clip_enable;
   uint8_t cull_enable;
} NvdNakShaderInfo;

NvdNakCompiler *nvd_nak_compiler_create(void);
void nvd_nak_compiler_destroy(NvdNakCompiler *compiler);
uint64_t nvd_nak_debug_flags(const NvdNakCompiler *compiler);

/* The builder borrows the compiler and owns all defs, variables and control
 * flow handles. Finish emitting instructions before running any passes. */
NvdNirBuilder *nvd_nir_builder_create(uint32_t stage, const NvdNakCompiler *compiler,
                                      const char *name);
void nvd_nir_builder_destroy(NvdNirBuilder *builder);
void nvd_nir_builder_set_workgroup_size(NvdNirBuilder *builder,
                                         uint32_t x, uint32_t y, uint32_t z,
                                         bool variable);
void nvd_nir_builder_set_memory(NvdNirBuilder *, uint32_t shared_bytes, uint32_t scratch_bytes);
void nvd_nir_enable_early_fragment_tests(NvdNirBuilder *builder);
void nvd_nir_shader_set_next_stage(NvdNirBuilder *builder, uint32_t stage);
void nvd_nir_shader_set_name(NvdNirBuilder *builder, const char *name);
void nvd_nir_shader_gather_info(NvdNirBuilder *builder);
void nvd_nir_shader_validate(NvdNirBuilder *builder, const char *when);
void nvd_nir_shader_print(const NvdNirBuilder *builder);

uint32_t nvd_nir_components(const NvdNirDef *);
uint32_t nvd_nir_bits(const NvdNirDef *);
NvdNirDef *nvd_nir_undef(NvdNirBuilder *, uint32_t components, uint32_t bits);
NvdNirDef *nvd_nir_imm_bool(NvdNirBuilder *, bool value);
NvdNirDef *nvd_nir_imm_int(NvdNirBuilder *, int32_t value);
NvdNirDef *nvd_nir_imm_uint(NvdNirBuilder *, uint32_t value);
NvdNirDef *nvd_nir_imm_int64(NvdNirBuilder *, int64_t value);
NvdNirDef *nvd_nir_imm_uint64(NvdNirBuilder *, uint64_t value);
NvdNirDef *nvd_nir_imm_float(NvdNirBuilder *, float value);
NvdNirDef *nvd_nir_imm_double(NvdNirBuilder *, double value);
NvdNirDef *nvd_nir_imm_zero(NvdNirBuilder *, uint32_t components, uint32_t bits);
NvdNirDef *nvd_nir_build_imm_raw(NvdNirBuilder *, uint32_t components, uint32_t bits,
                                 const uint64_t *lanes);
/* Resolve by name using the installed generated nir_op_infos table. */
uint32_t nvd_nir_opcode(const char *name);
NvdNirDef *nvd_nir_alu(NvdNirBuilder *, uint32_t op, NvdNirDef *a, NvdNirDef *b,
                       NvdNirDef *c, NvdNirDef *d);
NvdNirDef *nvd_nir_alu_array(NvdNirBuilder *, uint32_t op, NvdNirDef *const *srcs,
                             uint32_t count);
NvdNirDef *nvd_nir_vec(NvdNirBuilder *, NvdNirDef *const *components, uint32_t count);
NvdNirDef *nvd_nir_channel(NvdNirBuilder *, NvdNirDef *, uint32_t channel);
NvdNirDef *nvd_nir_trim_vector(NvdNirBuilder *, NvdNirDef *, uint32_t components);
NvdNirDef *nvd_nir_pad_vector_imm_int(NvdNirBuilder *, NvdNirDef *, uint32_t components,
                                      int32_t value);
NvdNirDef *nvd_nir_vector_extract(NvdNirBuilder *, NvdNirDef *, NvdNirDef *index);
NvdNirDef *nvd_nir_vector_insert(NvdNirBuilder *, NvdNirDef *, NvdNirDef *, NvdNirDef *index);
NvdNirDef *nvd_nir_convert(NvdNirBuilder *, NvdNirDef *, uint32_t src_type,
                           uint32_t dst_type, uint32_t rounding);
NvdNirDef *nvd_nir_bitcast_vector(NvdNirBuilder *, NvdNirDef *, uint32_t dst_bits);

NvdNirDef *nvd_nir_load_system_value(NvdNirBuilder *, uint32_t intrinsic,
                                     int32_t index, uint32_t components, uint32_t bits);

NvdNirDef *nvd_nir_load_local_invocation_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_local_invocation_index(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_workgroup_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_workgroup_size(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_num_workgroups(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_global_invocation_id(NvdNirBuilder *, uint32_t bits);
NvdNirDef *nvd_nir_load_base_global_invocation_id(NvdNirBuilder *, uint32_t bits);
NvdNirDef *nvd_nir_load_base_workgroup_id(NvdNirBuilder *, uint32_t bits);
NvdNirDef *nvd_nir_load_subgroup_invocation(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_subgroup_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_num_subgroups(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_vertex_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_instance_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_frag_coord(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_base_vertex(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_base_instance(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_primitive_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_front_face(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_sample_id(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_sample_mask_in(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_sample_pos(NvdNirBuilder *);
NvdNirDef *nvd_nir_load_point_coord(NvdNirBuilder *);
NvdNirDef *nvd_nir_is_helper_invocation(NvdNirBuilder *);
NvdNirDef *nvd_nir_ddx(NvdNirBuilder *, NvdNirDef *, uint32_t bits);
NvdNirDef *nvd_nir_ddy(NvdNirBuilder *, NvdNirDef *, uint32_t bits);
NvdNirDef *nvd_nir_normalize(NvdNirBuilder *, NvdNirDef *);
NvdNirDef *nvd_nir_cross3(NvdNirBuilder *, NvdNirDef *, NvdNirDef *);
NvdNirDef *nvd_nir_atan2(NvdNirBuilder *, NvdNirDef *, NvdNirDef *);
NvdNirDef *nvd_nir_smoothstep(NvdNirBuilder *, NvdNirDef *, NvdNirDef *, NvdNirDef *);
void nvd_nir_discard_fragment(NvdNirBuilder *);

NvdNirVar *nvd_nir_variable_create(NvdNirBuilder *, uint32_t mode, uint32_t base_type,
                                    uint32_t components, const char *name);
NvdNirVar *nvd_nir_local_variable_create(NvdNirBuilder *, uint32_t base_type,
                                         uint32_t components, const char *name);
NvdNirVar *nvd_nir_local_array_create(NvdNirBuilder *, uint32_t base_type,
                                      uint32_t components, uint32_t count, const char *name);
void nvd_nir_var_set_location(NvdNirVar *, int32_t location);
void nvd_nir_var_set_interpolation(NvdNirVar *, uint32_t interpolation);
void nvd_nir_var_set_index(NvdNirVar *, int32_t index);
NvdNirDef *nvd_nir_load_var(NvdNirBuilder *, NvdNirVar *);
NvdNirDef *nvd_nir_load_array_var(NvdNirBuilder *, NvdNirVar *, NvdNirDef *index);
void nvd_nir_store_var(NvdNirBuilder *, NvdNirVar *, NvdNirDef *, uint32_t writemask);
void nvd_nir_store_array_var(NvdNirBuilder *, NvdNirVar *, NvdNirDef *, NvdNirDef *, uint32_t);

NvdNirIf *nvd_nir_push_if(NvdNirBuilder *, NvdNirDef *condition);
NvdNirIf *nvd_nir_push_else(NvdNirBuilder *, NvdNirIf *);
void nvd_nir_pop_if(NvdNirBuilder *, NvdNirIf *);
NvdNirDef *nvd_nir_if_phi(NvdNirBuilder *, NvdNirDef *, NvdNirDef *);
NvdNirLoop *nvd_nir_push_loop(NvdNirBuilder *);
void nvd_nir_pop_loop(NvdNirBuilder *, NvdNirLoop *);
void nvd_nir_finish_control_flow(NvdNirBuilder *);
void nvd_nir_jump(NvdNirBuilder *, uint32_t jump_type);

/* AIR buffer descriptors are 64-bit addresses in cbuf 0, as in
 * bridge/nvd_air_compiler.c. Byte offsets and scratch/shared pointers are u32. */
NvdNirDef *nvd_nir_load_buffer_addr(NvdNirBuilder *, uint32_t binding);
NvdNirDef *nvd_nir_load_cbuf(NvdNirBuilder *, uint32_t index, NvdNirDef *offset,
                              uint32_t components, uint32_t bits, uint32_t align);
NvdNirDef *nvd_nir_load_global(NvdNirBuilder *, NvdNirDef *, uint32_t, uint32_t, uint32_t, bool);
NvdNirDef *nvd_nir_load_shared(NvdNirBuilder *, NvdNirDef *, uint32_t, uint32_t, uint32_t, bool);
NvdNirDef *nvd_nir_load_scratch(NvdNirBuilder *, NvdNirDef *, uint32_t, uint32_t, uint32_t);
void nvd_nir_store_global(NvdNirBuilder *, NvdNirDef *addr, NvdNirDef *value, uint32_t align, bool vol);
void nvd_nir_store_shared(NvdNirBuilder *, NvdNirDef *addr, NvdNirDef *value, uint32_t align, bool vol);
void nvd_nir_store_scratch(NvdNirBuilder *, NvdNirDef *addr, NvdNirDef *value, uint32_t align);
void nvd_nir_barrier(NvdNirBuilder *, bool synchronize, uint32_t scope,
                     uint32_t semantics, uint32_t modes);
void nvd_nir_barrier_ex(NvdNirBuilder *, uint32_t exec_scope, uint32_t mem_scope,
                        uint32_t semantics, uint32_t modes);
NvdNirDef *nvd_nir_subgroup_shuffle(NvdNirBuilder *, uint32_t kind, NvdNirDef *val,
                                    NvdNirDef *idx);
NvdNirDef *nvd_nir_subgroup_read_first(NvdNirBuilder *, NvdNirDef *val);
NvdNirDef *nvd_nir_subgroup_reduce(NvdNirBuilder *, uint32_t kind, uint32_t nir_op,
                                   NvdNirDef *val);
NvdNirDef *nvd_nir_subgroup_ballot(NvdNirBuilder *, NvdNirDef *cond);
NvdNirDef *nvd_nir_subgroup_vote_any(NvdNirBuilder *, NvdNirDef *cond);
NvdNirDef *nvd_nir_subgroup_vote_all(NvdNirBuilder *, NvdNirDef *cond);
NvdNirDef *nvd_nir_subgroup_elect(NvdNirBuilder *);
NvdNirDef *nvd_nir_atomic(NvdNirBuilder *, bool shared, uint32_t op, NvdNirDef *addr,
                           NvdNirDef *value, NvdNirDef *compare);
NvdNirDef *nvd_nir_load_input(NvdNirBuilder *, uint32_t slot, uint32_t component,
                               uint32_t count, uint32_t type);
NvdNirDef *nvd_nir_load_interpolated_input(NvdNirBuilder *, uint32_t slot, uint32_t component,
                                           uint32_t count, uint32_t mode, uint32_t location,
                                           NvdNirDef *sample_or_offset);
/* Output accesses share a typed variable per slot. Reads observe only this
 * invocation's writes. Invalid component ranges or types return NULL/false. */
NvdNirDef *nvd_nir_load_output(NvdNirBuilder *, uint32_t slot, uint32_t component,
                                uint32_t count, uint32_t type);
bool nvd_nir_store_output(NvdNirBuilder *, uint32_t slot, uint32_t component,
                          uint32_t type, NvdNirDef *value, uint32_t mask);

NvdNirDef *nvd_nir_texture_2d(NvdNirBuilder *, uint32_t op, NvdNirDef *coord, NvdNirDef *lod);
NvdNirDef *nvd_nir_texture_2d_handle(NvdNirBuilder *, uint32_t op,
                                      NvdNirDef *coord, NvdNirDef *texture,
                                      NvdNirDef *sampler, NvdNirDef *lod);
NvdNirDef *nvd_nir_texture_query_2d(NvdNirBuilder *, NvdNirDef *texture,
                                    NvdNirDef *lod);
void nvd_nir_image_store_2d(NvdNirBuilder *, NvdNirDef *texture,
                            NvdNirDef *coord, NvdNirDef *value);
void nvd_nir_image_store(NvdNirBuilder *, uint32_t dim, bool is_array,
                         uint32_t src_type, NvdNirDef *texture,
                         NvdNirDef *coord, NvdNirDef *value, NvdNirDef *lod);
NvdNirDef *nvd_nir_tex_ext(NvdNirBuilder *, uint32_t op, uint32_t dim, bool is_array,
                           bool is_shadow, uint32_t dest_type,
                           NvdNirDef *const *srcs, const uint32_t *src_kinds,
                           uint32_t src_count, uint32_t coord_components,
                           uint32_t gather_component);
NvdNirDef *nvd_nir_tex(NvdNirBuilder *, uint32_t op, uint32_t sampler_dim, bool is_array,
                       bool is_shadow, uint32_t dest_type, NvdNirDef *const *srcs,
                       const uint32_t *src_types, uint32_t src_count,
                       uint32_t coord_components, uint32_t gather_component);

bool nvd_nir_opt_constant_folding(NvdNirBuilder *);
bool nvd_nir_opt_algebraic(NvdNirBuilder *);
bool nvd_nir_opt_cse(NvdNirBuilder *);
bool nvd_nir_opt_copy_prop(NvdNirBuilder *);
bool nvd_nir_opt_dce(NvdNirBuilder *);
bool nvd_nir_opt_sink(NvdNirBuilder *, uint32_t move_bits);
bool nvd_nir_lower_vars_to_ssa(NvdNirBuilder *);
bool nvd_nir_lower_returns(NvdNirBuilder *);
bool nvd_nir_split_struct_vars(NvdNirBuilder *, uint32_t modes);
bool nvd_nir_split_array_vars(NvdNirBuilder *, uint32_t modes);
bool nvd_nir_shrink_vec_array_vars(NvdNirBuilder *, uint32_t modes);
bool nvd_nir_lower_indirect_derefs(NvdNirBuilder *, uint32_t modes, uint32_t max_array_len);
bool nvd_nir_lower_compute_system_values(NvdNirBuilder *, const NvdNirLowerComputeOptions *);
bool nvd_nir_lower_vars_to_explicit_types(NvdNirBuilder *, uint32_t modes);
bool nvd_nir_lower_explicit_io(NvdNirBuilder *, uint32_t modes);
bool nvd_nir_remove_dead_variables(NvdNirBuilder *, uint32_t modes);
void nvd_nir_nak_preprocess(NvdNirBuilder *, const NvdNakCompiler *);
void nvd_nir_nak_lower_before_linking(NvdNirBuilder *, const NvdNakCompiler *);

/* After preprocessing, lowering and gathering info, compile once. The caller
 * retains the builder and compiler. The returned binary owns its code and
 * assembly until nvd_nak_compiled_shader_destroy, independently of both. */
NvdNakCompiledShader *nvd_nak_compile_shader(NvdNirBuilder *, const NvdNakCompiler *,
                                              bool dump_asm, uint32_t robust2_modes);
void nvd_nak_compiled_shader_destroy(NvdNakCompiledShader *);
const uint8_t *nvd_nak_compiled_shader_code(const NvdNakCompiledShader *, size_t *size);
const char *nvd_nak_compiled_shader_asm(const NvdNakCompiledShader *);
bool nvd_nak_compiled_shader_info(const NvdNakCompiledShader *, NvdNakShaderInfo *out);

#ifdef __cplusplus
}
#endif
#endif
