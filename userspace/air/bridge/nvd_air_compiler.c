/* SPDX-License-Identifier: MIT
 *
 * Reusable Apple AIR -> Mesa NIR -> NAK -> Turing SM 75 SASS compiler library.
 *
 * Links against:
 *   - libnvd_air.a (clean-room Rust LLVM bitstream / AIR parser)
 *   - Mesa 26.3.1 libnir.a + libnak.a + libnak_rs.a ($HOME/nvd-build/mesa)
 *
 * Binding convention (matches userspace/tools/nvd-shaderc/nvd-shaderc.c):
 *   Metal [[buffer(b)]] occupies bytes 8*b .. 8*b+7 of constant buffer 0,
 *   holding the 64-bit GPU virtual address of the buffer.
 */

#include "nvd_air_compiler.h"
#include "nvd_air.h"

#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "compiler/glsl_types.h"
#include "compiler/nir/nir_builder.h"
#include "nouveau/compiler/nak.h"
#include "nouveau/headers/nv_device_info.h"
#include "util/ralloc.h"

/* NAK's sample and printf constant offsets are unused by compute shaders. */
const struct nak_constant_offset_info nak_const_offsets_base = {0};
const struct nak_constant_offset_info nak_const_offsets_turing_graphics = {0};

enum {
   DESCRIPTOR_CBUF = 0,
   DESCRIPTOR_BYTES = 8,
   DEFAULT_LOCAL_SIZE_X = 64,
};

static pthread_mutex_t g_compiler_lock = PTHREAD_MUTEX_INITIALIZER;

typedef struct lower_ctx {
   const nvd_air_module_t *mod;
   uint32_t kidx;
   nir_builder *b;
   nir_variable *output;
   nir_def **vals;
   nir_def **sample_colors;
   uint32_t texture_id, sampler_id;
   bool samples_texture_0;
   uint32_t *shared_offsets;
   uint32_t num_vals;
   nir_block **blocks;
   uint32_t *worklist;
   uint32_t num_reachable;
   uint32_t num_bbs;
   char error[256];
} lower_ctx_t;

static void
set_err(char *buf, size_t len, const char *msg)
{
   if (buf && len > 0)
      snprintf(buf, len, "%s", msg ? msg : "unknown error");
}

static bool
is_fp_type(const nvd_air_type_t *t)
{
   if (t->kind == NVD_AIR_TYPE_HALF || t->kind == NVD_AIR_TYPE_FLOAT ||
       t->kind == NVD_AIR_TYPE_DOUBLE)
      return true;
   if (t->kind == NVD_AIR_TYPE_VECTOR &&
       (t->elem_kind == NVD_AIR_TYPE_HALF || t->elem_kind == NVD_AIR_TYPE_FLOAT ||
        t->elem_kind == NVD_AIR_TYPE_DOUBLE))
      return true;
   return false;
}

static unsigned
type_num_components(const nvd_air_type_t *t)
{
   if (t->kind == NVD_AIR_TYPE_VECTOR && t->vec_len > 0)
      return t->vec_len;
   return 1;
}

static unsigned
type_bit_size(const nvd_air_type_t *t)
{
   if (t->kind == NVD_AIR_TYPE_POINTER)
      return t->addr_space == 0 || t->addr_space == 3 ? 32 : 64;
   if (t->kind == NVD_AIR_TYPE_VECTOR)
      return t->elem_bits ? t->elem_bits : 32;
   return t->bit_width ? t->bit_width : 32;
}

static bool
supported_value_type(const nvd_air_type_t *type)
{
   unsigned bits = type_bit_size(type);
   if (type->kind < NVD_AIR_TYPE_INT || type->kind > NVD_AIR_TYPE_VECTOR)
      return false;
   if (type->kind == NVD_AIR_TYPE_POINTER && type->addr_space > 3)
      return false;
   if (type->kind == NVD_AIR_TYPE_VECTOR &&
       (type->vec_len == 0 || type->elem_kind < NVD_AIR_TYPE_INT ||
        type->elem_kind > NVD_AIR_TYPE_DOUBLE))
      return false;
   return nir_num_components_valid(type_num_components(type)) &&
          (bits == 1 || bits == 8 || bits == 16 || bits == 32 || bits == 64);
}

static bool
allocate_bytes(uint32_t *used, uint64_t size, uint32_t align,
               uint32_t limit, uint32_t *offset)
{
   if (!size || !align || (align & (align - 1)))
      return false;
   uint64_t mask = (uint64_t)align - 1;
   uint64_t base = ((uint64_t)*used + mask) & ~mask;
   if (base > limit || size > limit - base)
      return false;
   *offset = (uint32_t)base;
   *used = (uint32_t)(base + size);
   return true;
}

static nir_def *
allocate_shared(lower_ctx_t *ctx, uint32_t val_id, uint32_t size, uint32_t align)
{
   uint32_t base;
   /* Mesa nak.h stores compute smem_size as uint16_t. */
   if (!allocate_bytes(&ctx->b->shader->info.shared_size, size, align,
                       UINT16_MAX, &base)) {
      snprintf(ctx->error, sizeof(ctx->error),
               "invalid or oversized threadgroup allocation for value %u", val_id);
      return NULL;
   }
   ctx->shared_offsets[val_id] = base + 1;
   return nir_imm_int(ctx->b, base);
}

static nir_def *
load_buffer_addr(nir_builder *b, uint32_t binding)
{
   nir_def *words = nir_ldc_nv(b, 2, 32, nir_imm_int(b, DESCRIPTOR_CBUF),
                               nir_imm_int(b, binding * DESCRIPTOR_BYTES),
                               .align_mul = DESCRIPTOR_BYTES);
   return nir_pack_64_2x32(b, words);
}

static nir_def *
get_val(lower_ctx_t *ctx, uint32_t val_id)
{
   if (val_id < ctx->num_vals && ctx->vals[val_id])
      return ctx->vals[val_id];

   nvd_air_value_info_t vi;
   if (!nvd_air_value_info(ctx->mod, ctx->kidx, val_id, &vi)) {
      snprintf(ctx->error, sizeof(ctx->error), "value ID %u out of range", val_id);
      return NULL;
   }
   if (vi.kind == NVD_AIR_VALUE_SSA) {
      snprintf(ctx->error, sizeof(ctx->error),
               "referenced SSA value %u was not lowered before use", val_id);
      return NULL;
   }

   if (!supported_value_type(&vi.type) || vi.kind == NVD_AIR_VALUE_UNSUPPORTED) {
      snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR value %u", val_id);
      return NULL;
   }

   nir_builder *b = ctx->b;
   unsigned bits = type_bit_size(&vi.type);
   unsigned comps = type_num_components(&vi.type);
   if (vi.kind == NVD_AIR_VALUE_SHARED_GLOBAL) {
      /* Materialize the offset at each use so it dominates its use. */
      if (ctx->shared_offsets[val_id])
         return nir_imm_int(b, ctx->shared_offsets[val_id] - 1);
      return allocate_shared(ctx, val_id, vi.type.byte_size, vi.storage_align);
   }

   if (vi.kind == NVD_AIR_VALUE_CONST_GEP) {
      nvd_air_value_info_t base;
      if (!nvd_air_value_info(ctx->mod, ctx->kidx, vi.gep_base, &base) ||
          base.kind != NVD_AIR_VALUE_SHARED_GLOBAL || vi.type.addr_space != 3) {
         snprintf(ctx->error, sizeof(ctx->error),
                  "unsupported constant GEP base for AIR value %u", val_id);
         return NULL;
      }
      nir_def *ptr = get_val(ctx, vi.gep_base);
      return ptr ? nir_iadd_imm(b, ptr, vi.gep_offset) : NULL;
   }

   if (vi.kind == NVD_AIR_VALUE_UNDEF)
      return nir_undef(b, comps, bits);

   nir_const_value lanes[NIR_MAX_VEC_COMPONENTS];
   bool undef[NIR_MAX_VEC_COMPONENTS];
   bool all_defined = true;
   for (unsigned i = 0; i < comps; i++) {
      uint64_t raw;
      if (!nvd_air_constant_lane(ctx->mod, ctx->kidx, val_id, i, &raw, &undef[i])) {
         snprintf(ctx->error, sizeof(ctx->error), "invalid AIR constant %u", val_id);
         return NULL;
      }
      all_defined &= !undef[i];
      lanes[i] = nir_const_value_for_raw_uint(raw, bits);
   }
   if (all_defined)
      return nir_build_imm(b, comps, bits, lanes);

   nir_def *defs[NIR_MAX_VEC_COMPONENTS];
   for (unsigned i = 0; i < comps; i++)
      defs[i] = undef[i] ? nir_undef(b, 1, bits) : nir_build_imm(b, 1, bits, &lanes[i]);
   return nir_vec(b, defs, comps);
}

static void
set_val(lower_ctx_t *ctx, uint32_t val_id, nir_def *def)
{
   if (val_id < ctx->num_vals)
      ctx->vals[val_id] = def;
}

static nir_def *
lower_binop(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_def *lhs = get_val(ctx, ins->operands[0]);
   nir_def *rhs = get_val(ctx, ins->operands[1]);
   if (!lhs || !rhs)
      return NULL;

   bool fp = is_fp_type(&ins->result_type);
   nir_builder *b = ctx->b;

   if (fp) {
      switch (ins->subop) {
      case NVD_AIR_BINOP_ADD:  return nir_fadd(b, lhs, rhs);
      case NVD_AIR_BINOP_SUB:  return nir_fsub(b, lhs, rhs);
      case NVD_AIR_BINOP_MUL:  return nir_fmul(b, lhs, rhs);
      case NVD_AIR_BINOP_SDIV: return nir_fdiv(b, lhs, rhs);
      case NVD_AIR_BINOP_SREM: return nir_frem(b, lhs, rhs);
      default:
         snprintf(ctx->error, sizeof(ctx->error),
                  "unsupported floating-point binop %u", ins->subop);
         return NULL;
      }
   } else {
      switch (ins->subop) {
      case NVD_AIR_BINOP_ADD:  return nir_iadd(b, lhs, rhs);
      case NVD_AIR_BINOP_SUB:  return nir_isub(b, lhs, rhs);
      case NVD_AIR_BINOP_MUL:  return nir_imul(b, lhs, rhs);
      case NVD_AIR_BINOP_UDIV: return nir_udiv(b, lhs, rhs);
      case NVD_AIR_BINOP_SDIV: return nir_idiv(b, lhs, rhs);
      case NVD_AIR_BINOP_UREM: return nir_umod(b, lhs, rhs);
      case NVD_AIR_BINOP_SREM: return nir_irem(b, lhs, rhs);
      case NVD_AIR_BINOP_SHL:  return nir_ishl(b, lhs, rhs);
      case NVD_AIR_BINOP_LSHR: return nir_ushr(b, lhs, rhs);
      case NVD_AIR_BINOP_ASHR: return nir_ishr(b, lhs, rhs);
      case NVD_AIR_BINOP_AND:  return nir_iand(b, lhs, rhs);
      case NVD_AIR_BINOP_OR:   return nir_ior(b, lhs, rhs);
      case NVD_AIR_BINOP_XOR:  return nir_ixor(b, lhs, rhs);
      default:
         snprintf(ctx->error, sizeof(ctx->error),
                  "unsupported integer binop %u", ins->subop);
         return NULL;
      }
   }
}

static nir_def *
lower_cast(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_def *src = get_val(ctx, ins->operands[0]);
   if (!src)
      return NULL;

   unsigned dst_bits = type_bit_size(&ins->result_type);
   nir_builder *b = ctx->b;

   switch (ins->subop) {
   case NVD_AIR_CAST_ZEXT:
   case NVD_AIR_CAST_TRUNC:
      return nir_u2uN(b, src, dst_bits);
   case NVD_AIR_CAST_SEXT:
      return nir_i2iN(b, src, dst_bits);
   case NVD_AIR_CAST_UITOFP:
      return nir_u2fN(b, src, dst_bits);
   case NVD_AIR_CAST_SITOFP:
      return nir_i2fN(b, src, dst_bits);
   case NVD_AIR_CAST_FPTOUI:
      return nir_f2uN(b, src, dst_bits);
   case NVD_AIR_CAST_FPTOSI:
      return nir_f2iN(b, src, dst_bits);
   case NVD_AIR_CAST_FPEXT:
   case NVD_AIR_CAST_FPTRUNC:
      return nir_f2fN(b, src, dst_bits);
   case NVD_AIR_CAST_BITCAST: {
      unsigned comps = type_num_components(&ins->result_type);
      if (src->num_components * src->bit_size != comps * dst_bits) {
         snprintf(ctx->error, sizeof(ctx->error), "invalid AIR bitcast width");
         return NULL;
      }
      return nir_bitcast_vector(b, src, dst_bits);
   }
   case NVD_AIR_CAST_PTRTOINT:
   case NVD_AIR_CAST_INTTOPTR:
      return nir_u2uN(b, src, dst_bits);
   case NVD_AIR_CAST_ADDRSPACECAST: {
      nvd_air_value_info_t source;
      if (nvd_air_value_info(ctx->mod, ctx->kidx, ins->operands[0], &source) &&
          (source.type.addr_space == 1 || source.type.addr_space == 2) &&
          (ins->result_type.addr_space == 1 || ins->result_type.addr_space == 2))
         return src;
      snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR address space cast");
      return NULL;
   }
   default:
      snprintf(ctx->error, sizeof(ctx->error),
               "unsupported cast opcode %u", ins->subop);
      return NULL;
   }
}

static nir_def *
lower_icmp(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_def *lhs = get_val(ctx, ins->operands[0]);
   nir_def *rhs = get_val(ctx, ins->operands[1]);
   if (!lhs || !rhs)
      return NULL;

   nir_builder *b = ctx->b;
   switch (ins->subop) {
   case NVD_AIR_ICMP_EQ:  return nir_ieq(b, lhs, rhs);
   case NVD_AIR_ICMP_NE:  return nir_ine(b, lhs, rhs);
   case NVD_AIR_ICMP_UGT: return nir_ult(b, rhs, lhs);
   case NVD_AIR_ICMP_UGE: return nir_uge(b, lhs, rhs);
   case NVD_AIR_ICMP_ULT: return nir_ult(b, lhs, rhs);
   case NVD_AIR_ICMP_ULE: return nir_uge(b, rhs, lhs);
   case NVD_AIR_ICMP_SGT: return nir_ilt(b, rhs, lhs);
   case NVD_AIR_ICMP_SGE: return nir_ige(b, lhs, rhs);
   case NVD_AIR_ICMP_SLT: return nir_ilt(b, lhs, rhs);
   case NVD_AIR_ICMP_SLE: return nir_ige(b, rhs, lhs);
   default:
      snprintf(ctx->error, sizeof(ctx->error),
               "unsupported icmp predicate %u", ins->subop);
      return NULL;
   }
}

static nir_def *
lower_fcmp(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_def *lhs = get_val(ctx, ins->operands[0]);
   nir_def *rhs = get_val(ctx, ins->operands[1]);
   if (!lhs || !rhs)
      return NULL;

   nir_builder *b = ctx->b;
   switch (ins->subop) {
   case NVD_AIR_FCMP_OEQ:
   case NVD_AIR_FCMP_UEQ: return nir_feq(b, lhs, rhs);
   case NVD_AIR_FCMP_ONE:
   case NVD_AIR_FCMP_UNE: return nir_fneu(b, lhs, rhs);
   case NVD_AIR_FCMP_OGT:
   case NVD_AIR_FCMP_UGT: return nir_flt(b, rhs, lhs);
   case NVD_AIR_FCMP_OGE:
   case NVD_AIR_FCMP_UGE: return nir_fge(b, lhs, rhs);
   case NVD_AIR_FCMP_OLT:
   case NVD_AIR_FCMP_ULT: return nir_flt(b, lhs, rhs);
   case NVD_AIR_FCMP_OLE:
   case NVD_AIR_FCMP_ULE: return nir_fge(b, rhs, lhs);
   case NVD_AIR_FCMP_TRUE:
   case NVD_AIR_FCMP_FALSE:
      return nir_replicate(b, nir_imm_bool(b, ins->subop == NVD_AIR_FCMP_TRUE),
                           lhs->num_components);
   default:
      snprintf(ctx->error, sizeof(ctx->error),
               "unsupported fcmp predicate %u", ins->subop);
      return NULL;
   }
}

static nir_def *
lower_gep(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_def *ptr = get_val(ctx, ins->operands[0]);
   if (!ptr)
      return NULL;
   if (ptr->num_components != 1 || ptr->bit_size != type_bit_size(&ins->result_type))
      return NULL;

   nir_builder *b = ctx->b;
   for (uint32_t i = 1; i < ins->num_operands; i++) {
      uint32_t stride = ins->gep_strides[i - 1];
      if (!stride) {
         snprintf(ctx->error, sizeof(ctx->error), "unsupported GEP layout");
         return NULL;
      }
      nir_def *idx = get_val(ctx, ins->operands[i]);
      if (!idx || idx->num_components != 1)
         return NULL;
      idx = nir_i2iN(b, idx, ptr->bit_size);
      ptr = nir_iadd(b, ptr, nir_imul_imm(b, idx, stride));
   }
   return ptr;
}

static nir_def *
lower_alloca(lower_ctx_t *ctx, uint32_t bb_idx, const nvd_air_instr_t *ins)
{
   nvd_air_value_info_t count;
   uint32_t offset;
   if (bb_idx != 0 || ins->result_type.addr_space != 0 ||
       !nvd_air_value_info(ctx->mod, ctx->kidx, ins->operands[0], &count) ||
       count.kind != NVD_AIR_VALUE_CONSTANT || count.type.kind != NVD_AIR_TYPE_INT ||
       count.const_bits > UINT32_MAX ||
       !allocate_bytes(&ctx->b->shader->scratch_size,
                       count.const_bits * ins->elem_size_bytes, ins->align,
                       UINT32_MAX, &offset)) {
      snprintf(ctx->error, sizeof(ctx->error), "unsupported non-static or unsized ALLOCA");
      return NULL;
   }
   return nir_imm_int(ctx->b, offset);
}

static bool
get_pointer_info(lower_ctx_t *ctx, uint32_t id, nvd_air_type_t *type)
{
   nvd_air_value_info_t vi;
   if (!nvd_air_value_info(ctx->mod, ctx->kidx, id, &vi) ||
       vi.type.kind != NVD_AIR_TYPE_POINTER || !supported_value_type(&vi.type)) {
      snprintf(ctx->error, sizeof(ctx->error), "invalid pointer value %u", id);
      return false;
   }
   *type = vi.type;
   return true;
}

static nir_def *
lower_load(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nvd_air_type_t ptr_type;
   if (!get_pointer_info(ctx, ins->operands[0], &ptr_type))
      return NULL;
   nir_def *ptr = get_val(ctx, ins->operands[0]);
   if (!ptr)
      return NULL;

   nir_builder *b = ctx->b;
   unsigned comps = type_num_components(&ins->result_type);
   unsigned bits = type_bit_size(&ins->result_type);
   if (bits < 8 || (ins->result_type.kind == NVD_AIR_TYPE_POINTER &&
                    ins->result_type.addr_space != 1 && ins->result_type.addr_space != 2))
      return NULL;
   unsigned align = ins->align ? ins->align : bits / 8;
   enum gl_access_qualifier access = ins->flags ? ACCESS_VOLATILE : 0;
   switch (ptr_type.addr_space) {
   case 0:
      return nir_load_scratch(b, comps, bits, ptr, .align_mul = align, .access = access);
   case 3:
      return nir_load_shared(b, comps, bits, ptr, .align_mul = align, .access = access);
   default:
      return nir_build_load_global(b, comps, bits, ptr, .align_mul = align, .access = access);
   }
}

static bool
lower_store(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nvd_air_type_t ptr_type;
   if (!get_pointer_info(ctx, ins->operands[0], &ptr_type))
      return false;
   nvd_air_value_info_t stored;
   if (!nvd_air_value_info(ctx->mod, ctx->kidx, ins->operands[1], &stored))
      return false;
   nir_def *ptr = get_val(ctx, ins->operands[0]);
   nir_def *val = get_val(ctx, ins->operands[1]);
   if (!ptr || !val)
      return false;
   if (val->bit_size < 8 || ptr_type.addr_space == 2 ||
       (stored.type.kind == NVD_AIR_TYPE_POINTER && val->bit_size != 64) ||
       (ptr_type.addr_space == 0 && ins->flags)) {
      snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR store type or address space");
      return false;
   }
   nir_builder *b = ctx->b;
   unsigned align = ins->align ? ins->align : val->bit_size / 8;
   enum gl_access_qualifier access = ins->flags ? ACCESS_VOLATILE : 0;
   switch (ptr_type.addr_space) {
   case 0:
      nir_store_scratch(b, val, ptr, .align_mul = align);
      break;
   case 3:
      nir_store_shared(b, val, ptr, .align_mul = align, .access = access);
      break;
   default:
      nir_build_store_global(b, val, ptr, .align_mul = align, .access = access);
      break;
   }
   return true;
}

static nir_def *
lower_shuffle(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_def *lhs = get_val(ctx, ins->operands[0]);
   nir_def *rhs = get_val(ctx, ins->operands[1]);
   if (!lhs || !rhs || lhs->bit_size != rhs->bit_size ||
       lhs->num_components != rhs->num_components)
      return NULL;

   unsigned comps = type_num_components(&ins->result_type);
   nir_def *lanes[NIR_MAX_VEC_COMPONENTS];
   for (unsigned i = 0; i < comps; i++) {
      uint64_t lane;
      bool undef;
      if (!nvd_air_constant_lane(ctx->mod, ctx->kidx, ins->operands[2], i, &lane, &undef)) {
         snprintf(ctx->error, sizeof(ctx->error), "invalid shufflevector mask");
         return NULL;
      }
      if (undef || lane == UINT32_MAX || lane == UINT64_MAX) {
         lanes[i] = nir_undef(ctx->b, 1, lhs->bit_size);
      } else if (lane < lhs->num_components) {
         lanes[i] = nir_channel(ctx->b, lhs, lane);
      } else if (lane - lhs->num_components < rhs->num_components) {
         lanes[i] = nir_channel(ctx->b, rhs, lane - lhs->num_components);
      } else {
         snprintf(ctx->error, sizeof(ctx->error), "shufflevector lane out of range");
         return NULL;
      }
   }
   return nir_vec(ctx->b, lanes, comps);
}

static bool
intrinsic_is(const char *name, const char *op)
{
   size_t len = strlen(op);
   return strncmp(name, op, len) == 0 && name[len] == '.';
}

static nir_def *
lower_math(lower_ctx_t *ctx, const nvd_air_instr_t *ins, const char *name)
{
   if (strncmp(name, "air.", 4) == 0)
      name += 4;
   else if (intrinsic_is(name, "llvm.fma"))
      name += 5;
   else
      return NULL;

   bool fast = strncmp(name, "fast_", 5) == 0;
   if (fast)
      name += 5;

   bool fp = is_fp_type(&ins->result_type);
   const char *overload = strchr(name, '.');
   bool uint = overload && strncmp(overload, ".u.", 3) == 0;
   bool sint = overload && strncmp(overload, ".s.", 3) == 0;
   nir_op min_op = fp ? nir_op_fmin : uint ? nir_op_umin : nir_op_imin;
   nir_op max_op = fp ? nir_op_fmax : uint ? nir_op_umax : nir_op_imax;

   nir_op op;
   unsigned count;
   bool clamp = intrinsic_is(name, "clamp");
   bool dot = intrinsic_is(name, "dot");
   if ((fp || uint || sint) && (clamp || intrinsic_is(name, "min") ||
                               (fp && intrinsic_is(name, "fmin")))) {
      op = min_op;
      count = clamp ? 3 : 2;
   } else if ((fp || uint || sint) &&
              (intrinsic_is(name, "max") || (fp && intrinsic_is(name, "fmax")))) {
      op = max_op;
      count = 2;
   } else if ((fp || uint || sint) &&
              (intrinsic_is(name, "abs") || (fp && intrinsic_is(name, "fabs")))) {
      op = fp ? nir_op_fabs : uint ? nir_op_mov : nir_op_iabs;
      count = 1;
   } else if (fp && (dot || intrinsic_is(name, "fma"))) {
      op = nir_op_ffma;
      count = dot ? 2 : 3;
   } else if (fp && fast) {
      count = 1;
      if (intrinsic_is(name, "sin"))
         op = nir_op_fsin;
      else if (intrinsic_is(name, "cos"))
         op = nir_op_fcos;
      else if (intrinsic_is(name, "sqrt"))
         op = nir_op_fsqrt;
      else if (intrinsic_is(name, "rsqrt"))
         op = nir_op_frsq;
      else
         return NULL;
   } else {
      return NULL;
   }

   if (count != ins->num_operands)
      return NULL;
   nir_def *args[3];
   unsigned comps = type_num_components(&ins->result_type);
   unsigned bits = type_bit_size(&ins->result_type);
   for (unsigned i = 0; i < count; i++) {
      args[i] = get_val(ctx, ins->operands[i]);
      if (!args[i] || args[i]->bit_size != bits ||
          (!dot && args[i]->num_components != comps))
         return NULL;
   }

   nir_builder *b = ctx->b;
   if (dot) {
      if (comps != 1 || args[0]->num_components != args[1]->num_components)
         return NULL;
      switch (args[0]->num_components) {
      case 2: return nir_fdot2(b, args[0], args[1]);
      case 3: return nir_fdot3(b, args[0], args[1]);
      case 4: return nir_fdot4(b, args[0], args[1]);
      default: return NULL;
      }
   }
   if (clamp) {
      nir_def *lo = nir_build_alu2(b, max_op, args[0], args[1]);
      return nir_build_alu2(b, min_op, lo, args[2]);
   }
   switch (count) {
   case 1: return nir_build_alu1(b, op, args[0]);
   case 2: return nir_build_alu2(b, op, args[0], args[1]);
   case 3: return nir_build_alu3(b, op, args[0], args[1], args[2]);
   default: return NULL;
   }
}

static bool
constant_lane_matches(lower_ctx_t *ctx, uint32_t id, unsigned lane, uint64_t expected)
{
   uint64_t bits;
   bool undef;
   return nvd_air_constant_lane(ctx->mod, ctx->kidx, id, lane, &bits, &undef) &&
          !undef && bits == expected;
}

static bool
is_sample_2d(const nvd_air_instr_t *ins)
{
   return ins->opcode == NVD_AIR_OP_CALL && ins->callee_name &&
          !strcmp(ins->callee_name, "air.sample_texture_2d.v4f32");
}

static bool
lower_sample_2d(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   /* AIR 2.8 MSL fragment measurement in docs/IOACCEL2-DESIGN.md:
    * normalized implicit-LOD sample, zero offset and no LOD modifiers. */
   const uint32_t *args = ins->operands;
   nir_builder *b = ctx->b;
   if (b->shader->info.stage != MESA_SHADER_FRAGMENT ||
       ins->result_type.kind != NVD_AIR_TYPE_STRUCT ||
       ins->result_id >= ctx->num_vals || ins->num_operands != 9 ||
       ctx->texture_id == NVD_AIR_NO_VALUE || ctx->sampler_id == NVD_AIR_NO_VALUE ||
       args[0] != ctx->texture_id || args[1] != ctx->sampler_id ||
       !(constant_lane_matches(ctx, args[3], 0, 1) ||
         constant_lane_matches(ctx, args[3], 0, UINT64_MAX)) ||
       !constant_lane_matches(ctx, args[4], 0, 0) ||
       !constant_lane_matches(ctx, args[4], 1, 0)) {
      snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR 2D sample operands");
      return false;
   }
   for (unsigned i = 5; i < 9; i++) {
      if (!constant_lane_matches(ctx, args[i], 0, 0)) {
         snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR 2D sample LOD modifiers");
         return false;
      }
   }
   nir_def *coord = get_val(ctx, args[2]);
   if (!coord || coord->bit_size != 32 || coord->num_components != 2)
      return false;

   /* Mesa nak_nir_lower_tex.c uses the low 20 bits for the texture and the
    * high 12 bits for the sampler. Both descriptors are per draw. */
   nir_def *handle = nir_imm_int(b, NVD_AIR_SAMPLE_POOL_INDEX |
                                   (NVD_AIR_SAMPLE_POOL_INDEX << 20));
   nir_tex_instr *tex = nir_tex_instr_create(b->shader, 3);
   tex->op = nir_texop_tex;
   tex->sampler_dim = GLSL_SAMPLER_DIM_2D;
   tex->dest_type = nir_type_float32;
   tex->coord_components = 2;
   tex->texture_non_uniform = false;
   tex->sampler_non_uniform = false;
   tex->src[0] = (nir_tex_src){ .src_type = nir_tex_src_coord, .src = nir_src_for_ssa(coord) };
   tex->src[1] = (nir_tex_src){ .src_type = nir_tex_src_texture_handle, .src = nir_src_for_ssa(handle) };
   tex->src[2] = (nir_tex_src){ .src_type = nir_tex_src_sampler_handle, .src = nir_src_for_ssa(handle) };
   nir_def_init(&tex->instr, &tex->def, 4, 32);
   nir_builder_instr_insert(b, &tex->instr);
   ctx->sample_colors[ins->result_id] = &tex->def;
   ctx->samples_texture_0 = true;
   return true;
}

static nir_def *
lower_call(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   const char *name = ins->callee_name ? ins->callee_name : "";
   nir_builder *b = ctx->b;

   if (strcmp(name, "air.wg.barrier") == 0) {
      nir_barrier(b,
                  .execution_scope = SCOPE_WORKGROUP,
                  .memory_scope = SCOPE_WORKGROUP,
                  .memory_semantics = NIR_MEMORY_ACQ_REL,
                  .memory_modes = nir_var_mem_shared);
      return NULL;
   }
   if (strcmp(name, "air.convert.f.f32.u.i32") == 0 && ins->num_operands >= 1) {
      nir_def *a = get_val(ctx, ins->operands[0]);
      return a ? nir_u2f32(b, a) : NULL;
   }
   if (strcmp(name, "air.convert.f.f32.s.i32") == 0 && ins->num_operands >= 1) {
      nir_def *a = get_val(ctx, ins->operands[0]);
      return a ? nir_i2f32(b, a) : NULL;
   }
   if (strcmp(name, "air.convert.u.i32.f.f32") == 0 && ins->num_operands >= 1) {
      nir_def *a = get_val(ctx, ins->operands[0]);
      return a ? nir_f2u32(b, a) : NULL;
   }
   if (strcmp(name, "air.convert.s.i32.f.f32") == 0 && ins->num_operands >= 1) {
      nir_def *a = get_val(ctx, ins->operands[0]);
      return a ? nir_f2i32(b, a) : NULL;
   }
   /* LLVM lifetime markers are optimization hints for the private stack. */
   if (intrinsic_is(name, "llvm.lifetime.start") || intrinsic_is(name, "llvm.lifetime.end"))
      return NULL;

   nir_def *result = lower_math(ctx, ins, name);
   if (!result && !ctx->error[0])
      snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR intrinsic/call '@%s'", name);
   return result;
}

static bool
lower_instruction(lower_ctx_t *ctx, uint32_t bb_idx, const nvd_air_instr_t *ins)
{
   nir_builder *b = ctx->b;
   nir_def *def = NULL;
   if (is_sample_2d(ins))
      return lower_sample_2d(ctx, ins);
   if (ins->result_id != NVD_AIR_NO_VALUE && !supported_value_type(&ins->result_type)) {
      snprintf(ctx->error, sizeof(ctx->error),
               "unsupported result type for AIR value %u", ins->result_id);
      return false;
   }

   switch (ins->opcode) {
   case NVD_AIR_OP_PHI: {
      nir_phi_instr *phi = nir_phi_instr_create(b->shader);
      nir_def_init(&phi->instr, &phi->def, type_num_components(&ins->result_type),
                   type_bit_size(&ins->result_type));
      nir_builder_instr_insert(b, &phi->instr);
      def = &phi->def;
      break;
   }
   case NVD_AIR_OP_BINOP: def = lower_binop(ctx, ins); break;
   case NVD_AIR_OP_CAST: def = lower_cast(ctx, ins); break;
   case NVD_AIR_OP_ICMP: def = lower_icmp(ctx, ins); break;
   case NVD_AIR_OP_FCMP: def = lower_fcmp(ctx, ins); break;
   case NVD_AIR_OP_GEP: def = lower_gep(ctx, ins); break;
   case NVD_AIR_OP_ALLOCA: def = lower_alloca(ctx, bb_idx, ins); break;
   case NVD_AIR_OP_EXTRACTVAL:
      if (ctx->sample_colors && ins->subop == 0 && ins->num_operands == 1 &&
          ins->operands[0] < ctx->num_vals)
         def = ctx->sample_colors[ins->operands[0]];
      break;
   case NVD_AIR_OP_LOAD: def = lower_load(ctx, ins); break;
   case NVD_AIR_OP_STORE: return lower_store(ctx, ins);
   case NVD_AIR_OP_SHUFFLEVEC: def = lower_shuffle(ctx, ins); break;
   case NVD_AIR_OP_SELECT: {
      nir_def *cond = get_val(ctx, ins->operands[0]);
      nir_def *tv = get_val(ctx, ins->operands[1]);
      nir_def *fv = get_val(ctx, ins->operands[2]);
      if (cond && tv && fv)
         def = nir_bcsel(b, cond, tv, fv);
      break;
   }
   case NVD_AIR_OP_EXTRACTELT:
   case NVD_AIR_OP_INSERTELT: {
      nir_def *vec = get_val(ctx, ins->operands[0]);
      nir_def *idx = get_val(ctx, ins->operands[ins->num_operands - 1]);
      if (!vec || !idx || idx->num_components != 1)
         break;
      if (ins->opcode == NVD_AIR_OP_EXTRACTELT) {
         def = nir_vector_extract(b, vec, idx);
      } else {
         nir_def *elt = get_val(ctx, ins->operands[1]);
         if (elt && elt->num_components == 1 && elt->bit_size == vec->bit_size)
            def = nir_vector_insert(b, vec, elt, idx);
      }
      break;
   }
   case NVD_AIR_OP_CALL:
      def = lower_call(ctx, ins);
      if (ins->result_id == NVD_AIR_NO_VALUE)
         return !ctx->error[0];
      break;
   default:
      snprintf(ctx->error, sizeof(ctx->error),
               "unsupported AIR instruction opcode %u in block %u", ins->opcode, bb_idx);
      return false;
   }

   if (def && def->num_components == type_num_components(&ins->result_type) &&
       def->bit_size == type_bit_size(&ins->result_type)) {
      set_val(ctx, ins->result_id, def);
      return true;
   }
   if (!ctx->error[0])
      snprintf(ctx->error, sizeof(ctx->error), "could not lower AIR value %u", ins->result_id);
   return false;
}

/* Create reachable unstructured blocks as in Mesa spirv/vtn_cfg.c. Visiting
 * the worklist in discovery order emits each dominating block before its uses.
 */
static nir_block *
queue_block(lower_ctx_t *ctx, uint32_t bb_idx)
{
   if (bb_idx >= ctx->num_bbs) {
      snprintf(ctx->error, sizeof(ctx->error), "basic block index %u out of range", bb_idx);
      return NULL;
   }
   if (!ctx->blocks[bb_idx]) {
      nir_function_impl *impl = ctx->b->impl;
      nir_block *block = nir_block_create(impl);
      exec_list_push_tail(&impl->body, &block->cf_node.node);
      block->cf_node.parent = &impl->cf_node;
      ctx->blocks[bb_idx] = block;
      ctx->worklist[ctx->num_reachable++] = bb_idx;
   }
   return ctx->blocks[bb_idx];
}

static bool
lower_terminator(lower_ctx_t *ctx, const nvd_air_instr_t *ins)
{
   nir_builder *b = ctx->b;
   if (ins->opcode == NVD_AIR_OP_RET && ctx->output && ins->num_operands == 1) {
      nvd_air_value_info_t value;
      nir_def *result = get_val(ctx, ins->operands[0]);
      if (!result || result->bit_size != 32 || result->num_components != 4 ||
          !nvd_air_value_info(ctx->mod, ctx->kidx, ins->operands[0], &value) || !is_fp_type(&value.type)) {
         snprintf(ctx->error, sizeof(ctx->error), "graphics entry must return a single float4");
         return false;
      }
      nir_store_var(b, ctx->output, result, 0xf);
      nir_goto(b, b->impl->end_block);
      return true;
   }
   if (ins->opcode == NVD_AIR_OP_RET && ins->num_operands == 0) {
      nir_goto(b, b->impl->end_block);
      return true;
   }
   if (ins->opcode != NVD_AIR_OP_BR) {
      snprintf(ctx->error, sizeof(ctx->error), "unsupported AIR block terminator");
      return false;
   }

   nir_block *then_block = queue_block(ctx, ins->true_bb);
   if (!then_block)
      return false;
   if (!ins->has_cond || ins->true_bb == ins->false_bb) {
      nir_goto(b, then_block);
      return true;
   }

   nir_block *else_block = queue_block(ctx, ins->false_bb);
   nir_def *cond = get_val(ctx, ins->operands[0]);
   if (!else_block || !cond)
      return false;
   if (cond->bit_size != 1 || cond->num_components != 1) {
      snprintf(ctx->error, sizeof(ctx->error), "AIR branch condition must be scalar i1");
      return false;
   }
   nir_goto_if(b, then_block, cond, else_block);
   return true;
}

static bool
lower_block(lower_ctx_t *ctx, uint32_t bb_idx)
{
   uint32_t count = nvd_air_block_instr_count(ctx->mod, ctx->kidx, bb_idx);
   ctx->b->cursor = nir_after_block(ctx->blocks[bb_idx]);
   bool phi_prefix = true;
   for (uint32_t i = 0; i < count; i++) {
      nvd_air_instr_t ins;
      if (!nvd_air_block_instr(ctx->mod, ctx->kidx, bb_idx, i, &ins)) {
         snprintf(ctx->error, sizeof(ctx->error), "could not decode AIR block %u", bb_idx);
         return false;
      }
      if (ins.opcode == NVD_AIR_OP_BR || ins.opcode == NVD_AIR_OP_RET) {
         if (i == count - 1)
            return lower_terminator(ctx, &ins);
         break;
      }
      if (ins.opcode != NVD_AIR_OP_PHI)
         phi_prefix = false;
      else if (!phi_prefix)
         break;
      if (!lower_instruction(ctx, bb_idx, &ins))
         return false;
   }
   snprintf(ctx->error, sizeof(ctx->error), "invalid instruction order in AIR block %u", bb_idx);
   return false;
}

static bool
lower_phi_sources(lower_ctx_t *ctx, uint32_t bb_idx)
{
   nir_block *block = ctx->blocks[bb_idx];
   unsigned i = 0;
   nir_foreach_instr(instr, block) {
      if (instr->type != nir_instr_type_phi)
         break;
      nir_phi_instr *phi = nir_instr_as_phi(instr);
      unsigned num_sources = 0;
      uint32_t id, pred_idx;
      for (uint32_t src_idx = 0;
           nvd_air_phi_incoming(ctx->mod, ctx->kidx, bb_idx, i, src_idx, &id, &pred_idx);
           src_idx++) {
         if (pred_idx >= ctx->num_bbs)
            goto invalid_source;
         nir_block *pred = ctx->blocks[pred_idx];
         if (!pred)
            continue; /* The predecessor is unreachable. */
         if (pred->successors[0] != block && pred->successors[1] != block)
            goto invalid_source;

         ctx->b->cursor = nir_before_instr(nir_block_last_instr(pred));
         nir_def *def = get_val(ctx, id);
         if (!def)
            return false;
         if (def->num_components != phi->def.num_components ||
             def->bit_size != phi->def.bit_size)
            goto invalid_source;

         nir_foreach_phi_src(src, phi) {
            if (src->pred == pred)
               goto invalid_source;
         }
         nir_phi_src *src = nir_phi_instr_add_src(phi, pred, def);
         list_addtail(&src->src.use_link, &def->uses);
         num_sources++;
      }
      if (!num_sources ||
          num_sources != util_dynarray_num_elements(&block->predecessors, nir_block *))
         goto invalid_source;
      i++;
   }
   return true;

invalid_source:
   snprintf(ctx->error, sizeof(ctx->error), "invalid phi sources in AIR block %u", bb_idx);
   return false;
}

static bool
lower_control_flow(lower_ctx_t *ctx)
{
   if (ctx->num_bbs == 0) {
      snprintf(ctx->error, sizeof(ctx->error), "AIR kernel has no blocks");
      return false;
   }

   nir_builder *b = ctx->b;
   b->impl->structured = false;
   ctx->blocks[0] = nir_start_block(b->impl);
   ctx->worklist[ctx->num_reachable++] = 0;
   for (uint32_t i = 0; i < ctx->num_reachable; i++) {
      if (!lower_block(ctx, ctx->worklist[i]))
         return false;
   }
   for (uint32_t i = 0; i < ctx->num_reachable; i++) {
      if (!lower_phi_sources(ctx, ctx->worklist[i]))
         return false;
   }

   nir_sort_unstructured_blocks(b->impl);
   nir_validate_shader(b->shader, "after AIR CFG construction");
   /* Mesa's structurizer lowers phi inputs on their respective edges and
    * promotes them back to SSA after constructing NIR ifs and loops.
    */
   NIR_PASS(_, b->shader, nir_lower_goto_ifs);
   nir_validate_shader(b->shader, "after AIR CFG structurization");
   return true;
}

static nir_shader *
air_kernel_to_nir(const nvd_air_module_t *mod,
                  uint32_t kidx,
                  const struct nak_compiler *nak,
                  const uint32_t wg_size[3],
                  const nvd_air_threadgroup_memory_t *threadgroup,
                  uint32_t *out_binding_mask,
                  bool *out_samples_texture_0,
                  char *err_buf,
                  size_t err_buf_len)
{
   const char *kname = nvd_air_kernel_name(mod, kidx);
   uint32_t stage = nvd_air_shader_stage(mod, kidx);
   nir_builder b = nir_builder_init_simple_shader(stage == 1 ? MESA_SHADER_VERTEX :
                                                  stage == 2 ? MESA_SHADER_FRAGMENT : MESA_SHADER_COMPUTE,
                                                  nak_nir_options(nak),
                                                  "%s", kname);
   nir_shader *nir = b.shader;
   if (stage == 0) {
      nir->info.workgroup_size[0] = wg_size[0];
      nir->info.workgroup_size[1] = wg_size[1];
      nir->info.workgroup_size[2] = wg_size[2];
      nir->info.workgroup_size_variable = false;
   }

   uint32_t num_vals = nvd_air_kernel_value_count(mod, kidx);
   uint32_t num_bbs = nvd_air_kernel_block_count(mod, kidx);

   lower_ctx_t ctx = {
      .mod = mod,
      .kidx = kidx,
      .b = &b,
      .vals = rzalloc_array(nir, nir_def *, num_vals),
      .sample_colors = stage == 2 ? rzalloc_array(nir, nir_def *, num_vals) : NULL,
      .texture_id = NVD_AIR_NO_VALUE,
      .sampler_id = NVD_AIR_NO_VALUE,
      .shared_offsets = rzalloc_array(nir, uint32_t, num_vals),
      .num_vals = num_vals,
      .blocks = rzalloc_array(nir, nir_block *, num_bbs),
      .worklist = ralloc_array(nir, uint32_t, num_bbs),
      .num_bbs = num_bbs,
   };

   if (stage != 0) {
      if (nvd_air_shader_output_kind(mod, kidx) != (stage == 1 ? 1 : 2)) {
         ralloc_free(nir);
         set_err(err_buf, err_buf_len, "graphics subset requires one position or color-0 output");
         return NULL;
      }
      ctx.output = nir_variable_create(nir, nir_var_shader_out, glsl_vec4_type(),
                                       stage == 1 ? "position" : "color0");
      ctx.output->data.location = stage == 1 ? VARYING_SLOT_POS : FRAG_RESULT_DATA0;
      ctx.output->data.driver_location = 0;
   }

   if (!ctx.vals || !ctx.shared_offsets || !ctx.blocks || !ctx.worklist ||
       (stage == 2 && !ctx.sample_colors)) {
      ralloc_free(nir);
      set_err(err_buf, err_buf_len, "out of memory allocating NIR lowering tables");
      return NULL;
   }

   uint32_t binding_mask = 0;
   uint32_t n_args = nvd_air_kernel_arg_count(mod, kidx);
   for (uint32_t a = 0; a < n_args; a++) {
      nvd_air_arg_info_t arg;
      if (!nvd_air_kernel_arg_info(mod, kidx, a, &arg) ||
          arg.value_id >= num_vals || !supported_value_type(&arg.type)) {
         snprintf(ctx.error, sizeof(ctx.error), "invalid AIR kernel argument %u", a);
         break;
      }

      nir_def *def = NULL;
      switch (arg.kind) {
      case NVD_AIR_ARG_TEXTURE:
         if (stage == 2 && arg.buffer_index == 0 && arg.type.kind == NVD_AIR_TYPE_POINTER &&
             arg.type.addr_space == 1 && ctx.texture_id == NVD_AIR_NO_VALUE) {
            ctx.texture_id = arg.value_id;
            continue;
         }
         break;
      case NVD_AIR_ARG_SAMPLER:
         if (stage == 2 && arg.buffer_index == 0 && arg.type.kind == NVD_AIR_TYPE_POINTER &&
             arg.type.addr_space == 2 && ctx.sampler_id == NVD_AIR_NO_VALUE) {
            ctx.sampler_id = arg.value_id;
            continue;
         }
         break;
      case NVD_AIR_ARG_BUFFER:
         if (arg.type.kind != NVD_AIR_TYPE_POINTER)
            break;
         if (arg.type.addr_space == 3) {
            uint32_t index = arg.buffer_index;
            if (!threadgroup || index >= threadgroup->count || !threadgroup->lengths[index]) {
               snprintf(ctx.error, sizeof(ctx.error),
                        "missing byte length for [[threadgroup(%u)]]", index);
               break;
            }
            def = allocate_shared(&ctx, arg.value_id, threadgroup->lengths[index], arg.type_align);
         } else if ((arg.type.addr_space == 1 || arg.type.addr_space == 2) &&
                    arg.buffer_index < 32) {
            binding_mask |= (1U << arg.buffer_index);
            def = load_buffer_addr(&b, arg.buffer_index);
         }
         break;
      case NVD_AIR_ARG_THREAD_POSITION_IN_GRID:
         if (stage != 0) break;
         def = nir_load_global_invocation_id(&b, 32);
         break;
      case NVD_AIR_ARG_THREAD_POSITION_IN_THREADGROUP:
         if (stage != 0) break;
         def = nir_load_local_invocation_id(&b);
         break;
      case NVD_AIR_ARG_THREADGROUP_POSITION_IN_GRID:
         if (stage != 0) break;
         def = nir_load_workgroup_id(&b);
         break;
      case NVD_AIR_ARG_THREADS_PER_THREADGROUP:
         if (stage != 0) break;
         def = nir_imm_ivec3(&b, wg_size[0], wg_size[1], wg_size[2]);
         break;
      case NVD_AIR_ARG_THREAD_INDEX_IN_THREADGROUP:
         if (stage != 0) break;
         def = nir_load_local_invocation_index(&b);
         break;
      case NVD_AIR_ARG_FRAGMENT_POSITION:
         /* docs/METAL-3D-DESIGN.md §1.4 and Mesa nak_nir_lower_fs_inputs.c
          * lower the pixel position as screen-linear fragment coordinates. */
         if (stage == 2 && arg.type.kind == NVD_AIR_TYPE_VECTOR &&
             arg.type.elem_kind == NVD_AIR_TYPE_FLOAT && arg.type.vec_len == 4 &&
             type_bit_size(&arg.type) == 32)
            def = nir_load_frag_coord(&b);
         break;
      case NVD_AIR_ARG_VERTEX_ID:
         if (stage == 1) def = nir_load_vertex_id(&b);
         break;
      case NVD_AIR_ARG_INSTANCE_ID:
         if (stage == 1) def = nir_load_instance_id(&b);
         break;
      default: break;
      }

      if (!def || type_num_components(&arg.type) > def->num_components) {
         if (!ctx.error[0])
            snprintf(ctx.error, sizeof(ctx.error), "unsupported AIR kernel argument %u", a);
         break;
      }
      if (arg.kind != NVD_AIR_ARG_BUFFER) {
         def = nir_trim_vector(&b, def, type_num_components(&arg.type));
         def = nir_u2uN(&b, def, type_bit_size(&arg.type));
      }
      set_val(&ctx, arg.value_id, def);
   }

   if (ctx.error[0] || !lower_control_flow(&ctx)) {
      set_err(err_buf, err_buf_len, ctx.error);
      ralloc_free(nir);
      return NULL;
   }

   if (out_binding_mask)
      *out_binding_mask = binding_mask;
   *out_samples_texture_0 = ctx.samples_texture_0;
   return nir;
}

static void
prepare_and_optimize_nir(nir_shader *nir, const struct nak_compiler *nak)
{
   nak_preprocess_nir(nir, nak);

   const nir_lower_compute_system_values_options sv_opts = {
      .lower_local_invocation_index = true,
   };
   if (nir->info.stage == MESA_SHADER_COMPUTE)
      NIR_PASS(_, nir, nir_lower_compute_system_values, &sv_opts);
   NIR_PASS(_, nir, nir_opt_constant_folding);
   NIR_PASS(_, nir, nir_opt_algebraic);
   NIR_PASS(_, nir, nir_opt_dce);

   nak_lower_nir_before_linking(nir, nak);
   nir->info.io_lowered = true;
   nir_shader_gather_info(nir, nir_shader_get_entrypoint(nir));
   nir_validate_shader(nir, "before NAK");
}

static bool
compile_sm75(
   const uint8_t *air_bytes, size_t air_len, const char *entry_name,
   const nvd_air_compile_opts_t *opts, const nvd_air_threadgroup_memory_t *threadgroup,
   nvd_air_compile_result_t *out_result, uint32_t *out_scratch_bytes,
   char *err_buf, size_t err_buf_len, uint32_t stage, uint32_t *header)
{
   if (out_scratch_bytes)
      *out_scratch_bytes = 0;
   if (!out_result) {
      set_err(err_buf, err_buf_len, "out_result is NULL");
      return false;
   }
   memset(out_result, 0, sizeof(*out_result));

   if (threadgroup && threadgroup->count && !threadgroup->lengths) {
      set_err(err_buf, err_buf_len, "threadgroup lengths are NULL");
      return false;
   }

   if (!air_bytes || air_len < 4) {
      set_err(err_buf, err_buf_len, "AIR bitcode buffer is empty or too short");
      return false;
   }

   char parse_err[256] = {0};
   nvd_air_module_t *mod = nvd_air_parse(air_bytes, air_len, parse_err, sizeof(parse_err));
   if (!mod) {
      if (err_buf && err_buf_len > 0)
         snprintf(err_buf, err_buf_len, "AIR parse error: %s", parse_err);
      return false;
   }

   uint32_t kcount = nvd_air_kernel_count(mod);
   if (kcount == 0) {
      set_err(err_buf, err_buf_len, "no !air.kernel entries found in AIR module");
      nvd_air_free(mod);
      return false;
   }

   int kidx = 0;
   if (entry_name && entry_name[0] != '\0') {
      kidx = nvd_air_find_kernel(mod, entry_name);
      if (kidx < 0) {
         if (err_buf && err_buf_len > 0)
            snprintf(err_buf, err_buf_len, "kernel '%s' not found in AIR module", entry_name);
         nvd_air_free(mod);
         return false;
      }
   }

   if (nvd_air_shader_stage(mod, (uint32_t)kidx) != stage) {
      set_err(err_buf, err_buf_len, "AIR entry stage does not match the requested shader stage");
      nvd_air_free(mod);
      return false;
   }

   uint32_t wg_size[3] = {
      (opts && opts->workgroup_size[0] > 0) ? opts->workgroup_size[0] : DEFAULT_LOCAL_SIZE_X,
      (opts && opts->workgroup_size[1] > 0) ? opts->workgroup_size[1] : 1,
      (opts && opts->workgroup_size[2] > 0) ? opts->workgroup_size[2] : 1,
   };
   bool want_asm = opts ? opts->want_nak_asm : false;
   bool dump_nir = opts ? opts->dump_nir : false;

   pthread_mutex_lock(&g_compiler_lock);

   const struct nv_device_info turing = {
      .type = NV_DEVICE_TYPE_DIS,
      .device_id = 0x1f08,
      .chipset = 0x166,
      .sm = 75,
      .max_warps_per_mp = 32,
      .cls_eng3d = 0xC597,
      .cls_compute = 0xC5C0,
      .cls_copy = 0xC5B5,
   };

   struct nak_compiler *nak = nak_compiler_create(&turing);
   if (!nak) {
      pthread_mutex_unlock(&g_compiler_lock);
      nvd_air_free(mod);
      set_err(err_buf, err_buf_len, "nak_compiler_create failed for SM 75");
      return false;
   }

   glsl_type_singleton_init_or_ref();

   bool ok = false;
   uint32_t binding_mask = 0;
   struct nak_shader_bin *bin = NULL;
   nir_shader *nir = air_kernel_to_nir(mod, (uint32_t)kidx, nak, wg_size, threadgroup,
                                       &binding_mask, &out_result->samples_texture_0, err_buf, err_buf_len);
   if (!nir)
      goto cleanup;

   prepare_and_optimize_nir(nir, nak);

   if (dump_nir) {
      fprintf(stderr, "=== Lowered Mesa NIR ===\n");
      nir_print_shader(nir, stderr);
      fprintf(stderr, "========================\n");
   }

   struct nak_fs_key fs_key = {0};
   bin = nak_compile_shader(nir, want_asm, nak, 0, stage == 2 ? &fs_key : NULL, false);
   if (!bin || !bin->code || bin->code_size == 0) {
      set_err(err_buf, err_buf_len, "NAK SM 75 compilation failed");
      goto cleanup;
   }

   const struct nak_shader_info *info = &bin->info;
   if (info->slm_size && !out_scratch_bytes) {
      set_err(err_buf, err_buf_len, "shader requires a private scratch size output");
      goto cleanup;
   }

   uint8_t *code_copy = malloc(bin->code_size);
   if (!code_copy) {
      set_err(err_buf, err_buf_len, "out of memory copying SASS binary");
      goto cleanup;
   }
   memcpy(code_copy, bin->code, bin->code_size);

   char *asm_copy = NULL;
   if (want_asm && bin->asm_str) {
      size_t alen = strlen(bin->asm_str) + 1;
      asm_copy = malloc(alen);
      if (asm_copy)
         memcpy(asm_copy, bin->asm_str, alen);
   }

   out_result->sass_code = code_copy;
   out_result->sass_size = bin->code_size;
   out_result->sm_version = info->sm;
   out_result->num_instrs = info->num_instrs;
   out_result->num_gprs = info->num_gprs;
   out_result->smem_bytes = stage == 0 ? info->cs.smem_size : 0;
   out_result->num_barriers = info->num_control_barriers;
   if (stage == 0) {
      out_result->workgroup_size[0] = info->cs.local_size[0];
      out_result->workgroup_size[1] = info->cs.local_size[1];
      out_result->workgroup_size[2] = info->cs.local_size[2];
   }
   if (header) memcpy(header, info->hdr, 128);
   out_result->buffer_binding_mask = binding_mask;
   out_result->nak_asm = asm_copy;
   if (out_scratch_bytes)
      *out_scratch_bytes = info->slm_size;
   ok = true;

cleanup:
   if (bin)
      nak_shader_bin_destroy(bin);
   if (nir)
      ralloc_free(nir);
   glsl_type_singleton_decref();
   nak_compiler_destroy(nak);
   pthread_mutex_unlock(&g_compiler_lock);
   nvd_air_free(mod);
   return ok;
}

bool
nvd_air_compile_compute_sm75_with_memory(
   const uint8_t *air_bytes, size_t air_len, const char *entry_name,
   const nvd_air_compile_opts_t *opts, const nvd_air_threadgroup_memory_t *threadgroup,
   nvd_air_compile_result_t *out_result, uint32_t *out_scratch_bytes,
   char *err_buf, size_t err_buf_len)
{
   return compile_sm75(air_bytes, air_len, entry_name, opts, threadgroup,
       out_result, out_scratch_bytes, err_buf, err_buf_len, 0, NULL);
}

bool
nvd_air_compile_graphics_sm75(const uint8_t *bytes, size_t len, const char *entry,
   uint32_t stage, nvd_air_graphics_result_t *out, char *err, size_t err_len)
{
   if (!out || (stage != 1 && stage != 2)) {
      set_err(err, err_len, "graphics stage must be vertex (1) or fragment (2)");
      return false;
   }
   memset(out, 0, sizeof(*out));
   return compile_sm75(bytes, len, entry, NULL, NULL, &out->code, NULL,
                        err, err_len, stage, out->header);
}

bool
nvd_air_compile_compute_sm75(const uint8_t *air_bytes,
                             size_t air_len,
                             const char *entry_name,
                             const nvd_air_compile_opts_t *opts,
                             nvd_air_compile_result_t *out_result,
                             char *err_buf,
                             size_t err_buf_len)
{
   return nvd_air_compile_compute_sm75_with_memory(air_bytes, air_len, entry_name, opts,
                                                  NULL, out_result, NULL, err_buf, err_buf_len);
}

void
nvd_air_compile_result_free(nvd_air_compile_result_t *res)
{
   if (!res)
      return;
   free(res->sass_code);
   free(res->nak_asm);
   memset(res, 0, sizeof(*res));
}
