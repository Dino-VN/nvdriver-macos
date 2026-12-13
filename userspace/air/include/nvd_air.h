/* SPDX-License-Identifier: MIT
 *
 * C FFI for nvd-air: Clean-room LLVM Bitstream & Apple AIR bitcode parser.
 */

#ifndef NVD_AIR_H
#define NVD_AIR_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct nvd_air_module nvd_air_module_t;

#define NVD_AIR_NO_VALUE UINT32_MAX
#define NVD_AIR_MAX_OPERANDS 9

typedef enum nvd_air_type_kind {
    NVD_AIR_TYPE_VOID = 0,
    NVD_AIR_TYPE_INT = 1,
    NVD_AIR_TYPE_HALF = 2,
    NVD_AIR_TYPE_FLOAT = 3,
    NVD_AIR_TYPE_DOUBLE = 4,
    NVD_AIR_TYPE_POINTER = 5,
    NVD_AIR_TYPE_VECTOR = 6,
    NVD_AIR_TYPE_ARRAY = 7,
    NVD_AIR_TYPE_STRUCT = 8,
    NVD_AIR_TYPE_FUNCTION = 9,
    NVD_AIR_TYPE_LABEL = 10,
    NVD_AIR_TYPE_OTHER = 11,
    NVD_AIR_TYPE_BFLOAT = 12,
} nvd_air_type_kind_t;

typedef struct nvd_air_type {
    uint32_t kind;          /* nvd_air_type_kind_t */
    uint32_t bit_width;     /* for INT/HALF/FLOAT/DOUBLE, or element bit width for VECTOR */
    uint32_t vec_len;       /* for VECTOR (0 otherwise) */
    uint32_t addr_space;    /* for POINTER (1=device, 2=constant, 3=threadgroup) */
    uint32_t elem_kind;     /* for POINTER (pointee) or VECTOR (element) */
    uint32_t elem_bits;     /* for POINTER (pointee bit width) or VECTOR (elem bit width) */
    uint32_t byte_size;     /* size in bytes (for pointee / value) */
} nvd_air_type_t;

typedef enum nvd_air_arg_kind {
    NVD_AIR_ARG_UNKNOWN = 0,
    NVD_AIR_ARG_BUFFER = 1,
    NVD_AIR_ARG_THREAD_POSITION_IN_GRID = 2,
    NVD_AIR_ARG_THREAD_POSITION_IN_THREADGROUP = 3,
    NVD_AIR_ARG_THREADGROUP_POSITION_IN_GRID = 4,
    NVD_AIR_ARG_THREADS_PER_THREADGROUP = 5,
    NVD_AIR_ARG_THREAD_INDEX_IN_THREADGROUP = 6,
    NVD_AIR_ARG_VERTEX_ID = 7,
    NVD_AIR_ARG_INSTANCE_ID = 8,
    NVD_AIR_ARG_TEXTURE = 9,
    NVD_AIR_ARG_SAMPLER = 10,
    NVD_AIR_ARG_FRAGMENT_POSITION = 11,
    NVD_AIR_ARG_THREAD_INDEX_IN_SIMDGROUP = 12,
    NVD_AIR_ARG_SIMDGROUPS_PER_THREADGROUP = 13,
    NVD_AIR_ARG_SIMDGROUP_INDEX_IN_THREADGROUP = 14,
    NVD_AIR_ARG_THREADS_PER_SIMDGROUP = 15,
    NVD_AIR_ARG_THREAD_INDEX_IN_QUADGROUP = 16,
    NVD_AIR_ARG_QUADGROUPS_PER_THREADGROUP = 17,
    NVD_AIR_ARG_QUADGROUP_INDEX_IN_THREADGROUP = 18,
    NVD_AIR_ARG_THREADS_PER_QUADGROUP = 19,
    NVD_AIR_ARG_OBJECT_PAYLOAD = 20,
    NVD_AIR_ARG_MESH_GRID_PROPERTIES = 21,
    NVD_AIR_ARG_MESH = 22,
} nvd_air_arg_kind_t;

typedef enum nvd_air_stage {
    NVD_AIR_STAGE_COMPUTE = 0,
    NVD_AIR_STAGE_VERTEX = 1,
    NVD_AIR_STAGE_FRAGMENT = 2,
    NVD_AIR_STAGE_MESH = 3,
    NVD_AIR_STAGE_OBJECT = 4,
} nvd_air_stage_t;

typedef enum nvd_air_access {
    NVD_AIR_ACCESS_UNKNOWN = 0,
    NVD_AIR_ACCESS_READ = 1,
    NVD_AIR_ACCESS_WRITE = 2,
    NVD_AIR_ACCESS_READ_WRITE = 3,
} nvd_air_access_t;

typedef struct nvd_air_arg_info {
    uint32_t arg_index;
    uint32_t value_id;
    uint32_t kind;          /* nvd_air_arg_kind_t */
    uint32_t buffer_index;  /* [[buffer(N)]] */
    uint32_t address_space; /* 1=device, 2=constant, 3=threadgroup */
    uint32_t access;        /* nvd_air_access_t */
    uint32_t type_size;     /* air.arg_type_size */
    nvd_air_type_t type;
    const char *name;
    const char *type_name;
    uint32_t type_align;    /* AIR argument alignment in bytes */
} nvd_air_arg_info_t;

typedef enum nvd_air_value_kind {
    NVD_AIR_VALUE_SSA = 0,
    NVD_AIR_VALUE_CONSTANT = 1,
    NVD_AIR_VALUE_UNDEF = 2,
    NVD_AIR_VALUE_CONST_GEP = 3,
    NVD_AIR_VALUE_SHARED_GLOBAL = 4,
    NVD_AIR_VALUE_UNSUPPORTED = 5,
} nvd_air_value_kind_t;

typedef struct nvd_air_value_info {
    nvd_air_type_t type;
    bool is_const;
    bool is_float_const;
    int64_t const_int;
    double const_float;
    uint64_t const_bits;
    uint32_t kind;          /* nvd_air_value_kind_t */
    uint32_t storage_align; /* allocation alignment, in bytes */
    uint32_t gep_base;      /* base pointer ID of a constant GEP */
    int64_t gep_offset;     /* byte offset of a constant GEP */
} nvd_air_value_info_t;

typedef enum nvd_air_opcode {
    NVD_AIR_OP_UNKNOWN = 0,
    NVD_AIR_OP_BINOP = 1,
    NVD_AIR_OP_CAST = 2,
    NVD_AIR_OP_GEP = 3,
    NVD_AIR_OP_LOAD = 4,
    NVD_AIR_OP_STORE = 5,
    NVD_AIR_OP_ICMP = 6,
    NVD_AIR_OP_FCMP = 7,
    NVD_AIR_OP_BR = 8,
    NVD_AIR_OP_RET = 9,
    NVD_AIR_OP_SELECT = 10,
    NVD_AIR_OP_PHI = 11,
    NVD_AIR_OP_EXTRACTELT = 12,
    NVD_AIR_OP_INSERTELT = 13,
    NVD_AIR_OP_CALL = 14,
    NVD_AIR_OP_SHUFFLEVEC = 15,
    NVD_AIR_OP_ALLOCA = 16,
    NVD_AIR_OP_EXTRACTVAL = 17,
    NVD_AIR_OP_INSERTVAL = 18, /* operands: aggregate, value. subop: field index */
    NVD_AIR_OP_SWITCH = 19, /* operands[0] = selector, true_bb = default, subop = case count */
    NVD_AIR_OP_UNREACHABLE = 20,
    NVD_AIR_OP_FNEG = 21,
    NVD_AIR_OP_FREEZE = 22,
} nvd_air_opcode_t;

/* LLVM bitcode binary opcodes (LLVMBitCodes.h BinaryOpcodes). */
typedef enum nvd_air_binop {
    NVD_AIR_BINOP_ADD = 0,
    NVD_AIR_BINOP_SUB = 1,
    NVD_AIR_BINOP_MUL = 2,
    NVD_AIR_BINOP_UDIV = 3,
    NVD_AIR_BINOP_SDIV = 4,
    NVD_AIR_BINOP_UREM = 5,
    NVD_AIR_BINOP_SREM = 6,
    NVD_AIR_BINOP_SHL = 7,
    NVD_AIR_BINOP_LSHR = 8,
    NVD_AIR_BINOP_ASHR = 9,
    NVD_AIR_BINOP_AND = 10,
    NVD_AIR_BINOP_OR = 11,
    NVD_AIR_BINOP_XOR = 12,
} nvd_air_binop_t;

/* LLVM bitcode cast opcodes (LLVMBitCodes.h CastOpcodes). */
typedef enum nvd_air_cast {
    NVD_AIR_CAST_TRUNC = 0,
    NVD_AIR_CAST_ZEXT = 1,
    NVD_AIR_CAST_SEXT = 2,
    NVD_AIR_CAST_FPTOUI = 3,
    NVD_AIR_CAST_FPTOSI = 4,
    NVD_AIR_CAST_UITOFP = 5,
    NVD_AIR_CAST_SITOFP = 6,
    NVD_AIR_CAST_FPTRUNC = 7,
    NVD_AIR_CAST_FPEXT = 8,
    NVD_AIR_CAST_PTRTOINT = 9,
    NVD_AIR_CAST_INTTOPTR = 10,
    NVD_AIR_CAST_BITCAST = 11,
    NVD_AIR_CAST_ADDRSPACECAST = 12,
} nvd_air_cast_t;

/* LLVM ICMP / FCMP predicates (InstrTypes.h CmpInst::Predicate). */
typedef enum nvd_air_cmp_pred {
    NVD_AIR_FCMP_FALSE = 0,
    NVD_AIR_FCMP_OEQ = 1,
    NVD_AIR_FCMP_OGT = 2,
    NVD_AIR_FCMP_OGE = 3,
    NVD_AIR_FCMP_OLT = 4,
    NVD_AIR_FCMP_OLE = 5,
    NVD_AIR_FCMP_ONE = 6,
    NVD_AIR_FCMP_ORD = 7,
    NVD_AIR_FCMP_UNO = 8,
    NVD_AIR_FCMP_UEQ = 9,
    NVD_AIR_FCMP_UGT = 10,
    NVD_AIR_FCMP_UGE = 11,
    NVD_AIR_FCMP_ULT = 12,
    NVD_AIR_FCMP_ULE = 13,
    NVD_AIR_FCMP_UNE = 14,
    NVD_AIR_FCMP_TRUE = 15,

    NVD_AIR_ICMP_EQ = 32,
    NVD_AIR_ICMP_NE = 33,
    NVD_AIR_ICMP_UGT = 34,
    NVD_AIR_ICMP_UGE = 35,
    NVD_AIR_ICMP_ULT = 36,
    NVD_AIR_ICMP_ULE = 37,
    NVD_AIR_ICMP_SGT = 38,
    NVD_AIR_ICMP_SGE = 39,
    NVD_AIR_ICMP_SLT = 40,
    NVD_AIR_ICMP_SLE = 41,
} nvd_air_cmp_pred_t;

typedef struct nvd_air_instr {
    uint32_t opcode;          /* nvd_air_opcode_t */
    uint32_t result_id;       /* SSA value ID or NVD_AIR_NO_VALUE */
    nvd_air_type_t result_type;
    uint32_t subop;           /* binop / cast / cmp predicate */
    uint32_t flags;           /* fast-math / inbounds / etc. */
    uint32_t elem_size_bytes; /* first GEP stride or ALLOCA element size */
    uint32_t align;           /* memory alignment in bytes */
    uint32_t true_bb;         /* BR target (or true target if has_cond) */
    uint32_t false_bb;        /* BR false target if has_cond */
    bool has_cond;
    uint32_t num_operands;
    uint32_t operands[NVD_AIR_MAX_OPERANDS];
    uint32_t phi_blocks[NVD_AIR_MAX_OPERANDS];
    const char *callee_name;  /* for CALL */
    uint32_t gep_strides[NVD_AIR_MAX_OPERANDS - 1]; /* byte scale of each index */
} nvd_air_instr_t;

/* Parse raw AIR bitcode (either 0x0B17C0DE wrapper or raw 'BC\xC0\xDE' stream). */
nvd_air_module_t *nvd_air_parse(const uint8_t *data, size_t len,
                                char *err_buf, size_t err_buf_len);

/* Free a parsed module. */
void nvd_air_free(nvd_air_module_t *mod);

/* Dump human-readable AIR metadata & IR text. Free result with nvd_air_free_string(). */
char *nvd_air_dump_ir(const nvd_air_module_t *mod);
void nvd_air_free_string(char *s);

/* Module-level info. */
const char *nvd_air_target_triple(const nvd_air_module_t *mod);
uint32_t nvd_air_kernel_count(const nvd_air_module_t *mod);
int nvd_air_find_kernel(const nvd_air_module_t *mod, const char *name);
const char *nvd_air_kernel_name(const nvd_air_module_t *mod, uint32_t kidx);
/* Entries include !air.kernel, !air.vertex and !air.fragment. Invalid index
 * returns UINT32_MAX for stage; output kind is 1=position, 2=color0, 0=other. */
uint32_t nvd_air_shader_stage(const nvd_air_module_t *mod, uint32_t index);
uint32_t nvd_air_shader_output_kind(const nvd_air_module_t *mod, uint32_t index);

/* Kernel arguments & bindings. */
uint32_t nvd_air_kernel_arg_count(const nvd_air_module_t *mod, uint32_t kidx);
bool nvd_air_kernel_arg_info(const nvd_air_module_t *mod, uint32_t kidx,
                             uint32_t aidx, nvd_air_arg_info_t *out);

/* Value table lookup (module constants + function arguments + instruction results). */
uint32_t nvd_air_kernel_value_count(const nvd_air_module_t *mod, uint32_t kidx);
bool nvd_air_value_info(const nvd_air_module_t *mod, uint32_t kidx,
                        uint32_t val_id, nvd_air_value_info_t *out);
bool nvd_air_constant_lane(const nvd_air_module_t *mod, uint32_t kidx,
                           uint32_t val_id, uint32_t lane, uint64_t *bits,
                           bool *is_undef);

/* Basic blocks & instructions. */
uint32_t nvd_air_kernel_block_count(const nvd_air_module_t *mod, uint32_t kidx);
uint32_t nvd_air_block_instr_count(const nvd_air_module_t *mod, uint32_t kidx,
                                   uint32_t bb_idx);
bool nvd_air_block_instr(const nvd_air_module_t *mod, uint32_t kidx,
                         uint32_t bb_idx, uint32_t iidx, nvd_air_instr_t *out);
/* Case keys are zero-extended to 64 bits. */
bool nvd_air_switch_case(const nvd_air_module_t *mod, uint32_t kidx,
                         uint32_t bb_idx, uint32_t iidx, uint32_t index,
                         uint64_t *key, uint32_t *destination);
/* Access PHI inputs beyond the inline operand array. */
bool nvd_air_phi_incoming(const nvd_air_module_t *mod, uint32_t kidx,
                          uint32_t bb_idx, uint32_t iidx, uint32_t incoming,
                          uint32_t *value, uint32_t *predecessor);

#ifdef __cplusplus
}
#endif

#endif /* NVD_AIR_H */
